import 'dart:convert';
import 'dart:math';
import 'package:flutter/material.dart';
import 'package:path/path.dart' as path;
import 'common.dart';
import 'local_api.dart';

typedef AutomationCall =
    Future<dynamic> Function(String route, Object? body, bool delete);
AutomationCall automationApi(String origin) =>
    (route, body, delete) => localRequest(
      origin,
      route,
      post: body,
      delete: delete,
      showError: true,
    ).timeout(const Duration(seconds: 15));

String scheduleId() {
  final random = Random.secure();
  var id = BigInt.from(DateTime.now().millisecondsSinceEpoch);
  for (var i = 0; i < 10; i++) {
    id = (id << 8) | BigInt.from(random.nextInt(256));
  }
  const alphabet = '0123456789ABCDEFGHJKMNPQRSTVWXYZ';
  return List.generate(
    26,
    (i) => alphabet[((id >> ((25 - i) * 5)) & BigInt.from(31)).toInt()],
  ).join();
}

String _id(Object? id) {
  if (id is! String || !RegExp(r'^[0-7][0-9A-HJKMNP-TV-Z]{25}$').hasMatch(id)) {
    throw const FormatException('Некорректный идентификатор задачи');
  }
  return id;
}

String _when(Object? seconds) {
  if (seconds is! int) return '—';
  return DateTime.fromMillisecondsSinceEpoch(
    seconds * 1000,
  ).toLocal().toString().substring(0, 16);
}

String scheduleInstruction(String preset, String target, String goal) {
  final subject = jsonEncode(target.trim());
  if (preset == 'structured_logs') return '/errors_24h $subject';
  if (preset == 'logs' && goal.trim().isEmpty) {
    return 'Сводка ошибок за 24 часа. Вызови read_file {"path":$subject,"summary":"errors_24h"}';
  }
  final prefix = switch (preset) {
    'logs' =>
      'Прочитай журнал через read_file {"path":$subject} и сгруппируй ошибки за последние 24 часа по коду. Каждая строка имеет формат «КОД — случаев: ЧИСЛО, последний: ВРЕМЯ». Не включай секреты и персональные данные. Если журнал недоступен, сообщи об этом.',
    'tests' =>
      'Запусти в проекте команду тестов $subject после подтверждения. Укажи код выхода, число пройденных и упавших тестов, причины сбоев. Не исправляй код и не устанавливай зависимости.',
    'review' =>
      'Проверь изменения PR из файла $subject по исходникам проекта. Укажи конкретные ошибки, файлы и строки, последствия и недостающие тесты. Не публикуй комментарии.',
    'repair' =>
      'Проведи диагностику сбоя по описанию $subject. Сначала изучи журнал и исходники, сообщи причину с доказательствами, предложи минимальное изменение и способ отката. Запрашивай подтверждение перед каждым изменением и запуском команд. При отказе остановись. Проверь результат и перечисли оставшиеся риски.',
    _ => '',
  };
  return [
    if (prefix.isNotEmpty) prefix,
    if (goal.trim().isNotEmpty) goal.trim(),
  ].join('\n');
}

const _rights = {
  'readonly': 'Только чтение',
  'assist': 'С подтверждениями',
  'autonomous': 'Автономно',
};
const _statuses = {
  'queued': 'В очереди',
  'pending': 'Ожидает запуска',
  'running': 'Выполняется',
  'started': 'Запущено',
  'blocked': 'Заблокировано',
  'limited': 'Лимит исчерпан',
  'retrywait': 'Ожидает повтора',
  'needs input': 'Требуется ответ',
  'paused': 'Пауза',
  'completed': 'Завершено',
  'cancelled': 'Отменено',
};
String _status(Object? s) =>
    _statuses[s.toString().toLowerCase().replaceAll('_', '')] ?? s.toString();

class AutomationPanel extends StatefulWidget {
  const AutomationPanel(this.folder, this.call, {super.key});
  final String folder;
  final AutomationCall call;
  @override
  State<AutomationPanel> createState() => _Panel();
}

class _Panel extends State<AutomationPanel> {
  bool events = false, busy = false;
  List<Json> rows = [];
  String? error, next;
  final pages = <String?>[null];
  @override
  void initState() {
    super.initState();
    load();
  }

  bool here(Object? folder) =>
      folder is String &&
      path.equals(
        folder.replaceFirst(r'\\?\', ''),
        widget.folder.replaceFirst(r'\\?\', ''),
      );
  Future<void> load({Future<void> Function()? change}) async {
    if (busy) return;
    setState(() {
      busy = true;
      error = null;
    });
    try {
      if (change != null) await change();
      if (!mounted) return;
      final response = events
          ? await widget.call('events', {
              'action': 'list',
              'after': pages.last,
            }, false)
          : await widget.call('tasks', null, false);
      if (!mounted) return;
      final list = (events ? response['receipts'] : response) as List;
      rows = list
          .cast<Json>()
          .where(
            (entry) =>
                here(events ? entry['workspace'] : entry['spec']['workspace']),
          )
          .toList();
      for (final row in rows) {
        _id(row['id']);
      }
      next = events && response['after'] != null
          ? _id(response['after'])
          : null;
    } catch (e) {
      rows = [];
      next = null;
      error = issue(e);
    } finally {
      if (mounted) {
        setState(() {
          busy = false;
        });
      }
    }
  }

  Future<void> create() async {
    final saved = await showDialog<bool>(
      context: context,
      barrierDismissible: false,
      builder: (_) => _Create(widget.folder, widget.call),
    );
    if (mounted && saved == true) await load();
  }

  Future<void> act(
    Json row,
    String command,
    String title,
    String message,
  ) async {
    final cancelTarget = command == 'cancel_run'
        ? row['pending'] ?? (row['history'] as List).last['session']
        : null;
    if (!await confirm(context, title, message, 'Подтвердить') || !mounted) {
      return;
    }
    await load(
      change: () async {
        final id = _id(row['id']);
        if (events) {
          if (command == 'cancel') {
            await widget.call('events', {'id': id, 'action': 'cancel'}, false);
          } else {
            final run = row['run'] as Json;
            await widget.call('work/${_id(run["id"])}/control', {
              'id': scheduleId(),
              'generation': _id(run['generation']),
              'action': 'cancel',
            }, false);
          }
        } else if (command == 'delete') {
          await widget.call('tasks/$id', null, true);
        } else {
          await widget.call(
            'tasks/$id/control',
            command == 'cancel_run'
                ? {'cancel_session': _id(cancelTarget)}
                : command,
            false,
          );
        }
      },
    );
  }

  Future<void> openReport(Json task, Json entry) async {
    if (busy) return;
    setState(() {
      busy = true;
      error = null;
    });
    try {
      final id = _id(task['id']);
      final session = _id(entry['session']);
      final snapshot =
          await widget.call('tasks/$id/reports/$session', null, false) as Json;
      if (!mounted) return;
      if (snapshot['task'] != id ||
          snapshot['session'] != session ||
          snapshot['at'] != entry['at'] ||
          snapshot['reply'] is! String) {
        throw StateError('Ответ относится к другому запуску.');
      }
      setState(() => busy = false);
      final chat = await showDialog<bool>(
        context: context,
        builder: (c) => AlertDialog(
          title: const Text('Отчёт запуска'),
          scrollable: true,
          content: SizedBox(
            width: 600,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(_when(snapshot['at']), style: const TextStyle(color: dim)),
                const SizedBox(height: 12),
                SelectableText(snapshot['reply'] as String),
              ],
            ),
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(c, true),
              child: const Text('Открыть чат'),
            ),
            TextButton(
              onPressed: () => Navigator.pop(c, false),
              child: const Text('Закрыть'),
            ),
          ],
        ),
      );
      if (mounted && chat == true) Navigator.pop(context, session);
    } catch (e) {
      if (mounted) {
        error =
            'Не удалось открыть сохранённый отчёт. Обновите список или откройте чат запуска. ${issue(e)}';
      }
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  Future<void> inspect(Json row) async {
    setState(() {
      busy = true;
      error = null;
    });
    try {
      final event =
          await widget.call('events', {
                'id': row['id'],
                'action': 'inspect',
              }, false)
              as Json;
      if (!mounted) return;
      if (event['id'] != row['id'] || !here(event['workspace'])) {
        throw StateError('Событие изменилось');
      }
      final work = event['work'] as Json?;
      final status = work?['status'] ?? event['state'];
      final pending = event['state'] == 'pending';
      setState(() => busy = false);
      final cancel = await showDialog<bool>(
        context: context,
        builder: (c) => AlertDialog(
          title: Text('${event["route"]} · ${_status(status)}'),
          scrollable: true,
          content: SizedBox(
            width: 560,
            child: SelectableText(
              [
                event['task'],
                'Доставка · ${event["delivery"]}',
                if (work != null)
                  'Итераций · ${work["iterations"]}   Токенов · ${work["tokens"]}',
                work?['reason'],
                work?['reply'],
                work?['verification'],
                event['error'],
                event['work_error'],
                event['route_error'],
              ].whereType<String>().where((t) => t.isNotEmpty).join('\n\n'),
            ),
          ),
          actions: [
            if (pending ||
                work != null && !['cancelled', 'completed'].contains(status))
              TextButton(
                onPressed: () => Navigator.pop(c, true),
                child: const Text('Отменить задачу'),
              ),
            FilledButton(
              onPressed: () => Navigator.pop(c),
              child: const Text('Закрыть'),
            ),
          ],
        ),
      );
      if (mounted && cancel == true) {
        await act(
          event,
          pending ? 'cancel' : 'stop',
          'Отменить задачу?',
          event['task'],
        );
      }
    } catch (e) {
      error = issue(e);
    } finally {
      if (mounted) {
        setState(() {
          busy = false;
        });
      }
    }
  }

  Widget schedule(Json row) {
    final spec = row['spec'] as Json;
    final history = (row['history'] as List).cast<Json>();
    final enabled = row['enabled'] == true;
    final active =
        row['pending'] != null ||
        history.isNotEmpty &&
            !['Completed', 'Cancelled'].contains(history.last['status']);
    final title = spec['goal'] as String;
    final summary =
        '${spec["timing"]} · ${spec["timezone"]} · ${_rights[spec["stance"]]}';
    final limits =
        '${spec["max_seconds"]} с · ${spec["max_tokens"]} токенов · ${spec["max_iterations"]} итераций';
    Widget button(String label, String action, String note) => TextButton(
      onPressed: busy
          ? null
          : () => act(
              row,
              action,
              '$label?',
              '$title\n$summary\n$limits\n\n$note',
            ),
      child: Text(label),
    );
    return Card(
      child: ExpansionTile(
        key: ValueKey(row['id']),
        title: Text(title, maxLines: 2, overflow: TextOverflow.ellipsis),
        leading: Icon(
          enabled ? Icons.alarm_on : Icons.alarm_off,
          color: enabled ? mint : dim,
        ),
        subtitle: Text(
          '$summary\n${enabled ? "Следующий запуск · ${_when(row["next_at"])}" : "Расписание отключено"}',
        ),
        expandedCrossAxisAlignment: CrossAxisAlignment.stretch,
        childrenPadding: const EdgeInsets.symmetric(
          horizontal: 16,
          vertical: 8,
        ),
        children: [
          SelectableText('$title\n$limits\n${row["note"]}'),
          Wrap(
            children: [
              if (!active)
                button(
                  'Запустить сейчас',
                  'run_now',
                  'Разовый запуск не меняет расписание.',
                ),
              if (enabled)
                button(
                  'Отключить',
                  'disable',
                  'Уже запущенная задача продолжит работу.',
                )
              else
                button('Включить', 'enable', 'Будущие запуски возобновятся.'),
              if (active)
                button(
                  'Отменить запуск',
                  'cancel_run',
                  'Будет остановлен запуск ${row["pending"] ?? history.last["session"]}. Расписание сохранится.',
                ),
              if (!enabled && !active)
                button(
                  'Удалить',
                  'delete',
                  'Удалить расписание и его журнал? Чаты сохранятся.',
                ),
            ],
          ),
          if (history.isEmpty) const Text('Запусков пока нет'),
          for (final entry in history.reversed)
            ListTile(
              contentPadding: EdgeInsets.zero,
              title: Text(
                '${_when(entry["at"])} · ${_status(entry["status"])}',
              ),
              subtitle: Text(entry['reason'] ?? ''),
              trailing: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  if (entry['status'] == 'Completed')
                    IconButton(
                      tooltip: 'Открыть отчёт',
                      icon: const Icon(Icons.description_outlined),
                      onPressed: busy ? null : () => openReport(row, entry),
                    ),
                  const Tooltip(
                    message: 'Открыть чат',
                    child: Icon(Icons.open_in_new),
                  ),
                ],
              ),

              onTap: busy
                  ? null
                  : () => Navigator.pop(context, entry['session'] as String),
            ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: const Text('Автоматизации'),
    content: SizedBox(
      width: 720,
      height: 540,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(widget.folder, maxLines: 1, overflow: TextOverflow.ellipsis),
          Wrap(
            crossAxisAlignment: WrapCrossAlignment.center,
            spacing: 8,
            children: [
              for (final mode in [false, true])
                ChoiceChip(
                  label: Text(mode ? 'События' : 'Расписания'),
                  selected: events == mode,
                  onSelected: busy
                      ? null
                      : (_) {
                          if (mode == events) return;
                          events = mode;
                          rows = [];
                          next = null;
                          pages.removeRange(1, pages.length);
                          load();
                        },
                ),
              IconButton(
                tooltip: 'Обновить',
                onPressed: busy ? null : () => load(),
                icon: const Icon(Icons.refresh),
              ),
              if (!events)
                FilledButton.icon(
                  onPressed: busy ? null : create,
                  icon: const Icon(Icons.add),
                  label: const Text('Создать'),
                ),
            ],
          ),
          Text(
            events
                ? 'Входящие события проекта · страница ${pages.length}'
                : 'Служба rookd должна работать. Время ближайшего запуска и журнала указано по часам компьютера.',
            style: Theme.of(context).textTheme.bodySmall,
          ),
          if (busy) const LinearProgressIndicator(),
          if (error != null)
            Text(
              error!,
              maxLines: 3,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(color: Theme.of(context).colorScheme.error),
            ),
          Expanded(
            child: rows.isEmpty
                ? Center(
                    child: Text(
                      busy
                          ? 'Загрузка…'
                          : events
                          ? 'На странице нет событий проекта'
                          : 'Нет расписаний проекта',
                    ),
                  )
                : ListView.builder(
                    itemCount: rows.length,
                    itemBuilder: (_, i) {
                      final row = rows[i];
                      return events
                          ? ListTile(
                              title: Text(
                                '${row["route"]} · ${_status(row["state"])}',
                              ),
                              subtitle: Text(
                                '${_when(row["received_at"])} · ${row["delivery"]}',
                              ),
                              trailing: const Icon(Icons.chevron_right),
                              onTap: busy ? null : () => inspect(row),
                            )
                          : schedule(row);
                    },
                  ),
          ),
        ],
      ),
    ),
    actions: [
      if (events && pages.length > 1)
        TextButton(
          onPressed: busy
              ? null
              : () {
                  pages.removeLast();
                  load();
                },
          child: const Text('Назад'),
        ),
      if (events && next != null)
        TextButton(
          onPressed: busy
              ? null
              : () {
                  pages.add(next);
                  load();
                },
          child: const Text('Далее'),
        ),
      TextButton(
        onPressed: () => Navigator.pop(context),
        child: const Text('Закрыть'),
      ),
    ],
  );
}

class _Create extends StatefulWidget {
  const _Create(this.folder, this.call);
  final String folder;
  final AutomationCall call;
  @override
  State<_Create> createState() => _Form();
}

class _Form extends State<_Create> {
  final goal = TextEditingController(),
      when = TextEditingController(text: '09:00'),
      zone = TextEditingController(text: 'Europe/Moscow'),
      seconds = TextEditingController(text: '1800'),
      tokens = TextEditingController(text: '65536'),
      iterations = TextEditingController(text: '8');
  String pattern = 'weekdays', stance = 'readonly';
  String? error, id, lastSpec;
  bool saving = false;
  String preset = 'custom';
  final target = TextEditingController();
  static const templates = {
    'custom': 'Своя задача',
    'structured_logs': 'Ошибки за сутки по кодам',
    'logs': 'Утренняя сводка журналов',
    'tests': 'Запуск тестов',
    'review': 'Обзор PR по файлу изменений',
    'repair': 'Диагностика и ремонт',
  };
  static const inputs = {
    'structured_logs': 'Журнал с кодами ошибок',
    'logs': 'Путь к журналу проекта',
    'tests': 'Команда запуска тестов',
    'review': 'Путь к файлу .diff или .patch',
    'repair': 'Симптом сбоя и путь к журналу',
  };
  void choose(String value) {
    preset = value;
    target.clear();
    stance = const {'repair', 'tests'}.contains(value) ? 'assist' : 'readonly';
    if (value == 'logs' || value == 'structured_logs') {
      pattern = 'daily';
      when.text = '09:00';
    }
    error = null;
  }

  static const patterns = {
    'weekdays': 'По будням',
    'daily': 'Ежедневно',
    'weekly': 'Раз в неделю',
    'every': 'Интервал',
    'once': 'Один раз',
  };
  static const samples = {
    'weekdays': '09:00',
    'daily': '09:00',
    'weekly': 'mon 09:00',
    'every': '2h',
    'once': '2030-01-02 09:00',
  };
  @override
  void dispose() {
    for (final c in [target, goal, when, zone, seconds, tokens, iterations]) {
      c.dispose();
    }
    super.dispose();
  }

  int number(TextEditingController c, String name, int max) {
    final n = int.tryParse(c.text.trim());
    if (n == null || n < 1 || n > max) {
      throw Exception('$name · введите число от 1 до $max');
    }
    return n;
  }

  Future<void> save() async {
    if (saving) return;
    setState(() {
      saving = true;
      error = null;
    });
    try {
      if ([
        if (preset == "custom") goal else target,
        when,
        zone,
      ].any((c) => c.text.trim().isEmpty)) {
        throw Exception('Укажите задачу, время и часовой пояс.');
      }
      final spec = <String, dynamic>{
        if (preset == 'structured_logs') 'local_report': 'errors24h',
        'goal': scheduleInstruction(preset, target.text, goal.text),
        'workspace': widget.folder,
        'timing': '$pattern ${when.text.trim()}',
        'timezone': zone.text.trim(),
        'stance': stance,
        'max_seconds': number(seconds, 'Секунды', 604800),
        'max_tokens': number(tokens, 'Токены', 100000000),
        'max_iterations': number(iterations, 'Итерации', 10000),
      };
      final signature = jsonEncode(spec);
      if (lastSpec != signature) {
        id = scheduleId();
        lastSpec = signature;
      }
      if (!await confirm(
            context,
            'Включить расписание?',
            '${spec["goal"]}\n${widget.folder}\n${spec["timing"]} · ${spec["timezone"]}\n${_rights[stance]} · ${spec["max_seconds"]} с · ${spec["max_tokens"]} токенов · ${spec["max_iterations"]} итераций${stance == "autonomous" ? "\n\nРазрешённые действия могут выполняться без вашего участия." : ""}',
            'Включить',
          ) ||
          !mounted) {
        return;
      }
      final result = await widget.call('tasks', {
        'id': id,
        'spec': spec,
      }, false);
      if (result['id'] != id) {
        throw Exception('Служба не подтвердила создание расписания.');
      }
      if (mounted) Navigator.pop(context, true);
    } catch (e) {
      if (mounted) setState(() => error = issue(e));
    } finally {
      if (mounted) setState(() => saving = false);
    }
  }

  Widget field(
    String label,
    TextEditingController c, {
    int lines = 1,
    String? hint,
  }) => TextField(
    enabled: !saving,
    controller: c,
    maxLines: lines,
    decoration: InputDecoration(labelText: label, helperText: hint),
  );
  Widget select(
    String label,
    String current,
    Map<String, String> labels,
    void Function(String) update,
  ) => DropdownButtonFormField<String>(
    key: ValueKey((label, current)),
    initialValue: current,
    isExpanded: true,
    decoration: InputDecoration(labelText: label),
    items: [
      for (final option in labels.entries)
        DropdownMenuItem(value: option.key, child: Text(option.value)),
    ],
    onChanged: saving ? null : (v) => setState(() => update(v!)),
  );
  @override
  Widget build(BuildContext context) => AlertDialog(
    title: const Text('Новое расписание'),
    content: SizedBox(
      width: 560,
      child: SingleChildScrollView(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text(widget.folder),
            select('Шаблон', preset, templates, choose),
            if (inputs[preset] case final String label)
              field(label, target, lines: preset == 'repair' ? 2 : 1),
            if (preset == 'logs')
              const Text(
                'Модель может прочитать исходный журнал. Для локального подсчёта без отправки провайдеру выберите «Ошибки за сутки по кодам».',
              ),
            if (preset == 'structured_logs')
              const Text(
                'Служба Rook подсчитает ошибки локально без запроса к модели. Нужны время с часовым поясом и уровень. Поддерживаются JSON Lines, поля ключ=значение и трассировки Java и Python. Нужен обновлённый rookd. Для других форматов выберите утреннюю сводку.',
              )
            else
              field(
                preset == 'custom'
                    ? 'Задача'
                    : 'Дополнительные указания (необязательно)',
                goal,
                lines: 3,
              ),
            select('Повтор', pattern, patterns, (value) {
              pattern = value;
              when.text = value == 'once' ? '' : samples[value]!;
            }),
            field(
              pattern == 'every' ? 'Интервал' : 'Время',
              when,
              hint: switch (pattern) {
                'weekly' => 'День mon…sun и время, например fri 17:00',
                'every' => 'Минуты, часы или дни, например 30m, 2h, 1d',
                'once' => 'ГГГГ-ММ-ДД ЧЧ:ММ',
                _ => 'ЧЧ:ММ',
              },
            ),
            field(
              'Часовой пояс IANA',
              zone,
              hint: 'Например, Europe/Moscow или UTC',
            ),
            if (preset == 'custom')
              select('Права', stance, _rights, (v) => stance = v)
            else
              ListTile(
                contentPadding: EdgeInsets.zero,
                leading: const Icon(Icons.lock_outline),
                title: Text(_rights[stance]!),
              ),
            if (stance == 'assist')
              const Text(
                'Откройте чат запуска для подтверждения действий. Каждое изменение требует отдельного решения.',
              ),
            const SizedBox(height: 12),
            const Text('Лимиты на один запуск'),
            Row(
              children: [
                Expanded(child: field('Секунды', seconds)),
                const SizedBox(width: 8),
                Expanded(child: field('Токены', tokens)),
                const SizedBox(width: 8),
                Expanded(child: field('Итерации', iterations)),
              ],
            ),
          ],
        ),
      ),
    ),
    actions: [
      if (error != null)
        Text(
          error!,
          maxLines: 3,
          style: TextStyle(color: Theme.of(context).colorScheme.error),
        ),
      TextButton(
        onPressed: saving ? null : () => Navigator.pop(context),
        child: const Text('Отмена'),
      ),
      FilledButton(
        onPressed: saving ? null : save,
        child: const Text('Проверить'),
      ),
    ],
  );
}
