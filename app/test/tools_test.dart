import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/tools.dart';
import 'package:rook_app/ssh.dart';

class FakeShell extends RtermSession {
  FakeShell(super.folder);
  final exit = Completer<int>();
  bool closed = false;
  @override
  Future<int> run(void Function(String) write, {void Function()? ready}) {
    write('PowerShell test');
    ready?.call();
    return exit.future;
  }

  @override
  void close() {
    closed = true;
    if (!exit.isCompleted) exit.complete(0);
  }
}

void main() {
  test(
    'ConPTY resize echoes do not feed back or undo a newer Flutter viewport',
    () {
      final term = RtermTerminal();
      final sent = <(int, int)>[];
      term.onResize = (w, h, _, _) => sent.add((w, h));
      term.resize(96, 24);
      term.resize(115, 30);
      for (var i = 0; i < 100; i++) {
        term.write('\x1b[8;24;');
        term.write('96t\x1b[8;30;115t');
      }
      term.write('готово');
      expect(term.viewWidth, 115);
      expect(term.viewHeight, 30);
      expect(term.buffer.getText(), contains('готово'));
      expect(sent, [(96, 24), (115, 30)]);
    },
  );
  test(
    'large pastes stay inside Rterm frame limits and preserve surrogate pairs',
    () {
      final data = '${'a' * 32767}🚀\r\n${'\x00' * 120000}тест';
      final frames = terminalFrames(data).toList();
      expect(frames.length, greaterThan(1));
      expect(frames.every((f) => utf8.encode(f).length + 1 <= 524288), isTrue);
      expect(
        frames
            .map((s) => jsonDecode(utf8.decode(utf8.encode(s)))['input'])
            .join(),
        data,
      );
    },
  );
  test('voice capture has a strict PCM budget and valid WAV fields', () async {
    final audio = VoiceBuffer();
    audio.add(Uint8List(maxVoiceBytes - 1));
    audio.add(Uint8List.fromList([17, 42, 99]));
    final bytes = wav(audio.take());
    expect(bytes.length, maxVoiceBytes + 44);
    expect(bytes.last, 17);
    final header = ByteData.sublistView(bytes);
    expect(ascii.decode(bytes.sublist(0, 4)), 'RIFF');
    expect(header.getUint32(4, Endian.little), bytes.length - 8);
    expect(header.getUint16(20, Endian.little), 1);
    expect(header.getUint16(22, Endian.little), 1);
    expect(header.getUint32(24, Endian.little), 16000);
    expect(header.getUint16(34, Endian.little), 16);
    expect(header.getUint32(40, Endian.little), maxVoiceBytes);
    for (final length in [0, 1, maxVoiceBytes + 2]) {
      await expectLater(
        WhisperJob().recognize(Uint8List(length)),
        throwsFormatException,
      );
    }
  });
  testWidgets(
    'terminal output requires confirmation and only changes its own draft',
    (t) async {
      final draft = TextEditingController(text: 'Проверь');
      addTearDown(draft.dispose);
      await t.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: Builder(
              builder: (c) => TextButton(
                onPressed: () => shareSelection(c, draft, 'result\nline 2'),
                child: const Text('share'),
              ),
            ),
          ),
        ),
      );
      for (final action in ['Отмена', 'Добавить']) {
        await t.tap(find.text('share'));
        await t.pumpAndSettle();
        expect(draft.text, 'Проверь');
        await t.tap(find.text(action));
        await t.pumpAndSettle();
      }
      expect(draft.text, startsWith('Проверь\nВывод терминала'));
      expect(jsonDecode(draft.text.split('\n').last), 'result\nline 2');
      expect(draft.selection.baseOffset, draft.text.length);
    },
  );
  testWidgets(
    'narrow console releases focus, closes with confirmation and restarts',
    (t) async {
      final draft = TextEditingController(), focus = FocusNode();
      addTearDown(draft.dispose);
      addTearDown(focus.dispose);
      final shells = <FakeShell>[];
      bool hidden = false, ended = false;
      await t.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: SizedBox(
              width: 280,
              height: 200,
              child: Console(
                '.',
                draft,
                focus: focus,
                createSession: (dir, _) {
                  final shell = FakeShell(dir);
                  shells.add(shell);
                  return shell;
                },
                onEnd: () => ended = true,
                onHide: () {
                  hidden = true;
                  focus.unfocus();
                },
                onShare: () {},
              ),
            ),
          ),
        ),
      );
      focus.requestFocus();
      await t.pump();
      await t.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await t.sendKeyEvent(LogicalKeyboardKey.backquote);
      await t.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      await t.pump();
      expect(hidden, isTrue);
      expect(focus.hasFocus, isFalse);
      await t.tap(find.byTooltip('Закрыть терминал'));
      await t.pumpAndSettle();
      await t.tap(find.text('Отмена'));
      await t.pumpAndSettle();
      expect(ended, isFalse);
      shells.first.exit.complete(7);
      await t.pumpAndSettle();
      await t.tap(find.byTooltip('Перезапустить PowerShell'));
      await t.pumpAndSettle();
      expect(shells, hasLength(2));
      await t.tap(find.byTooltip('Закрыть терминал'));
      await t.pumpAndSettle();
      await t.tap(find.text('Закрыть терминал'));
      await t.pumpAndSettle();
      expect(ended, isTrue);
      await t.pumpWidget(const SizedBox());
      expect(shells.last.closed, isTrue);
    },
  );

  test(
    'SSH parameters cannot supply commands or override strict host checks',
    () {
      for (final value in [
        '-oProxyCommand=x',
        '-V',
        'a;b',
        'user@host',
        'bad\nname',
        'a%20',
        'a host',
        'a/b',
        '',
      ]) {
        expect(() => SshTarget(value, 'user', 22), throwsFormatException);
        expect(() => SshTarget('server', value, 22), throwsFormatException);
      }
      for (final port in [0, -1, 65536]) {
        expect(() => SshTarget('server', 'user', port), throwsFormatException);
      }
      for (final file in [r'\\share\key', 'relative', r'C:\a"%h', r'C:\%h']) {
        expect(
          () => SshTarget('host', 'user', 22, identity: file),
          throwsFormatException,
        );
      }
      final target = SshTarget('::1', 'dev', 2222);
      expect(target.label, 'dev@[::1]:2222');
      final args = target.arguments();
      expect(args.take(2), ['-F', 'none']);
      expect(
        args,
        containsAll([
          'StrictHostKeyChecking=yes',
          'ForwardAgent=no',
          'ClearAllForwardings=yes',
          'BatchMode=yes',
          'EscapeChar=none',
        ]),
      );
      expect(args.last, '::1');
    },
  );
  testWidgets(
    'SSH confirmation, remote disconnect and local session preservation',
    (t) async {
      final focus = FocusNode(), draft = TextEditingController();
      addTearDown(focus.dispose);
      addTearDown(draft.dispose);
      final shells = <FakeShell>[];
      await t.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: Console(
              '.',
              draft,
              focus: focus,
              onEnd: () => fail('local closed'),
              onHide: () {},
              onShare: () {},
              createSession: (dir, target) {
                if (shells.isNotEmpty) {
                  expect(target!.label, 'dev@example.org:22');
                }
                final shell = FakeShell(dir);
                shells.add(shell);
                return shell;
              },
            ),
          ),
        ),
      );
      Future<void> tap(Finder f) async {
        await t.tap(f);
        await t.pumpAndSettle();
      }

      await tap(find.byTooltip('Подключиться по SSH'));
      await t.enterText(
        find.widgetWithText(TextField, 'Сервер'),
        'example.org',
      );
      await t.enterText(find.widgetWithText(TextField, 'Пользователь'), 'dev');
      await tap(find.text('Проверить параметры'));
      expect(find.textContaining('dev@example.org:22'), findsOneWidget);
      expect(shells, hasLength(1));
      await tap(find.text('Подключиться'));
      expect(shells, hasLength(2));
      expect(find.text('SSH · dev@example.org:22'), findsOneWidget);
      await tap(find.byTooltip('Вернуться в PowerShell'));
      await tap(find.text('Отмена'));
      expect(shells.last.closed, isFalse);
      await tap(find.byTooltip('Вернуться в PowerShell'));
      await tap(find.text('Закрыть терминал'));
      expect(shells.last.closed, isTrue);
      expect(shells.first.closed, isFalse);
      expect(shells, hasLength(2));
      expect(find.text('PowerShell · Rterm'), findsOneWidget);
      await t.pumpWidget(const SizedBox());
      expect(shells.first.closed, isTrue);
    },
  );
}
