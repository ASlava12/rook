import 'dart:convert';
import 'package:flutter/material.dart';
import 'common.dart';

typedef RecoveryRequest =
    Future<dynamic> Function(String session, Json? review, String? after);

class RecoveryDialog extends StatefulWidget {
  const RecoveryDialog({
    super.key,
    required this.session,
    required this.request,
  });
  final String session;
  final RecoveryRequest request;

  @override
  State<RecoveryDialog> createState() => _RecoveryDialogState();
}

class _RecoveryDialogState extends State<RecoveryDialog> {
  final note = TextEditingController();
  static final id = RegExp(r'^[0-7][0-9A-HJKMNP-TV-Z]{25}$');
  List<Json> pending = [];
  Json? selected;
  bool busy = true;
  String? error;
  bool saved = false;
  String? root;
  String? next;
  bool laterPage = false;

  @override
  void initState() {
    super.initState();
    load();
  }

  @override
  void dispose() {
    note.dispose();
    super.dispose();
  }

  Future<void> load([String? after]) async {
    setState(() {
      busy = true;
      error = null;
      selected = null;
      pending = [];
      note.clear();
    });
    try {
      final response = await widget.request(widget.session, null, after);
      final family = response is Json ? response : null;
      final rows = (family == null ? response : family['owners']) as List;
      final currentRoot = family == null ? null : family['root'] as String;
      final cursor = family?['next'] as String?;
      if ((currentRoot != null && !id.hasMatch(currentRoot)) ||
          (after != null && (currentRoot == null || root != currentRoot)) ||
          (cursor != null &&
              (!id.hasMatch(cursor) ||
                  rows.isEmpty ||
                  cursor != rows.last['session'] ||
                  (after != null && cursor.compareTo(after) <= 0)))) {
        throw const FormatException();
      }
      final items = <Json>[];
      for (final row in rows.cast<Json>()) {
        final owner = row['session'] as String;
        if (!id.hasMatch(owner)) throw const FormatException();
        for (final op in (row['unknown'] as List).cast<Json>()) {
          if (!id.hasMatch(op['id'] as String)) throw const FormatException();
          // A fork can retain an operation from an earlier session. The
          // receipt containing the block owns the acknowledgement.
          items.add({
            ...op,
            'owner': owner,
            'workspace': row['workspace'] as String?,
            'running': row['status'] == 'running',
          });
        }
      }
      pending = items;
      root = currentRoot;
      next = cursor;
      laterPage = after != null;
    } catch (_) {
      error = 'Не удалось прочитать состояние операций. Обновите список.';
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  bool get valid =>
      note.text.trim().isNotEmpty && utf8.encode(note.text).length <= 4096;

  Future<void> submit() async {
    final op = selected;
    if (busy || op == null || !valid || op['running'] == true) return;
    setState(() => busy = true);
    try {
      final result = await widget.request(op['owner'], {
        'operation': op['id'],
        'note': note.text,
      }, null);
      if (result is! Json || result['acknowledged'] != op['id']) {
        throw const FormatException();
      }
      if (!mounted) return;
      saved = true;
      await load();
    } catch (_) {
      if (!mounted) return;
      setState(() {
        selected = null;
        pending = [];
        error =
            'Сохранение не подтверждено. Обновите список перед новой проверкой.';
        busy = false;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final op = selected;
    return PopScope(
      canPop: !busy,
      child: AlertDialog(
        title: const Text('Проверка операций'),
        content: SizedBox(
          width: 560,
          child: busy
              ? const LinearProgressIndicator()
              : ListView(
                  shrinkWrap: true,
                  children: [
                    if (error != null)
                      Text(error!)
                    else if (op != null) ...[
                      Text('${op["tool"]} · вызов #${op["call_seq"]}'),
                      SelectableText(
                        'Сессия ${op["owner"]}\nОперация ${op["id"]}',
                      ),
                      if (op['workspace'] is String)
                        SelectableText('Каталог сессии ${op["workspace"]}'),
                      if (op['session'] != op['owner'])
                        SelectableText('Источник ${op["session"]}'),
                      const SizedBox(height: 12),
                      const Text('Аргументы из журнала могут быть сокращены.'),
                      SelectableText(op['arguments'] as String),
                      const SizedBox(height: 16),
                      const Text(
                        'Сверьте фактические изменения с целью. После проверки всех операций агент снова сможет вносить изменения. Команда не запустится автоматически.',
                      ),
                      const SizedBox(height: 12),
                      TextField(
                        controller: note,
                        minLines: 2,
                        maxLines: 4,
                        onChanged: (_) => setState(() {}),
                        decoration: InputDecoration(
                          labelText: 'Что проверено и что обнаружено',
                          border: const OutlineInputBorder(),
                          helperText:
                              'Заметка сохранится в журнале. Не вводите секреты.',
                          errorText: utf8.encode(note.text).length > 4096
                              ? 'Максимум 4096 байт'
                              : null,
                        ),
                      ),
                    ] else ...[
                      if (saved)
                        const Text(
                          'Проверка записана. Выполнение задачи не возобновлялось.',
                        ),
                      if (root == null)
                        const Text(
                          'Служба показывает только этот чат и его подзадачи. Для проверки всего дерева обновите службу.',
                        )
                      else if (pending.isEmpty && !laterPage)
                        const Text(
                          'В дереве задачи нет операций с неизвестным результатом.',
                        )
                      else ...[
                        SelectableText('Корневая сессия $root'),
                        if (pending.isEmpty && laterPage)
                          const Text(
                            'Больше операций нет. Обновите список для возврата к началу.',
                          ),
                      ],
                      if (root == null && pending.isEmpty)
                        const Text(
                          'В этом чате и его подзадачах нет операций с неизвестным результатом.',
                        ),
                      for (final item in pending)
                        ListTile(
                          title: Text(
                            '${item["tool"]} · вызов #${item["call_seq"]}',
                          ),
                          subtitle: Text(
                            '${item["owner"] == widget.session ? "Текущая сессия" : "Связанная сессия"} ${item["owner"]}${item["running"] == true ? "\nСначала остановите активный ход." : ""}',
                          ),
                          trailing: const Icon(Icons.chevron_right),
                          onTap: item['running'] == true
                              ? null
                              : () => setState(() {
                                  selected = item;
                                  note.clear();
                                }),
                        ),
                      if (next != null)
                        TextButton(
                          onPressed: () => load(next),
                          child: const Text('Следующая страница'),
                        ),
                    ],
                  ],
                ),
        ),
        actions: [
          if (op == null) ...[
            TextButton(
              onPressed: busy ? null : load,
              child: const Text('Обновить список'),
            ),
            TextButton(
              onPressed: busy ? null : () => Navigator.pop(context),
              child: const Text('Закрыть'),
            ),
          ] else ...[
            TextButton(
              onPressed: busy ? null : () => setState(() => selected = null),
              child: const Text('Назад'),
            ),
            FilledButton(
              onPressed: busy || !valid ? null : submit,
              child: const Text('Записать проверку'),
            ),
          ],
        ],
      ),
    );
  }
}
