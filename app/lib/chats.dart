import 'dart:async';
import 'dart:convert';
import 'package:flutter/material.dart';
import 'common.dart';
import 'schedule_reports.dart';

String _elapsed(int seconds) {
  if (seconds < 60) return '$seconds с';
  if (seconds < 3600) return '${seconds ~/ 60} мин ${seconds % 60} с';
  return '${seconds ~/ 3600} ч ${seconds ~/ 60 % 60} мин';
}

String activityLine(Json row) {
  if (row['epoch'] == null) return 'Нет активного запуска';
  final stage = switch (row['stage']) {
    'model' => 'Запрос к модели',
    'queued' => 'В очереди',
    'approval' => 'Ждёт подтверждения',
    'question' => 'Ждёт ответа',
    'tool' => row['operation'] ?? 'Инструмент',
    'finished' => 'Завершение',
    _ => 'Запуск',
  };
  return [
    stage,
    if (row['elapsed_secs'] case final int elapsed) _elapsed(elapsed),
    if (row['stalled'] == true && row['idle_secs'] is int)
      'Без прогресса ${_elapsed(row['idle_secs'])}',
  ].join(' · ');
}

String _estimate(dynamic amount) {
  if (amount is! num || !amount.isFinite || amount < 0) return 'нет оценки';
  if (amount > 0 && amount < 0.000001) return '< 0.000001 USD';
  return '${amount.toStringAsFixed(6)} USD';
}

class _Costs extends StatelessWidget {
  const _Costs(this.report);
  final Json report;

  @override
  Widget build(BuildContext context) {
    final models = (report['models'] as List).cast<Json>();
    return AlertDialog(
      title: const Text('Расход по моделям'),
      content: SingleChildScrollView(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              "Ответы в чате · ${_estimate(report['known_usd'])}",
              style: const TextStyle(fontWeight: FontWeight.w600),
            ),
            if (report['branch'] == true)
              const Text('Включена история до создания ветки.'),
            if (models.isEmpty)
              const Text('Для этого чата нет записей по моделям.'),
            for (final row in models) ...[
              const Divider(height: 24),
              Text(
                row['other'] == true
                    ? 'Другие модели'
                    : row['model'] ?? 'Модель неизвестна',
                style: const TextStyle(fontWeight: FontWeight.w600),
              ),
              Text(
                row['reported'] == 0
                    ? 'Токены неизвестны'
                    : "${row['input']} вх. · ${row['output']} вых. токенов",
              ),
              Text("Данные о токенах · ${row['reported']} из ${row['calls']}"),
              Text(
                "Оценено · ${row['priced']} из ${row['calls']} · ${_estimate(row['known_usd'])}",
              ),
            ],
            const Divider(height: 24),
            if (report['has_delegates'] == true)
              Text("Подагенты отдельно · ${_estimate(report['delegated'])}"),
            if ((report['unassigned'] ?? 0) > 0)
              Text("Записей без разбивки · ${report['unassigned']}"),
            const Text(
              'Учтены известные оценки за ответы, включая вспомогательные вызовы. Повторные попытки отдельно не прибавляются. Счёт провайдера может отличаться.',
            ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.pop(context),
          child: const Text('Закрыть'),
        ),
      ],
    );
  }
}

class Chats extends StatefulWidget {
  const Chats(
    this.name,
    this.send, {
    this.pending,
    this.persist,
    this.authorize,
    super.key,
  });
  final Future<bool> Function(Json)? authorize;
  final Json? pending;
  final Future<void> Function(Json? previous, Json? next)? persist;
  final String name;
  final Future<Json> Function(Json) send;
  @override
  State<Chats> createState() => _ChatsState();
}

class _ChatsState extends State<Chats> {
  static const inspection =
      'Исход операции неизвестен. На ПК откройте «Журнал задачи» → «Проверка операций». После проверки обновите статус здесь.';
  final needsReview = <String>{};
  Timer? timer;
  List<Json> rows = [];
  bool canStop = false,
      canContinue = false,
      hasReports = false,
      hasCosts = false,
      canApprove = false;
  bool allowed(String op) => switch (op) {
    'stop' => canStop,
    'continue' => canContinue,
    'costs' => hasCosts,
    'read' => true,
    _ => false,
  };
  bool busy = false;
  int offset = 0, total = 0;
  String message = '';
  late Json? pending = widget.pending;
  String delivery = '';

  Future<void> remember(Json? next) async {
    await widget.persist?.call(pending, next);
    pending = next;
  }

  Future<void> checkDelivery(Json frame) async {
    final saved = pending;
    if (saved == null || !mounted) return;
    if (frame['continue_lookup'] != true) {
      delivery =
          'ПК не поддерживает проверку получения. Проверьте чат на компьютере.';
      return;
    }
    try {
      final result = await widget.send({
        'op': 'continue_status',
        'session': saved['session'],
        'id': saved['id'],
      });
      if (!mounted || saved != pending) return;
      if (result['session'] != saved['session'] ||
          result['id'] != saved['id']) {
        throw const FormatException();
      }
      switch (result['status']) {
        case 'admitted':
          await remember(null);
          delivery = 'ПК принял сообщение. Повторная отправка не нужна.';
        case 'pending':
          delivery = 'ПК зарегистрировал запрос. Запуск ещё не подтверждён.';
        default:
          delivery =
              'Получение не подтверждено. Проверьте чат перед новой отправкой.';
      }
    } catch (_) {
      delivery =
          'Не удалось проверить получение. Сообщение не отправлено повторно.';
    }
  }

  Future<void> forgetDelivery() async {
    if (busy || pending == null) return;
    final saved = pending;
    if (!await confirm(
      context,
      'Снять отметку?',
      'Проверьте чат на компьютере. Сообщение могло дойти. Снятие отметки не отменяет запуск.',
      'Снять отметку',
    )) {
      return;
    }
    if (!mounted || busy || saved != pending) return;
    setState(() => busy = true);
    try {
      await remember(null);
      delivery = '';
    } catch (e) {
      if (mounted) notice(context, issue(e));
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  @override
  void initState() {
    super.initState();
    load();
    timer = Timer.periodic(const Duration(seconds: 15), (_) {
      if (WidgetsBinding.instance.lifecycleState == AppLifecycleState.resumed &&
          ModalRoute.of(context)?.isCurrent == true) {
        load();
      }
    });
  }

  @override
  void dispose() {
    timer?.cancel();
    super.dispose();
  }

  Future<void> load([int? at]) async {
    if (busy) return;
    setState(() => busy = true);
    try {
      final frame = await widget.send({'op': 'list', 'offset': at ?? offset});
      hasReports =
          frame['enabled'] == true && frame['schedule_reports'] == true;
      hasCosts = frame['enabled'] == true && frame['costs'] == true;
      final legacy =
          !frame.containsKey('can_stop') &&
          !frame.containsKey('can_continue') &&
          frame['manage'] == true;
      canApprove =
          widget.authorize != null &&
          frame['enabled'] == true &&
          frame['can_approve'] == true;
      canStop =
          frame['enabled'] == true && (legacy || frame['can_stop'] == true);
      canContinue =
          frame['enabled'] == true && (legacy || frame['can_continue'] == true);
      if (frame['enabled'] != true) {
        rows = [];
        total = 0;
        message =
            'Выберите этот телефон для доступа к чатам в разделе «Телефоны» на ПК и перезапустите доступ.';
      } else {
        offset = at ?? offset;
        total = frame['total'];
        rows = (frame['items'] as List).cast<Json>();
        message = rows.isEmpty ? 'В этом проекте пока нет чатов.' : '';
        await checkDelivery(frame);
      }
    } catch (e) {
      canStop = canContinue = hasReports = hasCosts = canApprove = false;
      message = issue(e);
      rows = [];
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  Future<void> review(Json row) async {
    if (busy ||
        !canApprove ||
        row['pending_approval'] != true ||
        row['epoch'] is! String ||
        row['session'] is! String) {
      return;
    }
    setState(() => busy = true);
    final elapsed = Stopwatch()..start();
    var submitted = false;
    try {
      final scope = {'session': row['session'], 'epoch': row['epoch']};
      final r = await widget.send({'op': 'review', ...scope});
      if (!mounted) return;
      final seconds = r['seconds'];
      final args = r['arguments'];
      if (r['session'] != scope['session'] ||
          r['epoch'] != scope['epoch'] ||
          !const {
            'write_file',
            'edit_file',
            'move_file',
            'delete_file',
            'run_command',
          }.contains(r['tool']) ||
          r['id'] is! String ||
          (r['id'] as String).isEmpty ||
          r['ticket'] is! String ||
          (r['ticket'] as String).isEmpty ||
          seconds is! int ||
          seconds < 1 ||
          seconds > 300 ||
          args is! String ||
          utf8.encode(args).length > 4096 ||
          jsonDecode(args) is! Map) {
        throw const FormatException();
      }
      final choice = await showDialog<bool>(
        context: context,
        builder: (c) => AlertDialog(
          title: const Text('Запрос разрешения'),
          content: SingleChildScrollView(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: [
                Text(widget.name),
                Text(row['title'].toString()),
                Text(
                  'Чат ${row["session"]}',
                  style: const TextStyle(color: dim),
                ),
                const SizedBox(height: 12),
                Text(
                  r['tool'],
                  style: const TextStyle(fontWeight: FontWeight.bold),
                ),
                SelectableText(
                  args,
                  textDirection: TextDirection.ltr,
                  style: const TextStyle(fontFamily: 'monospace'),
                ),
                const SizedBox(height: 12),
                Text(
                  'На момент запроса оставалось до $seconds с. Проверьте все аргументы. Действие может изменить файлы или выполнить команду на ПК.',
                ),
              ],
            ),
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(c),
              child: const Text('Закрыть'),
            ),
            TextButton(
              onPressed: () => Navigator.pop(c, false),
              child: const Text('Отклонить'),
            ),
            FilledButton(
              onPressed: () => Navigator.pop(c, true),
              child: const Text('Разрешить один раз'),
            ),
          ],
        ),
      );
      if (!mounted || choice == null) return;
      if (choice &&
          !await confirm(
            context,
            'Подтвердить действие?',
            '${widget.name} · ${r["tool"]}\nРазрешение действует на один показанный вызов.',
            'Подтвердить',
          )) {
        return;
      }
      if (!mounted || !canApprove) return;
      if (elapsed.elapsed.inSeconds >= seconds) throw const FormatException();
      final decision = <String, dynamic>{
        'op': 'decide',
        ...scope,
        'id': r['id'],
        'ticket': r['ticket'],
        'allow_once': choice,
      };
      if (await widget.authorize?.call(decision) != true) {
        if (mounted) {
          notice(
            context,
            'Проверка владельца отменена. Решение не отправлено.',
          );
        }
        return;
      }
      if (!mounted ||
          !canApprove ||
          ModalRoute.of(context)?.isCurrent != true) {
        return;
      }
      if (elapsed.elapsed.inSeconds >= seconds) throw const FormatException();
      submitted = true;
      final reply = await widget.send(decision);
      if (reply['ok'] != true ||
          reply['id'] != r['id'] ||
          reply['epoch'] != scope['epoch']) {
        throw const FormatException();
      }
      if (mounted) {
        notice(
          context,
          choice
              ? 'Разрешение принято. Выполнение проверяйте в чате.'
              : 'Действие отклонено',
        );
      }
    } catch (_) {
      if (mounted) {
        notice(
          context,
          submitted
              ? 'Нет подтверждения решения. Проверьте чат на ПК.'
              : 'Запрос недоступен или истёк. Проверьте чат на ПК.',
        );
      }
    } finally {
      if (mounted) {
        setState(() => busy = false);
        await load();
      }
    }
  }

  Future<void> control(Json row, String op) async {
    if (!allowed(op)) return;
    final cmd = <String, dynamic>{'op': op, 'session': row['session']};
    if (op == 'stop') {
      if (!await confirm(
        context,
        'Остановить этот запуск?',
        row['title'],
        'Остановить',
      )) {
        return;
      }
      cmd['epoch'] = row['epoch'];
    } else if (op == 'continue') {
      if (pending != null || needsReview.contains(row['session'])) return;
      final text = await ask(
        context,
        'Продолжить чат',
        'Сообщение',
        button: 'Отправить',
        info:
            "${widget.name} · ${row['title']}\nРежим чтения. История чата и содержимое файлов могут попасть к провайдеру модели.",
      );
      if (text == null || text.isEmpty) return;
      if (utf8.encode(text).length > 4096) {
        if (mounted) notice(context, 'Максимум 4096 байт');
        return;
      }
      cmd.addAll({'text': text, 'id': randomId(), 'revision': row['revision']});
    }
    if (!mounted || busy || !allowed(op)) return;
    setState(() => busy = true);
    try {
      if (op == 'continue') {
        if (pending != null) return;
        // Only the correlation IDs go into the encrypted host history.
        await remember({'session': cmd['session'], 'id': cmd['id']});
        delivery = 'Получение не подтверждено.';
        if (!mounted) return;
      }
      final reply = await widget.send(cmd);
      if (!mounted) return;
      if (op == 'continue' &&
          (reply['ok'] == true ||
              reply['enabled'] == false ||
              const {
                'local_check',
                'review_required',
                'denied',
                'invalid',
              }.contains(reply['error']))) {
        await remember(null);
        delivery = '';
      }
      if (!mounted) return;
      if ((op == 'continue' && reply['error'] == 'review_required') ||
          (op == 'read' && reply['review_required'] == true)) {
        setState(() => needsReview.add(row['session'] as String));
        return;
      }
      if (reply['error'] == 'local_check') {
        throw Exception(
          'Запрос требует локальной проверки проекта. Отправьте его на ПК.',
        );
      }
      if (reply['error'] != null || reply['enabled'] == false) {
        throw Exception(
          'Команда недоступна. Проверьте права и актуальность запуска.',
        );
      }
      if (op == 'read' || op == 'costs') setState(() => busy = false);
      if (op == 'costs') {
        if (reply['models'] is! List) throw const FormatException();
        await showDialog<void>(context: context, builder: (_) => _Costs(reply));
      } else if (op == 'read') {
        if (!reply.containsKey('reply') ||
            (reply['reply'] != null && reply['reply'] is! String)) {
          throw const FormatException();
        }
        setState(() => needsReview.remove(row['session']));
        await showDialog<void>(
          context: context,
          builder: (c) => AlertDialog(
            title: const Text('Последний ответ · до 4096 знаков'),
            content: SingleChildScrollView(
              child: SelectableText(
                reply['reply'] ?? 'Пока нет завершённого ответа.',
              ),
            ),
            actions: [
              TextButton(
                onPressed: () => Navigator.pop(c),
                child: const Text('Закрыть'),
              ),
            ],
          ),
        );
      } else if (reply['ok'] == true) {
        notice(context, 'Команда принята');
      }
    } catch (e) {
      if (mounted) notice(context, issue(e));
    } finally {
      if (mounted) {
        setState(() => busy = false);
        await load();
      }
    }
  }

  @override
  Widget build(BuildContext context) => Scaffold(
    appBar: AppBar(
      title: Text(widget.name),
      actions: [
        if (hasReports)
          IconButton(
            tooltip: 'Отчёты по расписанию',
            icon: const Icon(Icons.event_note),
            onPressed: busy
                ? null
                : () => Navigator.push(
                    context,
                    MaterialPageRoute<void>(
                      builder: (_) => ScheduleReports(widget.send),
                    ),
                  ),
          ),
        IconButton(
          onPressed: busy ? null : () => load(0),
          icon: const Icon(Icons.refresh),
        ),
      ],
    ),
    body: SafeArea(
      child: ListView(
        padding: const EdgeInsets.all(16),
        children: [
          const Text(
            'Агенты и чаты',
            style: TextStyle(fontSize: 24, fontWeight: FontWeight.bold),
          ),
          const SizedBox(height: 12),
          if (busy) const LinearProgressIndicator(),
          if (message.isNotEmpty) Text(message),
          if (pending != null || delivery.isNotEmpty)
            Card(
              child: Padding(
                padding: const EdgeInsets.all(14),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      delivery.isEmpty
                          ? 'Получение не подтверждено.'
                          : delivery,
                    ),
                    if (pending != null) ...[
                      Text(
                        'Чат ${pending!["session"]}',
                        style: const TextStyle(color: dim),
                      ),
                      TextButton(
                        onPressed: busy ? null : forgetDelivery,
                        child: const Text('Снять отметку'),
                      ),
                    ],
                  ],
                ),
              ),
            ),
          for (final row in rows)
            Card(
              color: panel,
              child: Padding(
                padding: const EdgeInsets.all(14),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      row['title'].toString().isEmpty
                          ? 'Без названия'
                          : row['title'],
                      maxLines: 3,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        fontWeight: FontWeight.w600,
                        fontSize: 17,
                      ),
                    ),
                    const SizedBox(height: 6),
                    Text(
                      "${row['agent']}  ·  ${row['model']}",
                      style: const TextStyle(color: dim),
                    ),
                    Text(
                      activityLine(row),
                      style: TextStyle(
                        color: row['epoch'] == null ? dim : mint,
                      ),
                    ),
                    if (row['input_tokens'] is int &&
                        row['output_tokens'] is int)
                      Text(
                        "Чат · ${row['input_tokens']} вх. · ${row['output_tokens']} вых. токенов",
                        style: const TextStyle(color: dim),
                      ),
                    if (needsReview.contains(row['session']))
                      const Text(
                        inspection,
                        style: TextStyle(color: Colors.amber),
                      ),
                    Wrap(
                      children: [
                        TextButton(
                          onPressed: busy ? null : () => control(row, 'read'),
                          child: Text(
                            needsReview.contains(row['session'])
                                ? 'Обновить статус'
                                : 'Ответ',
                          ),
                        ),
                        if (hasCosts)
                          TextButton(
                            onPressed: busy
                                ? null
                                : () => control(row, 'costs'),
                            child: const Text('Расход'),
                          ),
                        if (canApprove &&
                            row['epoch'] is String &&
                            row['pending_approval'] == true)
                          FilledButton(
                            onPressed: busy ? null : () => review(row),
                            child: const Text('Проверить действие'),
                          ),
                        if (canStop && row['epoch'] != null)
                          TextButton(
                            onPressed: busy ? null : () => control(row, 'stop'),
                            child: const Text('Стоп'),
                          ),
                        if (canContinue &&
                            !needsReview.contains(row['session']) &&
                            pending == null &&
                            row['epoch'] == null)
                          TextButton(
                            onPressed: busy
                                ? null
                                : () => control(row, 'continue'),
                            child: const Text('Продолжить'),
                          ),
                      ],
                    ),
                  ],
                ),
              ),
            ),
          if (total > 16)
            Row(
              mainAxisAlignment: MainAxisAlignment.spaceBetween,
              children: [
                IconButton(
                  onPressed: busy || offset == 0
                      ? null
                      : () => load(offset - 16),
                  icon: const Icon(Icons.chevron_left),
                ),
                Text('${offset + 1}–${offset + rows.length} из $total'),
                IconButton(
                  onPressed: busy || offset + 16 >= total
                      ? null
                      : () => load(offset + 16),
                  icon: const Icon(Icons.chevron_right),
                ),
              ],
            ),
        ],
      ),
    ),
  );
}
