import 'package:flutter/material.dart';
import 'common.dart';

class DeviceJobs extends StatefulWidget {
  const DeviceJobs(this.device, this.request, {super.key});
  final String device;
  final Future<Json> Function(Json) request;

  @override
  State<DeviceJobs> createState() => _DeviceJobsState();
}

class _DeviceJobsState extends State<DeviceJobs> {
  static const labels = {
    'pending': 'До запуска',
    'queued': 'В очереди',
    'running': 'Выполняется',
    'paused': 'Пауза',
    'retry_wait': 'Ожидает повтора',
    'completed': 'Завершено',
    'cancelled': 'Отменено',
    'blocked': 'Заблокировано',
    'limited': 'Лимит',
    'unavailable': 'Проверьте запуск на ПК',
  };
  List<Json> jobs = [];
  String? after, next;
  String warning = '';
  bool busy = false;
  @override
  void initState() {
    super.initState();
    load();
  }

  Future<void> load({String? cursor, Json? cancel}) async {
    if (busy) return;
    setState(() {
      busy = true;
      warning = '';
    });
    try {
      if (cancel != null) {
        try {
          await widget.request({
            'action': 'cancel_controller_job',
            'device': widget.device,
            'id': cancel['id'],
            'generation': cancel['generation'],
          });
        } catch (e) {
          warning =
              'Отмена не подтверждена. Проверьте обновлённый статус. ${issue(e)}';
        }
      }
      final data = await widget.request({
        'action': 'controller_jobs',
        'device': widget.device,
        'after': cursor,
      });
      if (data['device'] != widget.device) throw const FormatException();
      jobs = (data['jobs'] as List).cast<Json>();
      after = cursor;
      next = data['after'];
    } catch (e) {
      jobs = [];
      next = null;
      warning = '$warning Не удалось прочитать задания. ${issue(e)}'.trim();
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  Future<void> stop(Json row) async {
    final accepted = await confirm(
      context,
      'Отменить задание?',
      "${row['route']} · ${row['id']}\nАктивная операция может завершиться после отмены. Уже сделанные изменения сохранятся.",
      'Отменить задание',
    );
    if (accepted && mounted) await load(cursor: after, cancel: row);
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: const Text('Задания телефона'),
    content: SizedBox(
      width: 600,
      height: 420,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          SelectableText(widget.device),
          const Text(
            'Показаны сохранённые задания этой регистрации. Продолжения обычных чатов проверяйте отдельно.',
            style: TextStyle(color: dim),
          ),
          if (busy) const LinearProgressIndicator(),
          if (warning.isNotEmpty)
            Text(
              warning,
              maxLines: 3,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(color: Colors.orange),
            ),
          if (!busy && warning.isEmpty && jobs.isEmpty)
            const Text('Сохранённых заданий нет.'),
          Expanded(
            child: ListView(
              children: [
                for (final row in jobs)
                  ListTile(
                    contentPadding: EdgeInsets.zero,
                    title: Text(
                      "${row['route']} · ${labels[row['status']] ?? 'Статус неизвестен'}",
                    ),
                    subtitle: SelectableText(
                      [
                        row['id'],
                        DateTime.fromMillisecondsSinceEpoch(
                          row['received_at'] * 1000,
                        ).toString().split('.').first,
                        if (row['run'] != null) "Запуск ${row['run']}",
                        if (row['active'] == true)
                          'Операция ещё не закрыта. Проверьте её результат.',
                      ].join('\n'),
                    ),
                    trailing: row['can_cancel'] == true
                        ? TextButton(
                            onPressed: busy ? null : () => stop(row),
                            child: const Text('Отменить'),
                          )
                        : null,
                  ),
              ],
            ),
          ),
        ],
      ),
    ),
    actions: [
      if (after != null)
        TextButton(
          onPressed: busy ? null : () => load(),
          child: const Text('В начало'),
        ),
      if (next != null)
        TextButton(
          onPressed: busy ? null : () => load(cursor: next),
          child: const Text('Далее'),
        ),
      TextButton(
        onPressed: busy ? null : () => load(cursor: after),
        child: const Text('Обновить'),
      ),
      TextButton(
        onPressed: () => Navigator.pop(context),
        child: const Text('Закрыть'),
      ),
    ],
  );
}
