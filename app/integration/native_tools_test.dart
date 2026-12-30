import 'dart:async';
import 'package:rook_app/speech.dart';
import 'dart:io';
import 'dart:typed_data';
import 'package:flutter_test/flutter_test.dart';
import 'package:path/path.dart' as p;
import 'package:rook_app/tools.dart';

Future<Uint8List> fixture() async {
  final voices = await installedVoices();
  final voice = voices.singleWhere((v) => v.name == 'Microsoft Irina Desktop');
  expect(voice.locale, 'ru-RU');
  final job = SpeechRun();
  addTearDown(job.stop);
  return job.speak(
    'Проверь файлы проекта и запусти тесты.',
    voice.name,
    0,
    pcm: true,
  );
}

void main() {
  test(
    'speech cancellation during startup never plays the request',
    () async {
      final job = SpeechRun();
      final pending = job.speak(
        'Тест',
        'Microsoft Irina Desktop',
        0,
        pcm: true,
      );
      job.stop();
      expect(await pending.timeout(const Duration(seconds: 5)), isEmpty);
    },
    skip: !Platform.isWindows,
  );
  test(
    'speech handles quoted multiline input as plain text',
    () async {
      final job = SpeechRun();
      addTearDown(job.stop);
      final pcm = await job.speak(
        r'$(throw "stop")'
            '\nПроверка',
        'Microsoft Irina Desktop',
        1,
        pcm: true,
      );
      expect(pcm.length, greaterThan(1000));
    },
    skip: !Platform.isWindows,
  );
  final runtime = Platform.environment['ROOK_TEST_RUNTIME'];
  final exe = runtime == null
      ? File('../desktop/rterm/target/release/rook-rterm.exe').absolute.path
      : p.join(runtime, 'bin', 'rook-rterm.exe');
  final dir = runtime == null
      ? Directory('../desktop/whisper').absolute.path
      : p.join(runtime, 'whisper');
  test(
    'Rterm changes size, runs PowerShell in a Unicode workspace and preserves exit status',
    () async {
      final folder = await Directory.systemTemp.createTemp('rook-тест-');
      addTearDown(() async {
        // Console teardown can briefly hold the shell's working directory.
        for (var i = 0; ; i++) {
          try {
            await folder.delete();
            return;
          } on FileSystemException catch (e) {
            if (e.osError?.errorCode != 32 || i >= 20) rethrow;
            await Future<void>.delayed(const Duration(milliseconds: 100));
          }
        }
      });
      final shell = RtermSession(folder.absolute.path, executable: exe);
      addTearDown(shell.close);
      final term = RtermTerminal();
      term.onOutput = shell.input;
      term.onResize = (w, h, _, _) => shell.resize(w, h);
      term.resize(96, 24);
      final prompt = Completer<void>();
      final result = shell.run((data) {
        term.write(data);
        if (!prompt.isCompleted && term.buffer.getText().contains('>')) {
          prompt.complete();
        }
      });
      await prompt.future.timeout(const Duration(seconds: 10));
      term.resize(115, 30);
      shell.input(
        "Write-Output ('Пров' + 'ерка-' + (Split-Path -Leaf (Get-Location)) + '-' + [Console]::WindowWidth);exit 7\r",
      );
      expect(await result.timeout(const Duration(seconds: 12)), 7);
      expect(
        term.buffer.getText(),
        contains('Проверка-${p.basename(folder.path)}-115'),
      );
      expect(shell.running, isFalse);
    },
    skip: !Platform.isWindows,
  );
  test('closing the local Rterm pipe stops a live shell', () async {
    final shell = RtermSession(Directory.current.path, executable: exe);
    addTearDown(shell.close);
    final ready = Completer<void>();
    final done = shell.run((s) {
      if (!ready.isCompleted) ready.complete();
    });
    await ready.future.timeout(const Duration(seconds: 10));
    shell.close();
    await done.timeout(const Duration(seconds: 5));
    expect(shell.running, isFalse);
  }, skip: !Platform.isWindows);
  test(
    'local Whisper Base decodes Russian PCM without writing a transcript',
    () async {
      final before = await Directory(dir).list().map((e) => e.path).toSet();
      final audio = await fixture();
      expect(audio.length, greaterThan(32000));
      final job = WhisperJob(directory: dir);
      final result = await job.recognize(audio);
      expect(result.toLowerCase(), contains('файлы проекта'));
      expect(result.toLowerCase(), contains('тесты'));
      expect(await Directory(dir).list().map((e) => e.path).toSet(), before);
    },
    skip: !Platform.isWindows,
    timeout: const Timeout(Duration(minutes: 4)),
  );
}
