import 'dart:async';
import 'dart:typed_data';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/speech.dart';

class FakeSpeech extends SpeechRun {
  final done = Completer<Uint8List>();
  (String, String, int)? request;
  @override
  Future<Uint8List> speak(
    String text,
    String voice,
    int rate, {
    bool pcm = false,
  }) {
    request = (text, voice, rate);
    return done.future;
  }

  @override
  void stop() {
    if (!done.isCompleted) {
      done.complete(Uint8List(0));
    }
  }
}

void main() {
  testWidgets(
    'explicit local playback uses edited preview and stops on dismissal',
    (tester) async {
      final jobs = <FakeSpeech>[];
      await tester.pumpWidget(
        MaterialApp(
          home: Builder(
            builder: (context) => TextButton(
              onPressed: () => showDialog<void>(
                context: context,
                builder: (_) => SpeechPanel(
                  text: 'Ответ',
                  voices: () async => [
                    (name: 'Zira', locale: 'en-US'),
                    (name: 'Irina', locale: 'ru-RU'),
                  ],
                  create: () {
                    final job = FakeSpeech();
                    jobs.add(job);
                    return job;
                  },
                ),
              ),
              child: const Text('Open'),
            ),
          ),
        ),
      );
      await tester.tap(find.text('Open'));
      await tester.pumpAndSettle();
      expect(jobs, isEmpty);
      await tester.enterText(find.byType(TextField), 'Другая фраза');
      await tester.tap(find.text('Озвучить'));
      await tester.pumpAndSettle();
      expect(jobs.single.request, ('Другая фраза', 'Irina', 0));
      await tester.tap(find.text('Остановить'));
      await tester.pumpAndSettle();
      expect(jobs.single.done.isCompleted, isTrue);
      await tester.tap(find.text('Озвучить'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Закрыть'));
      await tester.pumpAndSettle();
      expect(jobs.length, 2);
      expect(jobs.last.done.isCompleted, isTrue);
    },
  );
  testWidgets('no Windows voices offers guidance and disables playback', (
    tester,
  ) async {
    await tester.pumpWidget(
      MaterialApp(
        home: SpeechPanel(text: 'Привет', voices: () async => []),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.textContaining('Установите системный голос'), findsOneWidget);
    expect(
      tester.widget<FilledButton>(find.bySubtype<FilledButton>()).onPressed,
      isNull,
    );
  });
  test('invalid text and speed rejected before process start', () {
    for (final value in ['  ', 'x' * (speechLimit + 1), 'a\x00b']) {
      expect(() => SpeechRun().speak(value, 'voice', 0), throwsFormatException);
    }
    expect(() => SpeechRun().speak('ok', 'voice', 6), throwsFormatException);
  });
}
