import 'package:flutter/material.dart';
import 'common.dart';
import 'local_api.dart';

Future<Json> sessionChoice(String origin, String id, {Json? choice}) async {
  final route = 'sessions/$id/model-selection';
  final data = await localRequest(origin, route, post: choice) as Json;
  if (choice == null) {
    if (data['revision'] is! int || data['pending'] is! bool) {
      throw const FormatException('Служба не вернула настройки модели.');
    }
  } else if (data['id'] != choice['id'] ||
      data['expected_revision'] != choice['expected_revision'] ||
      data['model'] != choice['model'] ||
      data['effort'] != choice['effort'] ||
      data['revision'] != choice['expected_revision'] + 1 ||
      data['status'] != 'queued') {
    throw const FormatException('Выбор не подтверждён. Обновите чат.');
  }
  return data;
}

class ModelPicker extends StatefulWidget {
  const ModelPicker(this.settings, this.view, {super.key});
  final Json settings;
  final Json? view;
  @override
  State<ModelPicker> createState() => _ModelPickerState();
}

class _ModelPickerState extends State<ModelPicker> {
  late final models = (widget.settings['models'] as List)
      .whereType<String>()
      .toSet();
  late final efforts = (widget.settings['efforts'] as List)
      .whereType<String>()
      .toSet();
  late String model = widget.view?['selected'] ?? widget.settings['model'];
  late String effort =
      widget.view?['selected_effort'] ?? widget.settings['effort'];
  @override
  Widget build(BuildContext context) => AlertDialog(
    title: const Text('Модель и рассуждения'),
    content: SizedBox(
      width: 430,
      child: SingleChildScrollView(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const SizedBox(height: 8),
            DropdownButtonFormField<String>(
              isExpanded: true,
              initialValue: models.contains(model) ? model : null,
              decoration: const InputDecoration(labelText: 'Модель'),
              items: [
                for (final alias in models)
                  DropdownMenuItem(
                    value: alias,
                    child: Text(alias, overflow: TextOverflow.ellipsis),
                  ),
              ],
              onChanged: (v) {
                if (v != null) setState(() => model = v);
              },
            ),
            const SizedBox(height: 18),
            const Text('Интенсивность рассуждений'),
            const SizedBox(height: 6),
            Wrap(
              spacing: 6,
              runSpacing: 4,
              children: [
                for (final level in efforts)
                  ChoiceChip(
                    label: Text(level),
                    selected: level == effort,
                    onSelected: (_) => setState(() => effort = level),
                  ),
              ],
            ),
            const SizedBox(height: 14),
            if (widget.view?['last_effective'] != null)
              Text('Последняя модель · ${widget.view!["last_effective"]}'),
            if (widget.view?['pending'] == true)
              const Text(
                'Есть выбор для следующего запроса.',
                style: TextStyle(color: mint),
              ),
            const Text(
              'Поддержка рассуждений зависит от модели. При смене провайдера история чата может быть передана новому провайдеру.',
              style: TextStyle(color: dim),
            ),
          ],
        ),
      ),
    ),
    actions: [
      TextButton(
        onPressed: () => Navigator.pop(context),
        child: const Text('Отмена'),
      ),
      FilledButton(
        onPressed: !models.contains(model) || !efforts.contains(effort)
            ? null
            : () => Navigator.pop(context, <String, dynamic>{
                if (widget.view != null) ...{
                  'id': randomId(),
                  'expected_revision': widget.view!['revision'],
                },
                'model': model,
                'effort': effort,
              }),
        child: const Text('Для следующего запроса'),
      ),
    ],
  );
}

class ContextUsage extends StatelessWidget {
  const ContextUsage(this.used, this.size, {super.key, this.load});
  final int used, size;
  final Future<Json> Function()? load;

  void _open(BuildContext context) {
    final snapshot = Future.sync(load!).timeout(const Duration(seconds: 10));
    showDialog<void>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Бюджет контекста'),
        scrollable: true,
        content: SizedBox(
          width: 410,
          child: FutureBuilder<Json>(
            future: snapshot,
            builder: (context, result) {
              if (result.hasError) {
                return const Text(
                  'Не удалось получить данные сессии. Закройте окно и повторите попытку.',
                );
              }
              final data = result.data;
              if (data == null) return const LinearProgressIndicator();
              return _ContextReport(data);
            },
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context),
            child: const Text('Закрыть'),
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final ratio = size > 0 ? (used / size).clamp(0.0, 1.0) : 0.0;
    return Tooltip(
      message: size > 0
          ? 'Контекст · $used из $size токенов'
          : 'Бюджет контекста',
      child: TextButton(
        onPressed: load == null ? null : () => _open(context),
        style: TextButton.styleFrom(minimumSize: const Size(36, 36)),
        child: size <= 0
            ? const Icon(Icons.donut_small_outlined, size: 19)
            : Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  SizedBox.square(
                    dimension: 14,
                    child: CircularProgressIndicator(
                      value: ratio,
                      backgroundColor: panel,
                      strokeWidth: 2,
                      color: ratio >= .85 ? Colors.orangeAccent : mint,
                    ),
                  ),
                  const SizedBox(width: 5),
                  Text(
                    '${(ratio * 100).round()}%',
                    style: const TextStyle(color: dim, fontSize: 12),
                  ),
                ],
              ),
      ),
    );
  }
}

class _ContextReport extends StatelessWidget {
  const _ContextReport(this.data);
  final Json data;

  @override
  Widget build(BuildContext context) {
    final saved = data['last_request'];
    final catalog = saved is Json ? saved['catalog'] : null;
    final budget = catalog is Json ? catalog['recall_budget'] : null;
    final allocation = catalog is Json ? catalog['allocation'] : null;
    final targets = allocation is Json ? allocation['targets'] : null;
    Widget row(String label, dynamic number) => Padding(
      padding: const EdgeInsets.symmetric(vertical: 4),
      child: Row(
        children: [
          Expanded(child: Text(label)),
          const SizedBox(width: 12),
          Text(number is int ? '$number' : '—'),
        ],
      ),
    );
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        const Text('Оценка в токенах', style: TextStyle(color: dim)),
        row('История для следующего хода', data['live_tokens']),
        if (catalog is Json) ...[
          const Divider(height: 28),
          const Text(
            'Последняя попытка запроса',
            style: TextStyle(color: mint),
          ),
          row('Входной контекст', catalog['used_tokens']),
          if (allocation is Json && targets is Json) ...[
            row('Окно модели', allocation['window']),
            row('Резерв для ответа', allocation['reserve_output']),
            const Divider(height: 28),
            row('Инструкции и источники', allocation['instructions']),
            row('Схемы инструментов', allocation['schemas']),
            row('Задача и уточнения', allocation['task']),
            row('Служебные данные', allocation['overhead']),
            const Divider(height: 28),
            const Row(
              children: [
                Expanded(
                  child: Text('Категория', style: TextStyle(color: dim)),
                ),
                SizedBox(
                  width: 76,
                  child: Text(
                    'Занято',
                    textAlign: TextAlign.end,
                    style: TextStyle(color: dim),
                  ),
                ),
                SizedBox(
                  width: 90,
                  child: Text(
                    'Ориентир',
                    textAlign: TextAlign.end,
                    style: TextStyle(color: dim),
                  ),
                ),
              ],
            ),
            for (final (key, label) in const [
              ('memory', 'Память'),
              ('results', 'Код и результаты'),
              ('history', 'История'),
            ])
              Padding(
                padding: const EdgeInsets.symmetric(vertical: 6),
                child: Row(
                  children: [
                    Expanded(child: Text(label)),
                    SizedBox(
                      width: 76,
                      child: Text(
                        allocation[key] is int
                            ? allocation[key].toString()
                            : '—',
                        textAlign: TextAlign.end,
                      ),
                    ),
                    SizedBox(
                      width: 90,
                      child: Text(
                        targets[key] is int ? targets[key].toString() : '—',
                        textAlign: TextAlign.end,
                        style: const TextStyle(color: dim),
                      ),
                    ),
                  ],
                ),
              ),
            const SizedBox(height: 8),
            const Text(
              'Для истории и результатов указаны ориентиры. Объём памяти дополнительно ограничен порогом сжатия.',
              style: TextStyle(color: dim),
            ),
            if (budget is Json) ...[
              const Divider(height: 28),
              row('Порог сжатия', budget['threshold']),
              row('Лимит памяти с учётом JSON', budget['allowance']),
              row('Память после экранирования', budget['included']),
            ],
          ] else if (budget is Json) ...[
            row('Окно модели', budget['window']),
            row('Резерв для ответа', budget['reserve_output']),
            row('Порог сжатия', budget['threshold']),
            const Divider(height: 28),
            row('Сообщения до добавления памяти', budget['messages']),
            if (catalog['delivery'] == 'prompt')
              const Text(
                'Схемы инструментов входят в сообщения.',
                style: TextStyle(color: dim),
              )
            else
              row('Схемы инструментов', budget['native_schemas']),
            row('Накладные расходы', budget['overhead']),
            row('Доступно для памяти', budget['allowance']),
            row('Добавлено из памяти', budget['included']),
            if (budget['allowance'] case int limit when limit > 0)
              if (budget['included'] case int used)
                LinearProgressIndicator(
                  value: (used / limit).clamp(0.0, 1.0),
                  color: mint,
                ),
          ] else
            const Text(
              'Для этого запроса нет разбивки по памяти.',
              style: TextStyle(color: dim),
            ),
        ] else
          const Text(
            'Записанных запросов пока нет.',
            style: TextStyle(color: dim),
          ),
      ],
    );
  }
}
