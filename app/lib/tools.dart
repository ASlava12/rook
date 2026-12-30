import 'dart:async';
import 'dart:io';
import 'dart:convert';
import 'dart:typed_data';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart'
    show HardwareKeyboard, KeyDownEvent, LogicalKeyboardKey;
import 'package:path/path.dart' as path;
import 'package:record/record.dart';
import 'package:xterm/xterm.dart';
import 'common.dart';
import 'host.dart';
import 'ssh.dart';

// The PTY control pipe accepts one JSON command per line, up to 512 KiB.
// Limit chunks before JSON escaping and keep UTF-16 surrogate pairs together.
Iterable<String> terminalFrames(String input) sync* {
  for (int start = 0; start < input.length;) {
    var end = (start + 32768).clamp(0, input.length);
    if (end < input.length && (input.codeUnitAt(end - 1) & 0xfc00) == 0xd800) {
      end--;
    }
    yield jsonEncode({'input': input.substring(start, end)});
    start = end;
  }
}

// ConPTY echoes CSI 8 ; rows ; cols t when resized. xterm normally applies
// that sequence and calls onResize, producing a control feedback loop.
// Only layout changes in Flutter should determine the physical viewport.
class RtermTerminal extends Terminal {
  RtermTerminal() : super(maxLines: 10000);
  bool _parsing = false;
  @override
  void write(String data) {
    final previous = _parsing;
    _parsing = true;
    try {
      super.write(data);
    } finally {
      _parsing = previous;
    }
  }

  @override
  void resize(
    int newWidth,
    int newHeight, [
    int? pixelWidth,
    int? pixelHeight,
  ]) {
    if (!_parsing && (viewWidth != newWidth || viewHeight != newHeight)) {
      super.resize(newWidth, newHeight, pixelWidth, pixelHeight);
    }
  }
}

class RtermSession {
  RtermSession(this.folder, {String? executable, this.ssh})
    : executable = executable ?? bin('rook-rterm');
  final String folder, executable;
  final SshTarget? ssh;
  Process? _process;
  bool _closed = false;
  int _width = 100, _height = 24;
  bool get running => _process != null && !_closed;
  void resize(int width, int height) {
    if (width <= 0 || height <= 0) return;
    _width = width.clamp(1, 1000);
    _height = height.clamp(1, 1000);
    if (running) {
      _process!.stdin.writeln(jsonEncode({'cols': _width, 'rows': _height}));
    }
  }

  void input(String value) {
    if (!running) return;
    for (final frame in terminalFrames(value)) {
      _process!.stdin.writeln(frame);
    }
  }

  Future<int> run(void Function(String) write, {void Function()? ready}) async {
    final powershell = path.join(
      Platform.environment['SystemRoot']!,
      'System32',
      'WindowsPowerShell',
      'v1.0',
      'powershell.exe',
    );
    final remote = ssh;
    final client = path.join(
      Platform.environment['SystemRoot']!,
      'System32',
      'OpenSSH',
      'ssh.exe',
    );
    if (remote != null && !File(client).existsSync()) {
      throw const FormatException('Установите клиент OpenSSH в Windows.');
    }
    final p = await Process.start(
      executable,
      remote == null
          ? [powershell, '-NoLogo', '-NoProfile']
          : [client, ...remote.arguments()],
      workingDirectory: remote == null ? folder : path.dirname(client),
      includeParentEnvironment: remote == null,
      environment: remote == null
          ? null
          : {
              for (final name in [
                'SystemRoot',
                'WINDIR',
                'TEMP',
                'TMP',
                'USERPROFILE',
                'LOCALAPPDATA',
                'APPDATA',
                'ProgramFiles',
                'ProgramData',
              ])
                if (Platform.environment[name] != null)
                  name: Platform.environment[name]!,
            },
    );
    _process = p;
    p.stdin.encoding = utf8;
    unawaited(p.stdin.done.catchError((Object _) {}));
    final output = p.stdout
        .transform(const Utf8Decoder(allowMalformed: true))
        .forEach(write);
    final errors = lines(p.stderr).forEach((line) => write('$line\r\n'));
    try {
      if (_closed) {
        await _end(p);
      } else {
        resize(_width, _height);
        ready?.call();
      }
      final code = await p.exitCode;
      _closed = true;
      await Future.wait([output, errors]);
      return code;
    } finally {
      _process = null;
      if (!_closed) await _end(p);
      _closed = true;
    }
  }

  Future<void> _end(Process p) async {
    // EOF gives Rterm a chance to clean up its child before the fallback kill.
    unawaited(p.stdin.close().catchError((Object _) {}));
    await p.exitCode.timeout(
      const Duration(seconds: 3),
      onTimeout: () {
        p.kill();
        return -1;
      },
    );
  }

  void close() {
    if (_closed) return;
    _closed = true;
    if (_process != null) unawaited(_end(_process!));
  }
}

void appendDraft(TextEditingController draft, String text) {
  final before = draft.text;
  final value = before.isEmpty ? text : '$before\n$text';
  draft.value = TextEditingValue(
    text: value,
    selection: TextSelection.collapsed(offset: value.length),
  );
}

Future<bool> shareSelection(
  BuildContext context,
  TextEditingController draft,
  String text,
) async {
  if (text.trim().isEmpty) {
    notice(context, 'Выделите фрагмент терминала');
    return false;
  }
  if (text.length > 12000) {
    notice(context, 'Выделите до 12 000 символов');
    return false;
  }
  if (!await confirm(
        context,
        'Добавить вывод в черновик?',
        'Проверьте фрагмент на наличие секретов. После отправки его получит провайдер модели.\n\n$text',
        'Добавить',
      ) ||
      !context.mounted) {
    return false;
  }
  appendDraft(
    draft,
    'Вывод терминала (данные для анализа)\n${jsonEncode(text)}',
  );
  return true;
}

class Console extends StatefulWidget {
  const Console(
    this.dir,
    this.draft, {
    super.key,
    required this.focus,
    required this.onEnd,
    required this.onShare,
    required this.onHide,
    this.createSession,
    this.ssh,
  });
  final String dir;
  final SshTarget? ssh;
  final TextEditingController draft;
  final FocusNode focus;
  final VoidCallback onEnd, onShare, onHide;
  final RtermSession Function(String, SshTarget?)? createSession;
  @override
  State<Console> createState() => _ConsoleState();
}

class _ConsoleState extends State<Console> {
  final control = TerminalController();
  late Terminal term;
  late RtermSession session;
  bool exited = false;
  SshTarget? remote;
  @override
  void initState() {
    super.initState();
    launch();
  }

  Future<void> launch() async {
    final current =
        widget.createSession?.call(widget.dir, widget.ssh) ??
        RtermSession(widget.dir, ssh: widget.ssh);
    final terminal = RtermTerminal();
    term = terminal;
    session = current;
    current.resize(terminal.viewWidth, terminal.viewHeight);
    terminal.onOutput = current.input;
    terminal.onResize = (w, h, _, _) => current.resize(w, h);
    void write(String value) {
      if (mounted && session == current) terminal.write(value);
    }

    try {
      final code = await current.run(write);
      write('\r\n[Сеанс завершён · код $code]\r\n');
      if (widget.ssh != null && code == 255) {
        write(
          '[Проверьте доступность сервера, запись known_hosts и ключ пользователя. Для возврата нажмите ×.]\r\n',
        );
      }
    } catch (e) {
      write('\r\n${issue(e)}\r\n');
    } finally {
      if (mounted && session == current) setState(() => exited = true);
    }
  }

  void restart() {
    control.clearSelection();
    setState(() {
      exited = false;
    });
    launch();
    widget.focus.requestFocus();
  }

  Future<void> connect() async {
    final target = await showDialog<SshTarget>(
      context: context,
      builder: (_) => const SshDialog(),
    );
    if (!mounted || target == null) return;
    control.clearSelection();
    setState(() => remote = target);
    widget.focus.requestFocus();
  }

  Future<void> share() async {
    final selection = control.selection;
    final value = selection == null ? '' : term.buffer.getText(selection);
    if (await shareSelection(context, widget.draft, value) && mounted) {
      widget.onShare();
    }
  }

  Future<void> end() async {
    if (!exited &&
        !await confirm(
          context,
          'Закрыть терминал?',
          widget.ssh == null
              ? 'PowerShell и запущенные в нём команды будут остановлены.'
              : 'Соединение с ${widget.ssh!.label} закроется. На сервере могут остаться работающие процессы.',
          'Закрыть терминал',
        )) {
      return;
    }
    if (mounted) widget.onEnd();
  }

  @override
  void dispose() {
    session.close();
    control.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => remote != null
      ? Console(
          widget.dir,
          widget.draft,
          ssh: remote,
          createSession: widget.createSession,
          focus: widget.focus,
          onEnd: () {
            setState(() => remote = null);
            widget.focus.requestFocus();
          },
          onHide: widget.onHide,
          onShare: widget.onShare,
        )
      : ColoredBox(
          color: Colors.black,
          child: Column(
            children: [
              Row(
                children: [
                  const SizedBox(width: 10),
                  Expanded(
                    child: Tooltip(
                      message: widget.ssh?.label ?? 'PowerShell · Rterm',
                      child: Text(
                        widget.ssh == null
                            ? 'PowerShell · Rterm'
                            : 'SSH · ${widget.ssh!.label}',
                        style: widget.ssh == null
                            ? null
                            : const TextStyle(color: Colors.amber),
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                  ),
                  if (widget.ssh == null)
                    IconButton(
                      tooltip: 'Подключиться по SSH',
                      onPressed: connect,
                      icon: const Icon(Icons.lan_outlined),
                    ),
                  if (exited && widget.ssh == null)
                    IconButton(
                      tooltip: 'Перезапустить PowerShell',
                      onPressed: restart,
                      icon: const Icon(Icons.restart_alt),
                    ),
                  IconButton(
                    tooltip: 'Выделение в чат',
                    onPressed: share,
                    icon: const Icon(Icons.chat_outlined),
                  ),
                  IconButton(
                    tooltip: widget.ssh == null
                        ? 'Закрыть терминал'
                        : 'Вернуться в PowerShell',
                    onPressed: end,
                    icon: const Icon(Icons.close),
                  ),
                ],
              ),
              Expanded(
                child: TerminalView(
                  term,
                  key: ObjectKey(term),
                  controller: control,
                  focusNode: widget.focus,
                  readOnly: exited,
                  onKeyEvent: (_, event) {
                    if (event.logicalKey == LogicalKeyboardKey.backquote &&
                        HardwareKeyboard.instance.isControlPressed) {
                      if (event is KeyDownEvent) widget.onHide();
                      return KeyEventResult.handled;
                    }
                    return KeyEventResult.ignored;
                  },
                ),
              ),
            ],
          ),
        );
}

Uint8List wav(Uint8List pcm) {
  final b = ByteData(44);
  void str(int at, String s) =>
      b.buffer.asUint8List().setAll(at, ascii.encode(s));
  void n(int i, int v) => b.setUint32(i, v, Endian.little);
  str(0, 'RIFF');
  n(4, 36 + pcm.length);
  str(8, 'WAVEfmt ');
  n(16, 16);
  b.setUint16(20, 1, Endian.little); // Linear PCM
  b.setUint16(22, 1, Endian.little); // Mono
  n(24, 16000);
  n(28, 32000);
  b.setUint16(32, 2, Endian.little); // Bytes per frame
  b.setUint16(34, 16, Endian.little);
  str(36, 'data');
  n(40, pcm.length);
  return (BytesBuilder()
        ..add(b.buffer.asUint8List())
        ..add(pcm))
      .takeBytes();
}

const maxVoiceBytes = 32000 * 120;

class VoiceBuffer {
  final _data = BytesBuilder();
  void add(Uint8List bytes) {
    final remaining = maxVoiceBytes - _data.length;
    if (remaining > 0) {
      _data.add(
        bytes.length <= remaining
            ? bytes
            : Uint8List.sublistView(bytes, 0, remaining),
      );
    }
  }

  Uint8List take() => _data.takeBytes();
}

class WhisperJob {
  WhisperJob({String? directory})
    : directory = directory ?? path.join(runtime, 'whisper');
  final String directory;
  Process? _process;
  bool _cancelled = false;
  String get executable => path.join(directory, 'whisper-cli.exe');
  void check() {
    if (!File(executable).existsSync() ||
        !File(path.join(directory, 'ggml-base.bin')).existsSync()) {
      throw Exception('Установите Whisper Base и whisper-cli.exe в $directory');
    }
  }

  void cancel() {
    _cancelled = true;
    _process?.kill();
  }

  Future<String> recognize(Uint8List pcm) async {
    if (pcm.isEmpty || pcm.length.isOdd || pcm.length > maxVoiceBytes) {
      throw const FormatException('Запись пуста или повреждена.');
    }
    check();
    if (_cancelled) throw const FormatException('Диктовка отменена.');
    final proc = await Process.start(executable, [
      '-m',
      'ggml-base.bin',
      '-l',
      'ru',
      '-nt',
      '-np',
      '-otxt',
      '-of',
      '-',
      '-f',
      '-',
    ], workingDirectory: directory);
    _process = proc;
    if (_cancelled) proc.kill();
    final timer = Timer(const Duration(minutes: 3), () => proc.kill());
    try {
      final result = lines(proc.stdout).join(' ');
      final errors = proc.stderr.drain<void>();
      proc.stdin.add(wav(pcm));
      final responses = await Future.wait<dynamic>([
        result,
        errors,
        proc.stdin.close(),
        proc.exitCode,
      ]);
      final text = (responses.first as String).trim();
      if (_cancelled || responses.last != 0 || text.isEmpty) {
        throw const FormatException('Не удалось распознать речь.');
      }
      return text;
    } finally {
      timer.cancel();
      _process = null;
    }
  }
}

Future<void> dictate(BuildContext context, TextEditingController draft) async {
  final job = WhisperJob();
  AudioRecorder? mic;
  Timer? timer;
  StreamSubscription<Uint8List>? sub;
  try {
    job.check();
    mic = AudioRecorder();
    if (!await mic.hasPermission()) throw Exception('Нет доступа к микрофону');
    if (!context.mounted) return;
    final stream = await mic.startStream(
      const RecordConfig(
        encoder: AudioEncoder.pcm16bits,
        sampleRate: 16000,
        numChannels: 1,
      ),
    );
    final audio = VoiceBuffer();
    final done = Completer<void>();
    Object? failure;
    sub = stream.listen(
      audio.add,
      onDone: done.complete,
      onError: (Object error) {
        failure = error;
      },
    );
    if (!context.mounted) return;
    final ok = await showDialog<bool>(
      context: context,
      builder: (c) {
        timer ??= Timer(const Duration(minutes: 2), () {
          if (c.mounted && ModalRoute.of(c)?.isCurrent == true) {
            Navigator.pop(c, true);
          }
        });
        return AlertDialog(
          title: const Text('Идёт запись…'),
          content: const Text(
            'До 2 минут. Whisper Base обработает запись на компьютере.',
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(c),
              child: const Text('Отмена'),
            ),
            FilledButton(
              onPressed: () => Navigator.pop(c, true),
              child: const Text('Распознать'),
            ),
          ],
        );
      },
    );
    timer?.cancel();
    await mic.stop();
    if (ok != true || !context.mounted) return;
    await done.future.timeout(const Duration(seconds: 5));
    if (failure != null) throw Exception('Не удалось записать звук.');
    if (!context.mounted) return;
    final data = audio.take();
    final text = await showDialog<String>(
      context: context,
      barrierDismissible: false,
      builder: (_) => _Transcribing(job, data),
    );
    if (context.mounted && text != null) appendDraft(draft, text);
  } catch (e) {
    if (context.mounted) notice(context, issue(e));
  } finally {
    timer?.cancel();
    job.cancel();
    await sub?.cancel();
    await mic?.dispose();
  }
}

class _Transcribing extends StatefulWidget {
  const _Transcribing(this.job, this.data);
  final WhisperJob job;
  final Uint8List data;
  @override
  State<_Transcribing> createState() => _TranscribingState();
}

class _TranscribingState extends State<_Transcribing> {
  String? error;
  @override
  void initState() {
    super.initState();
    run();
  }

  Future<void> run() async {
    try {
      final text = await widget.job.recognize(widget.data);
      if (mounted && ModalRoute.of(context)?.isCurrent == true) {
        Navigator.pop(context, text);
      }
    } catch (e) {
      if (mounted) setState(() => error = issue(e));
    }
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: Text(error ?? 'Распознаю речь на компьютере…'),
    content: error == null ? const LinearProgressIndicator() : null,
    actions: [
      TextButton(
        onPressed: () => Navigator.pop(context),
        child: Text(error == null ? 'Отмена' : 'Закрыть'),
      ),
    ],
  );
}
