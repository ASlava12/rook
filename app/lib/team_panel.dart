import 'dart:convert';
import 'package:flutter/material.dart';
import 'common.dart';

bool validTeamName(String value, int limit) =>
    value.isNotEmpty &&
    utf8.encode(value).length <= limit &&
    RegExp(r'^[\p{L}\p{N}_-]+$', unicode: true).hasMatch(value);

class TeamPanel extends StatefulWidget {
  const TeamPanel(this.data, this.initial, {super.key});
  final Json data;
  final Json? initial;
  @override
  State<TeamPanel> createState() => _TeamPanelState();
}

class _TeamPanelState extends State<TeamPanel> {
  late final boards = (widget.data['boards'] as Json?) ?? <String, dynamic>{};
  late final profiles = widget.data['roles'] as Json;
  late final name = TextEditingController(
    text:
        widget.initial?['name'] as String? ??
        (boards.length == 1 ? boards.keys.first : ''),
  );
  late final role = TextEditingController(
    text: widget.initial?['role'] as String? ?? '',
  );
  @override
  void dispose() {
    name.dispose();
    role.dispose();
    super.dispose();
  }

  Widget lastBudget(Json report) {
    final usage = report['usage'] as Json;
    String usd(num amount) =>
        (amount / 1e9).toStringAsFixed(9).replaceFirst(RegExp(r'\.?0+$'), '');
    final allocated = usage['allocated'] as num? ?? 0;
    final remote = allocated > 0
        ? 'Выделено удалённым агентам · ${usd(allocated)} USD\n'
        : '';
    return Text(
      'Последний ход с лимитом · учтено ${usd(usage["committed"])} из ${usd(report["limit_nano_usd"])} USD\n'
      '$remote'
      'В том числе без подтверждения · ${usd(usage["uncertain"])} USD\n'
      'Локальных запросов разрешено ${usage["admitted"]}, отклонено ${usage["refused"]}',
    );
  }

  Widget reports(Json board) {
    final tasks = (board['tasks'] as List? ?? []).cast<Json>();
    final notes = (board['notes'] as List? ?? []).cast<Json>();
    final roster = board['roles'] as Json? ?? {};
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        const Divider(),
        Text(
          'Сохранённая доска · выполнено ${tasks.where((task) => task["done"] == true).length}/${tasks.length}',
        ),
        if (board['last_budget'] case final Json report) lastBudget(report),
        for (final t in tasks)
          ListTile(
            dense: true,
            leading: Icon(
              t['done'] == true
                  ? Icons.check_circle_outline
                  : Icons.circle_outlined,
            ),
            title: Text('#${t["id"]}  ${t["title"]}'),
            subtitle: t['note'] == null ? null : Text(t['note'] as String),
          ),
        for (final n in notes) SelectableText('• ${n["text"]}'),
        for (final entry in roster.entries)
          ExpansionTile(
            key: ValueKey('${name.text}/${entry.key}'),
            title: Text(entry.key),
            subtitle: Text('${entry.value.last["status"]}'),
            children: [
              for (final r in (entry.value as List).cast<Json>().reversed)
                ListTile(
                  title: Text(r['task'] as String),
                  subtitle: SelectableText(
                    '${r["status"]} · ${r["session"]}\n${r["reply"]}',
                  ),
                ),
            ],
          ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    final board = boards[name.text] as Json?;
    final selected = profiles[role.text] as Json?;
    final valid =
        validTeamName(name.text, 48) &&
        (role.text.isEmpty ||
            validTeamName(role.text, 32) &&
                (profiles.isEmpty || selected != null));
    void update(String _) => setState(() {});
    return AlertDialog(
      title: const Text('Команда на один запрос'),
      content: SizedBox(
        width: 560,
        height: 430,
        child: ListView(
          children: [
            if (widget.data['team_budget_usd'] case final num budget)
              Text('Лимит на ход команды · $budget USD'),
            if (boards.isNotEmpty)
              Wrap(
                spacing: 6,
                children: [
                  for (final key in boards.keys)
                    ChoiceChip(
                      label: Text(key),
                      selected: key == name.text,
                      onSelected: (_) => setState(() => name.text = key),
                    ),
                ],
              ),
            TextField(
              controller: name,
              onChanged: update,
              decoration: InputDecoration(
                labelText: 'Имя доски',
                helperText: 'Буквы, цифры, дефис, подчёркивание · до 48 байт',
                errorText: name.text.isNotEmpty && !validTeamName(name.text, 48)
                    ? 'Проверьте имя доски'
                    : null,
              ),
            ),
            const SizedBox(height: 10),
            Wrap(
              spacing: 6,
              children: [
                ChoiceChip(
                  label: const Text('Координатор'),
                  selected: role.text.isEmpty,
                  onSelected: (_) => setState(role.clear),
                ),
                for (final key in profiles.keys)
                  ChoiceChip(
                    label: Text(key),
                    selected: key == role.text,
                    onSelected: (_) => setState(() => role.text = key),
                  ),
              ],
            ),
            if (profiles.isEmpty)
              TextField(
                controller: role,
                onChanged: update,
                decoration: const InputDecoration(
                  labelText: 'Роль напрямую',
                  helperText: 'До 32 байт. Пустое поле оставляет координатора.',
                ),
              ),
            if (selected != null)
              Padding(
                padding: const EdgeInsets.symmetric(vertical: 10),
                child: SelectableText(
                  'Модель ${selected["model"]} · шагов ${selected["max_steps"]} · токенов ${selected["max_tokens"]}\n${selected["worktree"] == true ? "Отдельный Git worktree" : "Общая папка разрешена"}\nИнструменты · ${(selected["tools"] as List).join(", ")}',
                ),
              ),
            if (board != null) reports(board),
          ],
        ),
      ),
      actions: [
        if (widget.initial != null)
          TextButton(
            onPressed: () => Navigator.pop(context, <String, dynamic>{}),
            child: const Text('Без команды'),
          ),
        TextButton(
          onPressed: () => Navigator.pop(context),
          child: const Text('Отмена'),
        ),
        FilledButton(
          onPressed: !valid
              ? null
              : () => Navigator.pop(context, <String, dynamic>{
                  'name': name.text,
                  if (role.text.isNotEmpty) 'role': role.text,
                }),
          child: const Text('Выбрать'),
        ),
      ],
    );
  }
}
