import 'dart:async';
import 'dart:typed_data';
import 'dart:convert';
import 'package:file_selector/file_selector.dart';
import 'package:flutter/material.dart';
import 'common.dart';
import 'schema_reader.dart';
import 'secret_prompt.dart';

class SchemaPanel extends StatefulWidget {
  const SchemaPanel({super.key});
  @override
  State<SchemaPanel> createState() => _SchemaPanelState();
}

class _SchemaPanelState extends State<SchemaPanel> {
  DatabaseKind kind = DatabaseKind.sqlite;
  final host = TextEditingController(),
      port = TextEditingController(),
      database = TextEditingController(),
      user = TextEditingController(),
      search = TextEditingController();
  String? file, ca, caName, error;
  SchemaGrant? pending;
  List<ColumnInfo>? rows;
  final selected = <ColumnInfo>{};
  bool picking = false;
  @override
  void dispose() {
    pending?.revoke();
    for (final field in [host, port, database, user, search]) {
      field.dispose();
    }
    super.dispose();
  }

  void reset() {
    rows = null;
    selected.clear();
    search.clear();
    error = null;
  }

  void change(DatabaseKind next) {
    setState(() {
      reset();
      kind = next;
      ca = null;
      caName = null;
      file = null;
      host.clear();
      database.clear();
      user.clear();
      port.text = kind.port.toString();
    });
  }

  Future<void> pick(bool certificate) async {
    setState(() {
      picking = true;
      error = null;
    });
    try {
      final item = await openFile();
      if (item == null || !mounted) return;
      if (certificate) {
        if (await item.length() > 16384) {
          throw const FormatException();
        }
        final bytes = BytesBuilder(copy: false);
        await for (final block in item.openRead()) {
          if (bytes.length + block.length > 16384) {
            throw const FormatException();
          }
          bytes.add(block);
        }
        final text = utf8.decode(bytes.takeBytes());
        if (!mounted) return;
        if (!text.trim().startsWith('-----BEGIN CERTIFICATE-----') ||
            text.contains('PRIVATE KEY')) {
          throw const FormatException();
        }
        ca = text;
        caName = item.name;
      } else {
        file = item.path;
      }
    } catch (_) {
      error = certificate
          ? 'Нужен открытый PEM-сертификат до 16 КиБ.'
          : 'Ошибка выбора файла.';
    } finally {
      if (mounted) setState(() => picking = false);
    }
  }

  Future<void> read() async {
    if (pending != null || picking) return;
    final grant = kind == DatabaseKind.sqlite
        ? SchemaGrant.sqlite(file ?? '')
        : SchemaGrant.server(
            kind,
            host.text.trim(),
            int.tryParse(port.text) ?? 0,
            database.text,
            user.text,
            ca: ca,
          );
    setState(() {
      reset();
      pending = grant;
    });
    try {
      final data = await grant.read(
        approve: (text) => confirm(
          context,
          'Прочитать схему один раз?',
          '$text\n\nБудут прочитаны имена схем, таблиц, столбцов и типы. Используйте доверенный источник.',
          'Разрешить',
        ),
        password: (target) => showDialog<String>(
          context: context,
          builder: (_) => SecretPrompt(
            title: 'Подключиться один раз?',
            destination: target,
            label: 'Пароль',
          ),
        ),
      );
      if (mounted && pending == grant) {
        rows = data;
      }
    } catch (e) {
      if (mounted && pending == grant) {
        error = switch (e) {
          FormatException() => e.message,
          StateError() => 'Запрос отменён.',
          TimeoutException() => 'Превышено время ожидания.',
          _ => 'Проверьте наличие rook-schema.exe.',
        };
      }
    } finally {
      grant.revoke();
      if (mounted && pending == grant) setState(() => pending = null);
    }
  }

  void draft() {
    final data = jsonEncode({
      'engine': kind.name,
      'columns': selected.map((r) => r.fields).toList(),
    });
    if (utf8.encode(data).length > 16384) {
      setState(() => error = 'Сократите выбор до 16 КиБ.');
      return;
    }
    Navigator.pop(context, 'Метаданные базы данных\n$data');
  }

  Widget field(String label, TextEditingController controller) => TextField(
    enabled: pending == null && !picking,
    controller: controller,
    autocorrect: false,
    enableSuggestions: false,
    decoration: InputDecoration(labelText: label),
  );
  @override
  Widget build(BuildContext context) {
    final busy = pending != null || picking;
    final q = search.text.toLowerCase().trim();
    final visible =
        rows
            ?.where(
              (r) => r.fields.values.any((s) => s.toLowerCase().contains(q)),
            )
            .toList() ??
        [];
    final hidden = selected.difference(visible.toSet()).length;
    return Dialog(
      child: SizedBox(
        width: 660,
        height: 580,
        child: Padding(
          padding: const EdgeInsets.all(18),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                children: [
                  if (rows != null)
                    IconButton(
                      icon: const Icon(Icons.arrow_back),
                      tooltip: 'Параметры подключения',
                      onPressed: () => setState(reset),
                    ),
                  Expanded(
                    child: Text(
                      'Схема базы данных',
                      style: Theme.of(context).textTheme.titleLarge,
                    ),
                  ),
                  const CloseButton(),
                ],
              ),
              if (error != null)
                Text(
                  error!,
                  style: TextStyle(color: Theme.of(context).colorScheme.error),
                ),
              if (rows == null) ...[
                Expanded(
                  child: ListView(
                    children: [
                      Wrap(
                        spacing: 8,
                        children: [
                          for (final engine in DatabaseKind.values)
                            ChoiceChip(
                              label: Text(engine.label),
                              selected: kind == engine,
                              onSelected: busy
                                  ? null
                                  : (v) {
                                      if (v) change(engine);
                                    },
                            ),
                        ],
                      ),
                      const SizedBox(height: 16),
                      if (kind == DatabaseKind.sqlite) ...[
                        const Text(
                          'Выберите закрытую копию SQLite. Открытые базы с журналом изменений не поддерживаются.',
                        ),
                        OutlinedButton(
                          onPressed: busy ? null : () => pick(false),
                          child: const Text('Выбрать файл SQLite'),
                        ),
                        if (file != null) Text(file!),
                      ] else ...[
                        const Text(
                          'Подключение по TLS. Используйте учётную запись с правами чтения. Пароль запрашивается перед подключением.',
                        ),
                        Row(
                          children: [
                            Expanded(child: field('Сервер', host)),
                            const SizedBox(width: 14),
                            SizedBox(width: 92, child: field('Порт', port)),
                          ],
                        ),
                        field('База данных', database),
                        field('Пользователь', user),
                        if (caName == null)
                          TextButton(
                            onPressed: busy ? null : () => pick(true),
                            child: const Text('Добавить сертификат CA · PEM'),
                          )
                        else
                          ListTile(
                            title: Text(caName!),
                            trailing: IconButton(
                              icon: const Icon(Icons.clear),
                              onPressed: busy
                                  ? null
                                  : () => setState(() {
                                      ca = null;
                                      caName = null;
                                    }),
                            ),
                          ),
                      ],
                    ],
                  ),
                ),
                if (pending != null)
                  OutlinedButton(
                    onPressed: () {
                      pending?.revoke();
                      setState(() {
                        pending = null;
                        error = 'Чтение отменено.';
                      });
                    },
                    child: const Text('Отозвать'),
                  )
                else
                  FilledButton(
                    onPressed:
                        busy || kind == DatabaseKind.sqlite && file == null
                        ? null
                        : read,
                    child: const Text('Прочитать схему'),
                  ),
              ] else ...[
                TextField(
                  controller: search,
                  onChanged: (_) => setState(() {}),
                  decoration: const InputDecoration(
                    hintText: 'Поиск по схеме, таблице, столбцу или типу',
                    prefixIcon: Icon(Icons.search),
                  ),
                ),
                Expanded(
                  child: visible.isEmpty
                      ? const Center(child: Text('Столбцы не найдены'))
                      : ListView.builder(
                          itemCount: visible.length,
                          itemBuilder: (context, index) {
                            final item = visible[index];
                            final checked = selected.contains(item);
                            return CheckboxListTile(
                              value: checked,
                              title: Text(item.column),
                              subtitle: Text(
                                '${item.schema}.${item.table} · ${item.type}',
                              ),
                              onChanged: !checked && selected.length >= 40
                                  ? null
                                  : (v) => setState(() {
                                      error = null;
                                      if (v == true) {
                                        selected.add(item);
                                      } else {
                                        selected.remove(item);
                                      }
                                    }),
                            );
                          },
                        ),
                ),
                Wrap(
                  spacing: 8,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    Text(
                      'Выбрано ${selected.length}/40${hidden > 0 ? " · скрыто $hidden" : ""}',
                    ),
                    TextButton(
                      onPressed: selected.isEmpty
                          ? null
                          : () => setState(selected.clear),
                      child: const Text('Снять выбор'),
                    ),
                    FilledButton(
                      onPressed: busy || selected.isEmpty || hidden > 0
                          ? null
                          : draft,
                      child: const Text('В черновик'),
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
}
