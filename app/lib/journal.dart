import 'package:flutter/material.dart';
import 'common.dart';
import 'recovery.dart';

typedef JournalRead = Future<Json?> Function(String path);

class TaskJournal extends StatefulWidget {
  const TaskJournal({
    super.key,
    required this.read,
    this.session,
    this.recovery,
  });
  final RecoveryRequest? recovery;
  final String? session;
  final JournalRead read;
  @override
  State<TaskJournal> createState() => _TaskJournalState();
}

class _TaskJournalState extends State<TaskJournal> {
  late Future<Json?> snapshot = widget.read('tasks');

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: Row(
      children: [
        const Expanded(child: Text('Журнал задачи')),
        IconButton(
          tooltip: 'Обновить журнал',
          icon: const Icon(Icons.refresh),
          onPressed: () => setState(() {
            snapshot = widget.read('tasks');
          }),
        ),
      ],
    ),
    content: SizedBox(
      width: 620,
      height: 560,
      child: FutureBuilder<Json?>(
        future: snapshot,
        builder: (context, state) {
          if (state.connectionState != ConnectionState.done) {
            return const Center(child: CircularProgressIndicator());
          }
          if (state.hasError) {
            return Text('Журнал недоступен. ${issue(state.error!)}');
          }
          final task = state.data;
          if (task == null) {
            return const Text('В этом чате пока нет сохранённой задачи.');
          }
          final steps = (task['steps'] as List).cast<Json>();
          final remaining = steps.where((s) => s['done'] != true);
          final evidence = task['evidence'] as Json? ?? {};
          final goal = evidence['goal_event'];
          final unknown = evidence['uncertain_calls'] as List? ?? [];
          final results = evidence['results'] as List? ?? [];
          const status = {
            'running': 'В работе',
            'interrupted': 'Прервано',
            'needs_review': 'Нужна проверка',
            'reviewed': 'Проверено',
            'incomplete': 'Не завершено',
            'complete': 'Завершено',
            'end_turn': 'Ход окончен',
            'cancelled': 'Отменено',
            'failed': 'Ошибка',
            'blocked': 'Заблокировано',
            'stopped': 'Остановлено',
            'time': 'Лимит времени',
            'steps': 'Лимит шагов',
            'budget': 'Лимит бюджета',
            'max_tokens': 'Лимит токенов',
          };
          const kinds = {
            'requirement': 'Требование',
            'assumption': 'Предположение',
            'action': 'Действие',
          };
          const tools = {
            'file_change': 'Изменение файла',
            'command': 'Команда',
            'inspection': 'Чтение',
            'delegation': 'Подзадача',
            'other': 'Инструмент',
          };
          Widget heading(String text) => Padding(
            padding: const EdgeInsets.only(top: 16, bottom: 6),
            child: Text(text, style: Theme.of(context).textTheme.titleMedium),
          );
          Widget event(int seq, String title) => ExpansionTile(
            tilePadding: EdgeInsets.zero,
            title: Text('#$seq · $title'),
            children: [EventPage(read: widget.read, seq: seq)],
          );
          return ListView(
            key: ObjectKey(task),
            children: [
              Text(
                status[task['status']] ?? task['status'],
                style: const TextStyle(color: mint),
              ),
              if (unknown.isNotEmpty ||
                  evidence['review_required'] == true ||
                  task['status'] == 'needs_review') ...[
                heading('Проверьте перед повтором'),
                const Text(
                  'Исход операций неизвестен. Сначала проверьте фактические изменения.',
                  style: TextStyle(color: Colors.amber),
                ),
                if (unknown.isEmpty)
                  const Text(
                    'Проверка может относиться к предыдущей задаче или связанной подзадаче.',
                  ),
                if (widget.session != null)
                  SelectableText(
                    'rook session recovery ${widget.session} --family',
                  ),
                for (final seq in unknown)
                  event(seq, 'Вызов без подтверждения'),
              ],
              heading('Исходная цель'),
              if (goal is int)
                EventPage(read: widget.read, seq: goal, goal: true)
              else
                const Text('Нет ссылки на исходное сообщение.'),
              if (steps.isNotEmpty) ...[
                heading(
                  'План · отмечено ${steps.length - remaining.length} из ${steps.length}',
                ),
                if (remaining.isNotEmpty)
                  Text('Первый открытый пункт · ${remaining.first['index']}'),
                for (final step in steps)
                  ListTile(
                    contentPadding: EdgeInsets.zero,
                    leading: Icon(
                      step['done'] == true
                          ? Icons.check_circle_outline
                          : Icons.circle_outlined,
                      color: step['done'] == true ? mint : dim,
                    ),
                    title: Text(step['step']),
                    subtitle: Text(
                      "${step['index']} · ${kinds[step['kind']] ?? 'Действие'}",
                    ),
                  ),
              ],
              heading('Результаты инструментов'),
              if (evidence['partial'] == true)
                const Text(
                  'Показана только часть истории.',
                  style: TextStyle(color: Colors.amber),
                ),
              if (results.isEmpty)
                const Text('Нет сохранённых результатов.')
              else
                const Text(
                  'Ответ инструмента сам по себе не подтверждает выполнение цели.',
                ),
              for (final row in results)
                event(
                  row['result_id'],
                  "${tools[row['kind']] ?? 'Инструмент'} · ${switch (row['failed']) {
                    true => 'ошибка',
                    false => 'получен ответ',
                    _ => 'статус неизвестен',
                  }}",
                ),
            ],
          );
        },
      ),
    ),
    actions: [
      if (widget.recovery != null && widget.session != null)
        TextButton.icon(
          icon: const Icon(Icons.fact_check_outlined),
          label: const Text('Проверка операций'),
          onPressed: () async {
            await showDialog<void>(
              context: context,
              barrierDismissible: false,
              builder: (_) => RecoveryDialog(
                session: widget.session!,
                request: widget.recovery!,
              ),
            );
            if (mounted) setState(() => snapshot = widget.read('tasks'));
          },
        ),
      TextButton(
        onPressed: () => Navigator.pop(context),
        child: const Text('Закрыть'),
      ),
    ],
  );
}

class EventPage extends StatefulWidget {
  const EventPage({
    super.key,
    this.chatOnly = false,
    this.startOffset = 0,
    required this.read,
    required this.seq,
    this.goal = false,
  });
  final JournalRead read;
  final int seq;
  final bool goal;
  final bool chatOnly;
  final int startOffset;
  @override
  State<EventPage> createState() => _EventPageState();
}

class _EventPageState extends State<EventPage> {
  Future<Json?> load(int offset) =>
      widget.read('history/${widget.seq}?offset=$offset');
  late Future<Json?> page = load(widget.startOffset);
  @override
  Widget build(BuildContext context) => FutureBuilder<Json?>(
    future: page,
    builder: (context, state) {
      if (state.connectionState != ConnectionState.done) {
        return const LinearProgressIndicator();
      }
      final data = state.data;
      final entry = data?['entry'];
      if (data == null ||
          entry?['seq'] != widget.seq ||
          (widget.chatOnly &&
              (entry['internal'] != false ||
                  !(widget.goal ? const {'user'} : const {'assistant', 'reply'})
                      .contains(entry['kind']))) ||
          (widget.goal && entry['kind'] != 'user')) {
        return Text('Запись #${widget.seq} недоступна.');
      }
      return Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          SelectableText(entry['body'] ?? ''),
          Wrap(
            children: [
              for (final (field, label) in [
                ('previous_offset', 'Назад'),
                ('next_offset', 'Далее'),
              ])
                if (data[field] is int)
                  TextButton(
                    onPressed: () => setState(() {
                      page = load(data[field]);
                    }),
                    child: Text(label),
                  ),
            ],
          ),
        ],
      );
    },
  );
}
