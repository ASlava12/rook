import 'dart:async';
import 'dart:convert';
import 'package:flutter/material.dart';
import 'common.dart';
import 'local_api.dart';

Future<Json> telegramRequest(String origin, Json request) async =>
    (await localRequest(
          origin,
          'telegram',
          post: request,
        ).timeout(const Duration(seconds: 10)))
        as Json;

typedef TelegramSend = Future<Json> Function(Json);

enum _Page {
  routes('Чаты'),
  inputs('Входящие'),
  outbox('Исходящие');

  const _Page(this.label);
  final String label;
}

class TelegramPanel extends StatefulWidget {
  const TelegramPanel(this.send, this.sessions, {super.key});
  final TelegramSend send;
  final Set<String> sessions;
  @override
  State<TelegramPanel> createState() => _TelegramPanelState();
}

class _TelegramPanelState extends State<TelegramPanel> {
  _Page page = _Page.routes;
  Json? status, detail;
  List<Json> rows = [];
  final cursors = <Object?>[null];
  Object? next;
  bool busy = false;
  String? error;

  @override
  void initState() {
    super.initState();
    load();
  }

  Future<void> load({_Page? section, Object? after, bool back = false}) async {
    if (busy) return;
    final target = section ?? page;
    final stack = section == null ? [...cursors] : <Object?>[null];
    if (back && stack.length > 1) stack.removeLast();
    if (after != null) stack.add(after);
    setState(() {
      busy = true;
      detail = null;
      error = null;
    });
    try {
      final current = await widget.send({'action': 'status'});
      if (!mounted) return;
      final result = await widget.send({
        'action': target.name,
        'after': stack.last,
      });
      final entries = (result[target.name] as List)
          .cast<Json>()
          .where((e) => widget.sessions.contains(e['session']))
          .toList();
      final cursor = result['after'];
      if (cursor != null && stack.contains(cursor)) {
        throw const FormatException();
      }
      status = current;
      page = target;
      rows = entries;
      next = cursor;
      cursors
        ..clear()
        ..addAll(stack);
    } catch (_) {
      rows = [];
      status = null;
      next = null;
      error = 'Не удалось прочитать очередь Telegram.';
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  Future<Json> inspect(Json row) async {
    final incoming = page == _Page.inputs;
    final key = incoming ? 'update' : 'id';
    final value = await widget.send({
      'action': incoming ? 'input' : 'inspect',
      key: row[key],
    });
    if (row[key] == null ||
        value[key] != row[key] ||
        value['session'] != row['session'] ||
        !widget.sessions.contains(value['session']) ||
        value['text'] is! String) {
      throw const FormatException();
    }
    return value;
  }

  Future<void> view(Json row) async {
    if (busy) return;
    if (page == _Page.routes) {
      Navigator.pop(context, row['session']);
      return;
    }
    setState(() {
      busy = true;
      error = null;
    });
    try {
      detail = await inspect(row);
    } catch (_) {
      error = 'Запись недоступна. Обновите список.';
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  Future<void> resolve(bool retry) async {
    if (busy || page != _Page.outbox || detail == null) return;
    final item = detail!;
    final action = retry ? 'Повторить отправку' : 'Снять с отправки';
    final note = await ask(
      context,
      'Решение по доставке',
      'Причина',
      button: 'Далее',
    );
    if (!mounted || note == null) return;
    if (note.trim().isEmpty || utf8.encode(note).length > 512) {
      setState(() => error = 'Укажите причину от 1 до 512 байт.');
      return;
    }
    if (!await confirm(
          context,
          '$action?',
          'Чат ${item["chat"]} · тема ${item["topic"]} · попыток ${item["attempts"]}\n${retry ? "Проверьте чат. Повтор может создать дубликат." : "Это отменит дальнейшие попытки доставки."}\n\n${item["text"]}\n\nПричина — $note',
          action,
        ) ||
        !mounted) {
      return;
    }
    setState(() {
      busy = true;
      error = null;
    });
    bool submitted = false;
    try {
      final current = await inspect(item);
      if (!mounted) return;
      for (final key in ['state', 'attempts', 'chat', 'topic', 'text']) {
        if (current[key] != item[key]) throw const FormatException();
      }
      submitted = true;
      final reply = await widget.send({
        'action': retry ? 'retry' : 'discard',
        'id': item['id'],
        'attempts': item['attempts'],
        'note': note,
      });
      if (reply['id'] != item['id'] ||
          reply['state'] != (retry ? 'pending' : 'discarded')) {
        throw const FormatException();
      }
    } catch (_) {
      error = submitted
          ? 'Результат решения неизвестен. Проверьте очередь и чат перед повтором.'
          : 'Доставка изменилась или недоступна. Обновите список.';
      detail = null;
      rows = [];
      next = null;
      return;
    } finally {
      if (mounted) setState(() => busy = false);
    }
    if (mounted) await load();
  }

  String destination(Json row) => 'Чат ${row["chat"]} · тема ${row["topic"]}';
  Widget message(Json item) {
    final state = item['state'];
    final outgoing = page == _Page.outbox;
    final canRetry = outgoing && const ['failed', 'uncertain'].contains(state);
    return ListView(
      children: [
        Text(destination(item)),
        Text(
          'Состояние · $state${outgoing ? " · попыток ${item['attempts']}" : ""}',
        ),
        if (item['error'] != null) Text(item['error'].toString()),
        if (item['note'] != null) Text('Решение · ${item["note"]}'),
        const Divider(),
        SelectableText(item['text'] as String),
        const Divider(),
        Wrap(
          spacing: 8,
          children: [
            TextButton(
              onPressed: busy
                  ? null
                  : () => Navigator.pop(context, item['session']),
              child: const Text('Открыть чат Rook'),
            ),
            if (canRetry)
              OutlinedButton(
                onPressed: busy ? null : () => resolve(true),
                child: const Text('Повторить отправку'),
              ),
            if (canRetry || outgoing && state == 'pending')
              TextButton(
                onPressed: busy ? null : () => resolve(false),
                child: const Text('Снять с отправки'),
              ),
          ],
        ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) => Dialog(
    child: SizedBox(
      width: 700,
      height: 560,
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(
              children: [
                if (detail != null)
                  IconButton(
                    tooltip: 'К списку',
                    onPressed: busy ? null : load,
                    icon: const Icon(Icons.arrow_back),
                  ),
                Expanded(
                  child: Text(
                    'Telegram',
                    style: Theme.of(context).textTheme.titleLarge,
                  ),
                ),
                IconButton(
                  tooltip: 'Обновить',
                  onPressed: busy ? null : load,
                  icon: const Icon(Icons.refresh),
                ),
                const CloseButton(),
              ],
            ),
            if (status != null)
              Text(
                status!['enabled'] != true
                    ? 'Бот отключён. Настройте [telegram] в config.toml.'
                    : status!['adapter_error'] != null
                    ? 'Ошибка адаптера Telegram. Проверьте rookd.'
                    : 'Бот включён · неопределённых доставок у бота — ${status!["uncertain"]}',
              ),
            if (error != null)
              Text(
                error!,
                style: TextStyle(color: Theme.of(context).colorScheme.error),
              ),
            if (busy) const LinearProgressIndicator(),
            if (detail != null)
              Expanded(child: message(detail!))
            else ...[
              Wrap(
                spacing: 8,
                children: [
                  for (final s in _Page.values)
                    ChoiceChip(
                      label: Text(s.label),
                      selected: page == s,
                      onSelected: busy ? null : (_) => load(section: s),
                    ),
                ],
              ),
              const Text(
                'Показаны только записи открытого проекта на этой странице.',
              ),
              Expanded(
                child: rows.isEmpty
                    ? Center(
                        child: Text(
                          busy ? 'Загрузка…' : 'Нет записей на странице',
                        ),
                      )
                    : ListView(
                        children: [
                          for (final row in rows)
                            ListTile(
                              title: Text(
                                page == _Page.inputs
                                    ? 'Обновление №${row["update"]}'
                                    : destination(row),
                              ),
                              subtitle: Text(
                                '${row["state"] ?? "Rook"} · ${row["session"]}',
                              ),
                              trailing: const Icon(Icons.chevron_right),
                              onTap: busy ? null : () => view(row),
                            ),
                        ],
                      ),
              ),
              Row(
                mainAxisAlignment: MainAxisAlignment.end,
                children: [
                  TextButton(
                    onPressed: busy || cursors.length == 1
                        ? null
                        : () => load(back: true),
                    child: const Text('Назад'),
                  ),
                  Text('${cursors.length}'),
                  TextButton(
                    onPressed: busy || next == null
                        ? null
                        : () => load(after: next),
                    child: const Text('Далее'),
                  ),
                ],
              ),
            ],
          ],
        ),
      ),
    ),
  );
}
