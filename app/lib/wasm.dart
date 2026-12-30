import 'dart:async';
import 'dart:convert';

import 'dart:typed_data';

import 'package:crypto/crypto.dart';
import 'package:file_selector/file_selector.dart';
import 'package:flutter/material.dart';

import 'common.dart';
import 'isolated_call.dart';
import 'module_command.dart';
import 'monitor_panel.dart';
import 'module_field.dart';
import 'wasm_form.dart';

const maxText = 32768;
const maxCode = 512 * 1024;

Future<Uint8List> snapshot(XFile file, int limit) async {
  final data = BytesBuilder(copy: false);
  await for (final chunk in file.openRead()) {
    if (data.length + chunk.length > limit) {
      throw const FormatException('Превышен допустимый размер файла');
    }
    data.add(chunk);
  }
  return data.takeBytes();
}

// A revocable, single-use grant owns immutable copies of both sides of the review.
class WasmGrant {
  factory WasmGrant.forModule(
    Uint8List code,
    String text,
    Map<String, String> values,
  ) {
    final fields = wasmFields(code);
    final header = fields == null ? '' : jsonEncode(formValues(fields, values));
    return WasmGrant(code, text, header: header);
  }
  final String header;
  WasmGrant(List<int> code, String text, {this.header = ''})
    : _code = Uint8List.fromList(code),
      _input = utf8.encode(header.isEmpty ? text : '$header\n$text') {
    if (_code.length > maxCode || _input.length > maxText) {
      throw const FormatException('Лимит модуля 512 КиБ, текста 32 КиБ');
    }
  }
  final Uint8List _code, _input;
  String get digest => sha256.convert(_code).toString();
  int get size => _input.length;
  final _call = IsolatedCall();
  void revoke() => _call.revoke();
  Future<String> run({String? executable}) {
    final header = ByteData(4)..setUint32(0, _code.length, Endian.little);
    return _call.run([
      header.buffer.asUint8List(),
      _code,
      _input,
    ], executable: executable);
  }
}

enum AttachmentKind { file, git, monitor }

/// A snapshot can be reviewed repeatedly for this module. Each approval runs
/// only one invocation. Revoking the snapshot also stops an active invocation.
final class WasmAttachment {
  WasmAttachment(Uint8List code, this.kind, this.label, this.text)
    : _digest = sha256.convert(code).toString();
  final AttachmentKind kind;
  final String label, text, _digest;
  WasmGrant? _prepared;
  bool _revoked = false;

  String get review => switch (kind) {
    AttachmentKind.file => 'Передать копию файла «$label»? Путь не передаётся.',
    AttachmentKind.git => 'Передать показанные хеши и заголовки из Git?',
    AttachmentKind.monitor =>
      'Передать только сводку мониторинга и время проверки? Адрес, токен и исходный ответ не передаются.\n\n$text\n',
  };

  WasmGrant prepare(Uint8List code, Map<String, String> values) {
    if (_revoked || sha256.convert(code).toString() != _digest) {
      throw StateError('Attachment revoked or module changed');
    }
    _prepared?.revoke();
    return _prepared = WasmGrant.forModule(code, text, values);
  }

  void revoke() {
    _revoked = true;
    _prepared?.revoke();
    _prepared = null;
  }
}

class WasmPanel extends StatefulWidget {
  const WasmPanel({
    super.key,
    this.executable,
    this.pickText,
    this.pickModule,
    this.pickReport,
    this.projectRoot,
  });
  final Future<XFile?> Function()? pickText, pickModule;
  final Future<String?> Function(BuildContext)? pickReport;
  final String? executable;
  final String? projectRoot;
  @override
  State<WasmPanel> createState() => _WasmPanelState();
}

class _WasmPanelState extends State<WasmPanel> {
  final input = TextEditingController();
  Uint8List? code;
  String? name, error, result;
  WasmGrant? running;
  WasmAttachment? source;
  GitHistoryGrant? history;
  int editorRevision = 0;
  int revision = 0;
  List<Json>? fields;
  final options = <String, String>{};
  static String displayName(String raw) =>
      raw.replaceAll(RegExp(r'[\x00-\x1f\u202a-\u202e\u2066-\u2069]'), '_');
  void detach() {
    // Reset the undo stack as well as the visible buffer across grants.
    editorRevision++;
    source?.revoke();
    source = null;
    input.clear();
    result = null;
    error = null;
  }

  void attach(AttachmentKind kind, String label, String text) {
    detach();
    source = WasmAttachment(code!, kind, label, text);
    input.text = text;
  }

  Future<void> readReport() async {
    final module = code;
    if (module == null || loading || running != null) return;
    setState(() {
      loading = true;
      error = null;
    });
    try {
      final report =
          await (widget.pickReport?.call(context) ??
              showDialog<String>(
                context: context,
                builder: (_) => const MonitorPanel(forWasm: true),
              ));
      if (!mounted || module != code || report == null) return;
      attach(AttachmentKind.monitor, 'Сводка мониторинга', report);
    } finally {
      if (mounted) {
        setState(() => loading = false);
      }
    }
  }

  void install(Uint8List bytes, String label) {
    if (source != null) {
      detach();
    }
    code = null;
    name = null;
    fields = null;
    revision++;
    options.clear();
    fields = wasmFields(bytes);
    code = bytes;
    name = label;
  }

  bool loading = false, cancelled = false;
  @override
  void dispose() {
    source?.revoke();
    history?.revoke();
    running?.revoke();
    input.dispose();
    super.dispose();
  }

  Future<void> select({
    bool example = false,
    bool text = false,
    bool commits = false,
    bool lines = false,
  }) async {
    setState(() {
      loading = true;
      result = null;
      error = null;
    });
    try {
      if (example || commits || lines) {
        final data = await DefaultAssetBundle.of(context).load(
          lines
              ? 'assets/lines.wasm'
              : commits
              ? 'assets/commits.wasm'
              : 'assets/outline.wasm',
        );
        if (!mounted) return;
        install(
          Uint8List.sublistView(data),
          lines
              ? 'Строки журнала'
              : commits
              ? 'Сводка коммитов'
              : 'Заголовки Markdown',
        );
        return;
      }
      final file = text
          ? await (widget.pickText?.call() ?? openFile())
          : await (widget.pickModule?.call() ??
                openFile(
                  acceptedTypeGroups: const [
                    XTypeGroup(label: 'WebAssembly', extensions: ['wasm']),
                  ],
                ));
      if (file == null || !mounted) return;
      final data = await snapshot(file, text ? maxText : maxCode);
      if (!mounted) return;
      if (text) {
        final value = utf8.decode(data);
        attach(AttachmentKind.file, displayName(file.name), value);
      } else {
        install(data, displayName(file.name));
      }
    } catch (_) {
      error = text
          ? 'Нужен текстовый файл UTF-8 до 32 КиБ.'
          : 'Проверьте модуль WASM и описание формы. Максимальный размер модуля 512 КиБ.';
    } finally {
      if (mounted) setState(() => loading = false);
    }
  }

  Future<void> readHistory() async {
    final root = widget.projectRoot;
    if (root == null || loading || running != null || code == null) return;
    final grant = GitHistoryGrant(root);
    setState(() {
      loading = true;
      history = grant;
      error = null;
      result = null;
    });
    try {
      final text = await grant.read(
        (command) => confirm(
          context,
          'Прочитать журнал Git?',
          'Rook получит хеши и заголовки последних 20 коммитов. Передача в «$name» потребует отдельного подтверждения.\n\n$command',
          'Прочитать один раз',
        ),
      );
      if (!mounted || history != grant) return;
      attach(AttachmentKind.git, 'Git · последние коммиты', text);
    } on StateError {
      error = 'Чтение отменено.';
    } on FormatException catch (e) {
      error = e.message;
    } catch (_) {
      error = 'Не удалось получить журнал Git.';
    } finally {
      grant.revoke();
      if (mounted) {
        setState(() {
          history = null;
          loading = false;
        });
      }
    }
  }

  Future<void> run() async {
    if (loading || running != null || code == null) return;
    setState(() {
      error = null;
      result = null;
    });
    try {
      final grant =
          source?.prepare(code!, options) ??
          WasmGrant.forModule(code!, input.text, options);
      final header = grant.header;
      final parameters = header.isEmpty ? '' : '\n\nПараметры модуля\n$header';
      setState(() => loading = true);
      final review = source?.review ?? 'Передать текст из поля ввода?';
      final ok = await confirm(
        context,
        'Однократный запуск WASM',
        '$name\nSHA-256\n${grant.digest}\n\n$review Объём в байтах — ${grant.size}. Модуль видит весь переданный текст. Импорт функций системы запрещён.$parameters',
        'Запустить',
      );
      if (!mounted || !ok) {
        grant.revoke();
        return;
      }
      setState(() {
        running = grant;
        cancelled = false;
      });
      final response = await grant.run(executable: widget.executable);
      if (running == grant) {
        result = response;
      }
    } catch (e) {
      error = cancelled
          ? 'Разрешение отозвано.'
          : e is FormatException
          ? e.message
          : e is TimeoutException
          ? 'Время запуска истекло.'
          : 'Запуск прерван. Проверьте наличие rook-wasm.exe.';
    } finally {
      if (mounted) {
        setState(() {
          loading = false;
          running = null;
          cancelled = false;
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final busy = loading || running != null;
    return Dialog(
      child: SizedBox(
        width: 660,
        height: 580,
        child: Padding(
          padding: const EdgeInsets.all(18),
          child: Column(
            children: [
              Row(
                children: [
                  Expanded(
                    child: Text(
                      'Локальные модули WASM',
                      style: Theme.of(context).textTheme.titleLarge,
                    ),
                  ),
                  const CloseButton(),
                ],
              ),
              Expanded(
                child: ListView(
                  children: [
                    Wrap(
                      spacing: 8,
                      children: [
                        OutlinedButton(
                          onPressed: busy ? null : () => select(example: true),
                          child: const Text('Заголовки Markdown'),
                        ),
                        OutlinedButton(
                          onPressed: busy ? null : () => select(commits: true),
                          child: const Text('Сводка коммитов'),
                        ),
                        OutlinedButton(
                          onPressed: busy ? null : () => select(lines: true),
                          child: const Text('Строки журнала'),
                        ),
                        OutlinedButton(
                          onPressed: busy ? null : () => select(),
                          child: const Text('Открыть .wasm'),
                        ),
                      ],
                    ),
                    if (name != null)
                      Text(name!, maxLines: 2, overflow: TextOverflow.ellipsis),
                    if (fields != null) ...[
                      const Text('Параметры из модуля · не вводите секреты'),
                      for (final f in fields!)
                        ModuleField(
                          f,
                          options[f['name']] ?? '',
                          key: ValueKey((revision, f['name'])),
                          busy: busy,
                          changed: (v) => setState(() {
                            if (v == null) {
                              options.remove(f['name']);
                            } else {
                              options[f['name']] = v;
                            }
                            result = null;
                            error = null;
                          }),
                        ),
                      const SizedBox(height: 12),
                    ],
                    TextField(
                      key: ValueKey(editorRevision),
                      readOnly: source != null,
                      controller: input,
                      enabled: !busy,
                      minLines: 4,
                      maxLines: 7,
                      onChanged: (_) => setState(() {
                        result = null;
                        error = null;
                      }),
                      decoration: const InputDecoration(
                        labelText: 'Входной текст · до 32 КиБ',
                      ),
                    ),
                    Wrap(
                      children: [
                        TextButton(
                          onPressed: busy || code == null
                              ? null
                              : () => select(text: true),
                          child: const Text('Загрузить текст из файла'),
                        ),
                        TextButton(
                          onPressed: busy || code == null ? null : readReport,
                          child: const Text('Получить сводку мониторинга'),
                        ),
                        if (widget.projectRoot != null)
                          TextButton(
                            onPressed: busy || code == null
                                ? null
                                : readHistory,
                            child: const Text('Прочитать журнал Git'),
                          ),
                      ],
                    ),
                    if (source != null)
                      ListTile(
                        title: Text(
                          source!.label,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                        ),
                        subtitle: const Text(
                          'Только чтение · копия для выбранного модуля',
                        ),
                        trailing: IconButton(
                          tooltip: 'Отозвать доступ к копии',
                          icon: const Icon(Icons.link_off),
                          onPressed: busy ? null : () => setState(detach),
                        ),
                      ),
                    if (error != null)
                      Text(
                        error!,
                        style: TextStyle(
                          color: Theme.of(context).colorScheme.error,
                        ),
                      ),
                    if (result != null)
                      SelectableText(
                        result!.isEmpty ? 'Пустой результат' : result!,
                      ),
                  ],
                ),
              ),
              Wrap(
                spacing: 12,
                children: [
                  if (result != null && result!.isNotEmpty)
                    OutlinedButton(
                      onPressed: () => Navigator.pop(
                        context,
                        'Данные WASM\n${jsonEncode({'module': name, 'output': result})}',
                      ),
                      child: const Text('В черновик'),
                    ),
                  if (history != null)
                    FilledButton(
                      onPressed: history!.revoke,
                      child: const Text('Отозвать чтение'),
                    )
                  else if (running != null)
                    FilledButton(
                      onPressed: () {
                        cancelled = true;
                        running?.revoke();
                      },
                      child: const Text('Отозвать и остановить'),
                    )
                  else
                    FilledButton(
                      onPressed: busy || code == null ? null : run,
                      child: const Text('Проверить запуск'),
                    ),
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }
}
