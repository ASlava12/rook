import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:file_selector/file_selector.dart';
import 'package:flutter/material.dart';
import 'package:path/path.dart' as path;
import 'isolated_call.dart';

bool officeFile(String file) =>
    const {'.docx', '.xlsx'}.contains(path.extension(file).toLowerCase());

class Excerpt {
  const Excerpt(this.sheet, this.location, this.text, this.formula);
  final String sheet, location, text;
  final bool formula;
  String get label => sheet.isEmpty
      ? 'Абзац $location'
      : '$sheet · $location${formula ? " · сохранённое значение формулы" : ""}';
  Map<String, Object> get fields => {
    if (sheet.isNotEmpty) 'sheet': sheet,
    (sheet.isEmpty ? 'paragraph' : 'cell'): location,
    'text': text,
    if (formula) 'cached': true,
  };
}

class OfficeRead {
  final _call = IsolatedCall(office: true);
  bool _cancelled = false, _used = false;
  void revoke() {
    _cancelled = true;
    _call.revoke();
  }

  Future<List<Excerpt>> read(String file, {String? executable}) async {
    if (_used || _cancelled) {
      throw StateError('Grant inactive');
    }
    _used = true;
    const limit = 16 * 1024 * 1024;
    if (!officeFile(file) ||
        !path.isAbsolute(file) ||
        file.startsWith(r'\\') ||
        file.startsWith('//') ||
        await FileSystemEntity.type(file, followLinks: false) !=
            FileSystemEntityType.file) {
      throw const FormatException(
        'Выберите локальный файл .docx или .xlsx без ссылок.',
      );
    }
    final buf = BytesBuilder(copy: false);
    await for (final bytes in File(file).openRead()) {
      if (_cancelled) {
        throw StateError('Cancelled');
      }
      if (buf.length + bytes.length > limit) {
        throw const FormatException('Размер документа превышает 16 МиБ.');
      }
      buf.add(bytes);
    }
    final type = file.toLowerCase().endsWith('.docx') ? 68 : 88;
    final result = await _call.run([
      Uint8List.fromList([type]),
      buf.takeBytes(),
    ], executable: executable);
    return (jsonDecode(result) as List)
        .map((e) => Excerpt(e[0], e[1], e[2], e[3]))
        .toList();
  }
}

class OfficePanel extends StatefulWidget {
  const OfficePanel(this.file, {super.key, this.reader});
  final String file;
  final Future<List<Excerpt>> Function()? reader;
  static Future<String?> pick() async {
    final item = await openFile(
      acceptedTypeGroups: const [
        XTypeGroup(label: 'Word, Excel', extensions: ['docx', 'xlsx']),
      ],
    );
    return item?.path;
  }

  @override
  State<OfficePanel> createState() => _OfficePanelState();
}

class _OfficePanelState extends State<OfficePanel> {
  final request = OfficeRead();
  final search = TextEditingController();
  List<Excerpt>? rows;
  final selected = <Excerpt>{};
  String? error, sheet;
  @override
  void initState() {
    super.initState();
    load();
  }

  Future<void> load() async {
    try {
      rows = await (widget.reader?.call() ?? request.read(widget.file));
    } catch (e) {
      error = e is FormatException
          ? e.message
          : 'Не удалось запустить изолированный просмотр документа.';
    }
    if (mounted) setState(() {});
  }

  @override
  void dispose() {
    request.revoke();
    search.dispose();
    super.dispose();
  }

  String draft() =>
      'Фрагменты документа\n${jsonEncode({'file': path.basename(widget.file), 'items': rows!.where(selected.contains).map((e) => e.fields).toList()})}';
  @override
  Widget build(BuildContext context) {
    final q = search.text.trim().toLowerCase();
    final all = rows ?? const <Excerpt>[];
    final sheets = all.map((r) => r.sheet).where((s) => s.isNotEmpty).toSet();
    final visible = all
        .where(
          (r) =>
              (sheet == null || r.sheet == sheet) &&
              (q.isEmpty ||
                  r.label.toLowerCase().contains(q) ||
                  r.text.toLowerCase().contains(q)),
        )
        .toList();
    final hidden = selected.length - visible.where(selected.contains).length;
    final message = selected.isEmpty ? '' : draft();
    final size = utf8.encode(message).length;
    return Dialog(
      child: SizedBox(
        width: 780,
        height: 640,
        child: Padding(
          padding: const EdgeInsets.all(16),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                children: [
                  Expanded(
                    child: Text(
                      path.basename(widget.file),
                      style: Theme.of(context).textTheme.titleLarge,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                  const CloseButton(),
                ],
              ),
              if (error != null)
                Expanded(child: Center(child: Text(error!)))
              else if (rows == null)
                const Expanded(
                  child: Center(child: CircularProgressIndicator()),
                )
              else ...[
                if (sheets.isNotEmpty) ...[
                  const Text(
                    'Значения без форматирования. Формулы не пересчитываются.',
                  ),
                  DropdownButton<String>(
                    isExpanded: true,
                    value: sheet ?? '',
                    items: [
                      const DropdownMenuItem(
                        value: '',
                        child: Text('Все листы'),
                      ),
                      for (final s in sheets)
                        DropdownMenuItem(
                          value: s,
                          child: Text(
                            s,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                          ),
                        ),
                    ],
                    onChanged: (v) =>
                        setState(() => sheet = v == '' ? null : v),
                  ),
                ],
                TextField(
                  controller: search,
                  onChanged: (_) => setState(() {}),
                  decoration: const InputDecoration(
                    prefixIcon: Icon(Icons.search),
                    hintText: 'Поиск по тексту и расположению',
                  ),
                ),
                Expanded(
                  child: visible.isEmpty
                      ? const Center(child: Text('Нет доступных фрагментов'))
                      : ListView.builder(
                          itemCount: visible.length,
                          itemBuilder: (context, i) {
                            final row = visible[i];
                            final checked = selected.contains(row);
                            return ListTile(
                              leading: Checkbox(
                                value: checked,
                                onChanged: !checked && selected.length >= 40
                                    ? null
                                    : (v) => setState(() {
                                        if (v == true) {
                                          selected.add(row);
                                        } else {
                                          selected.remove(row);
                                        }
                                      }),
                              ),
                              title: Text(row.label),
                              subtitle: Text(
                                row.text,
                                maxLines: 2,
                                overflow: TextOverflow.ellipsis,
                              ),
                              onTap: () => showDialog<void>(
                                context: context,
                                builder: (c) => AlertDialog(
                                  title: Text(row.label),
                                  scrollable: true,
                                  content: SelectableText(row.text),
                                  actions: [
                                    TextButton(
                                      onPressed: () => Navigator.pop(c),
                                      child: const Text('Закрыть'),
                                    ),
                                  ],
                                ),
                              ),
                            );
                          },
                        ),
                ),
                Text(
                  'Найдено ${visible.length} · выбрано ${selected.length}/40 · $size/16384 байт${hidden > 0 ? " · скрыто $hidden" : ""}',
                  style: size > 16384
                      ? TextStyle(color: Theme.of(context).colorScheme.error)
                      : null,
                ),
                Wrap(
                  alignment: WrapAlignment.end,
                  spacing: 10,
                  children: [
                    TextButton(
                      onPressed: selected.isEmpty
                          ? null
                          : () => setState(selected.clear),
                      child: const Text('Снять выбор'),
                    ),
                    FilledButton(
                      onPressed: selected.isEmpty || hidden > 0 || size > 16384
                          ? null
                          : () => Navigator.pop(context, message),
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
