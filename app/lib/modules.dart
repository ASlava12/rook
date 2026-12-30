import 'dart:async';
import 'dart:convert';
import 'package:flutter/material.dart';
import 'common.dart';
import 'local_api.dart';
import 'module_field.dart';
export 'module_field.dart' show formValues;

Future<Json> moduleRequest(String origin, String session, Json body) async {
  if (!RegExp(r'^[0-7][0-9A-HJKMNP-TV-Z]{25}$').hasMatch(session)) {
    throw const FormatException('Invalid session');
  }
  return await localRequest(
        origin,
        'sessions/$session/mcp-apps',
        post: body,
      ).timeout(const Duration(seconds: 65))
      as Json;
}

class ModulePanel extends StatefulWidget {
  const ModulePanel(this.send, {super.key});
  final Future<Json> Function(Json) send;
  @override
  State<ModulePanel> createState() => _ModulePanelState();
}

class _ModulePanelState extends State<ModulePanel> {
  bool busy = false, reviewing = false;
  String? error, result, lease;
  Json? picked;
  List<Json>? items, fields;
  int offset = 0;
  int? next;
  final values = <String, String>{};
  Future<void> closeLease() async {
    final id = lease;
    lease = null;
    if (id != null) {
      try {
        await widget.send({'action': 'close', 'app': id});
      } catch (_) {
        /* Daemon expires abandoned views. */
      }
    }
  }

  @override
  void dispose() {
    unawaited(closeLease());
    super.dispose();
  }

  Future<void> run(Future<void> Function() task) async {
    if (busy) return;
    setState(() {
      busy = true;
      error = null;
    });
    try {
      await task();
    } catch (e) {
      error = e is FormatException
          ? e.message
          : 'Запрос отклонён или соединение прервано. Проверьте настройки MCP, права и аргументы.';
    } finally {
      if (mounted) {
        setState(() {
          busy = false;
          reviewing = false;
        });
      }
    }
  }

  void load(int start) => run(() async {
    await closeLease();
    if (!mounted) return;
    picked = null;
    result = null;
    items = null;
    final page = await widget.send({'action': 'forms', 'offset': start});
    items = (page['items'] as List).cast<Json>();
    offset = start;
    next = page['next'];
  });
  void bind(Json item) => run(() async {
    final send = widget.send;
    final form = await send({'action': 'bind_form', ...item});
    final id = form['app'] as String;
    if (!mounted) {
      await send({'action': 'close', 'app': id});
      return;
    }
    lease = id;
    if (form['server'] != item['server'] || form['tool'] != item['tool']) {
      await closeLease();
      throw const FormatException('Изменился каталог MCP');
    }
    picked = item;
    final controls = form.containsKey('controls')
        ? form['controls']
        : form['fields'];
    fields = (controls as List?)?.cast<Json>();
    values.clear();
  });
  Future<void> invoke() => run(() async {
    final item = picked!;
    final args = formValues(fields, values);
    if (utf8.encode(jsonEncode(args)).length > 32768) {
      throw const FormatException('Аргументы превышают 32 КиБ');
    }
    final id = lease!;
    final pending = await widget.send({
      'action': 'prepare',
      'app': id,
      'arguments': args,
      'tool': item['tool'],
    });
    if (!mounted) return;
    if (pending['app'] != id ||
        pending['server'] != item['server'] ||
        pending['generation'] != item['generation'] ||
        pending['tool'] != item['tool'] ||
        pending['nonce'] is! String ||
        pending['arguments'] is! String) {
      await closeLease();
      throw const FormatException('Запрос изменился. Откройте модуль заново.');
    }
    setState(() => reviewing = true);
    final yes = await confirm(
      context,
      'Разрешить один вызов?',
      '${item['server']} / ${item['tool']}\n\n${pending['arguments']}\n\nСервер получит исходные значения, включая скрытые секреты.',
      'Выполнить',
    );
    if (!mounted) return;
    try {
      final reply = await widget.send({
        'action': 'confirm',
        'app': id,
        'nonce': pending['nonce'],
        'approved': yes,
      });
      if (yes) {
        result = (reply['content'] as List)
            .map((part) => part['text'] as String)
            .join('\n');
        if (reply['isError'] != false) {
          error =
              'Инструмент сообщил об ошибке. Проверьте результат перед повтором.';
        }
      } else {
        picked = null;
      }
    } catch (_) {
      error = yes
          ? 'Исход неизвестен. Проверьте изменения перед повтором.'
          : 'Вызов отменён.';
    } finally {
      await closeLease();
    }
  });
  @override
  Widget build(BuildContext context) => Dialog(
    child: SizedBox(
      width: 650,
      height: 540,
      child: Padding(
        padding: const EdgeInsets.all(20),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(
              children: [
                if (picked != null)
                  IconButton(
                    onPressed: busy ? null : () => load(offset),
                    icon: const Icon(Icons.arrow_back),
                    tooltip: 'К списку',
                  ),
                Expanded(
                  child: Text(
                    picked == null
                        ? 'Модули MCP'
                        : '${picked!['server']} / ${picked!['tool']}',
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    style: Theme.of(context).textTheme.titleLarge,
                  ),
                ),
                const CloseButton(),
              ],
            ),
            if (busy && !reviewing) const LinearProgressIndicator(),
            if (error != null)
              Text(
                error!,
                style: TextStyle(color: Theme.of(context).colorScheme.error),
              ),
            Expanded(
              child: ListView(
                children: [
                  if (items == null)
                    const Text(
                      'Подключайте только доверенные серверы. Чтение каталога может запустить настроенные программы. Для доступа нужен apps_enabled = true в [mcp_connections].',
                    ),
                  if (picked == null) ...[
                    if (items?.isEmpty == true)
                      const Text('Нет подключённых инструментов.'),
                    for (final item in items ?? <Json>[])
                      ListTile(
                        title: Text(item['tool']),
                        subtitle: Text(item['server']),
                        onTap: busy ? null : () => bind(item),
                      ),
                  ] else if (result != null)
                    SelectableText(result!)
                  else if (lease != null) ...[
                    if (fields == null)
                      TextFormField(
                        initialValue: values[''] ?? '{}',
                        maxLines: 8,
                        enabled: !busy,
                        decoration: const InputDecoration(
                          labelText: 'Аргументы JSON',
                        ),
                        onChanged: (v) => values[''] = v,
                      )
                    else ...[
                      if (fields!.isEmpty)
                        const Text('Аргументы не требуются.'),
                      for (final f in fields!)
                        ModuleField(
                          f,
                          values[f['name']] ?? '',
                          key: ValueKey(f['name']),
                          busy: busy,
                          changed: (v) => setState(() {
                            if (v == null) {
                              values.remove(f['name']);
                            } else {
                              values[f['name']] = v;
                            }
                          }),
                        ),
                    ],
                  ],
                ],
              ),
            ),
            Wrap(
              alignment: WrapAlignment.end,
              spacing: 10,
              children: [
                if (picked == null) ...[
                  if (offset > 0)
                    TextButton(
                      onPressed: busy ? null : () => load(offset - 40),
                      child: const Text('Назад'),
                    ),
                  if (next != null)
                    TextButton(
                      onPressed: busy ? null : () => load(next!),
                      child: const Text('Далее'),
                    ),
                  FilledButton(
                    onPressed: busy ? null : () => load(0),
                    child: Text(
                      items == null ? 'Загрузить каталог' : 'Обновить',
                    ),
                  ),
                ] else if (lease != null)
                  FilledButton(
                    onPressed: busy ? null : invoke,
                    child: const Text('Проверить аргументы'),
                  )
                else if (result != null && result!.length <= 12000)
                  OutlinedButton(
                    onPressed: busy
                        ? null
                        : () => Navigator.pop(
                            context,
                            'Данные внешнего инструмента MCP\n${jsonEncode({'server': picked!['server'], 'tool': picked!['tool'], 'result': result})}',
                          ),
                    child: const Text('В черновик'),
                  ),
              ],
            ),
          ],
        ),
      ),
    ),
  );
}
