import 'package:flutter/material.dart';
import 'common.dart';

class ScheduleReports extends StatefulWidget {
  const ScheduleReports(this.send, {super.key});
  final Future<Json> Function(Json) send;
  @override
  State<ScheduleReports> createState() => _ScheduleReportsState();
}

class _ScheduleReportsState extends State<ScheduleReports> {
  List<String> cursors = [];
  List<Json> rows = [];
  bool busy = false, more = false, failed = false;

  @override
  void initState() {
    super.initState();
    load([]);
  }

  Future<void> request(Future<void> Function() action) async {
    if (busy) return;
    setState(() {
      busy = true;
      failed = false;
    });
    try {
      await action();
    } catch (_) {
      rows = [];
      more = false;
      cursors = [];
      failed = true;
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  Future<void> load(List<String> stack) => request(() async {
    final page = await widget.send({
      'op': 'reports',
      if (stack.isNotEmpty) 'before': stack.last,
    });
    if (page['error'] != null || page['enabled'] == false) {
      throw StateError('unavailable');
    }
    rows = (page['items'] as List).cast<Json>().toList();
    cursors = stack;
    more = page['more'] == true && rows.isNotEmpty;
  });

  String time(Json row) => DateTime.fromMillisecondsSinceEpoch(
    (row['at'] as int) * 1000,
  ).toString().substring(0, 16);

  Future<void> open(Json row) => request(() async {
    final body = await widget.send({'op': 'report', 'session': row['session']});
    if (body['error'] != null ||
        body['enabled'] == false ||
        body['session'] != row['session'] ||
        body['reply'] is! String) {
      throw StateError('unavailable');
    }
    if (!mounted || ModalRoute.of(context)?.isCurrent != true) return;
    setState(() => busy = false);
    await showDialog<void>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(time(row)),
        content: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              SelectableText(
                body['reply'] == '' ? 'Пустой ответ' : body['reply'],
              ),
              if (body['more'] == true)
                const Text('Показаны первые 4096 символов.'),
            ],
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(ctx),
            child: const Text('Закрыть'),
          ),
        ],
      ),
    );
  });

  @override
  Widget build(BuildContext context) => Scaffold(
    appBar: AppBar(
      title: const Text('Отчёты по расписанию'),
      actions: [
        IconButton(
          tooltip: 'Обновить отчёты',
          onPressed: busy ? null : () => load([]),
          icon: const Icon(Icons.refresh),
        ),
      ],
    ),
    body: SafeArea(
      child: RefreshIndicator(
        onRefresh: () => load([]),
        child: ListView(
          physics: const AlwaysScrollableScrollPhysics(),
          children: [
            if (busy) const LinearProgressIndicator(),
            if (rows.isEmpty && !busy)
              Padding(
                padding: const EdgeInsets.all(20),
                child: Text(
                  failed
                      ? 'Не удалось получить отчёт. Проверьте соединение и доступ к чатам.'
                      : 'Пока нет отчётов об успешных запусках.',
                ),
              ),
            for (final row in rows)
              ListTile(
                title: Text(row['title']),
                subtitle: Text(time(row)),
                trailing: const Icon(Icons.chevron_right),
                onTap: busy ? null : () => open(row),
              ),
            Row(
              mainAxisAlignment: MainAxisAlignment.spaceEvenly,
              children: [
                if (cursors.isNotEmpty)
                  TextButton(
                    onPressed: busy
                        ? null
                        : () => load(cursors.sublist(0, cursors.length - 1)),
                    child: const Text('Новее'),
                  ),
                if (more)
                  TextButton(
                    onPressed: busy
                        ? null
                        : () => load([
                            ...cursors,
                            rows.last['session'] as String,
                          ]),
                    child: const Text('Старее'),
                  ),
              ],
            ),
          ],
        ),
      ),
    ),
  );
}
