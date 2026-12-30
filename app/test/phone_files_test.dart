import 'dart:convert';
import 'dart:typed_data';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart' show MethodChannel, PlatformException;
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/phone_files.dart';

void main() {
  testWidgets('Backgrounding during retry cancels even after unlock', (
    tester,
  ) async {
    const bridge = MethodChannel('rook/controller');
    final messenger = tester.binding.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(
      bridge,
      (_) async => {'name': 'demo.txt', 'bytes': Uint8List(123)},
    );
    addTearDown(() => messenger.setMockMethodCallHandler(bridge, null));
    var requests = 0;
    await tester.pumpWidget(
      MaterialApp(
        home: PhoneFiles('Test', 'id', (body) async {
          if (body['op'] == 'info') return {'files': true};
          requests++;
          if (body['data'] == '') return {'offset': 0, 'complete': false};
          throw PlatformException(code: 'file_interrupted');
        }),
      ),
    );
    await tester.tap(find.text('Выбрать файл'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Отправить на ПК'));
    await tester.pump();
    expect(requests, 2);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pump(const Duration(seconds: 2));
    expect(requests, 2);
    expect(find.text('Отправить на ПК'), findsOneWidget);
  });

  test(
    'Lost first and final ACK trigger status reads, never blind replay',
    () async {
      final file = PhoneFile('doc', Uint8List(5000));
      final resumed = <int>[];
      var stored = 0;
      final writes = <int>[];
      final result = await file.send(
        'id',
        (body) async {
          if (body['data'] != '') {
            writes.add(body['offset']);
            expect(body['offset'], stored);
            expect(base64Decode(body['data']).length, 5000 - stored);
            stored = stored == 0 ? 4608 : 5000;
            throw PlatformException(code: 'file_interrupted');
          }
          return {
            'offset': stored,
            'complete': stored == 5000,
            if (stored == 5000) ...{
              'sha256': file.hash,
              'folder': 'id-${file.hash}-5000',
            },
          };
        },
        active: () => true,
        progress: (_) {},
        resumed: resumed.add,
      );
      expect(result, endsWith('/received.bin'));
      expect(writes, [0, 4608]);
      expect(resumed, [4608, 5000]);
    },
  );

  for (final scenario in [
    'locked',
    'connection',
    'pause',
    'regress',
    'jump',
    'limit',
    'denied',
  ]) {
    test('Recovery stops on $scenario', () async {
      final file = PhoneFile('doc', Uint8List(120000));
      var active = true;
      int checks = 0, writes = 0;
      final send = file.send(
        'id',
        (body) async {
          if (body['data'] == '') {
            checks++;
            if (checks > 1 && scenario == 'denied') return {'error': 'denied'};
            return {
              'offset': checks == 1
                  ? 4608
                  : switch (scenario) {
                      'regress' => 0,
                      'jump' => 115200,
                      _ => 4608,
                    },
              'complete': false,
            };
          }
          writes++;
          if (scenario == 'pause') Future.microtask(() => active = false);
          throw PlatformException(
            code: ['locked', 'connection'].contains(scenario)
                ? scenario
                : 'file_interrupted',
          );
        },
        active: () => active,
        progress: (_) {},
      );
      await expectLater(
        send,
        ['locked', 'connection', 'limit'].contains(scenario)
            ? throwsA(isA<PlatformException>())
            : throwsFormatException,
      );
      expect(writes, scenario == 'limit' ? 3 : 1);
      expect(checks, switch (scenario) {
        'regress' || 'jump' || 'denied' => 2,
        'limit' => 3,
        _ => 1,
      });
    });
  }

  testWidgets(
    'Cancel and oversize discard any previous document without sending',
    (tester) async {
      const bridge = MethodChannel('rook/controller');
      final messenger = tester.binding.defaultBinaryMessenger;
      var picks = 0;
      messenger.setMockMethodCallHandler(bridge, (request) async {
        expect(request.method, 'pickInboxFile');
        picks++;
        if (picks == 2) return null;
        if (picks == 4) {
          throw PlatformException(
            code: 'size',
            message: 'Максимальный размер — 8 МиБ.',
          );
        }
        return {'name': 'old.txt', 'bytes': Uint8List(123)};
      });
      addTearDown(() => messenger.setMockMethodCallHandler(bridge, null));
      await tester.pumpWidget(
        MaterialApp(
          home: PhoneFiles('Test', 'a' * 32, (body) async {
            expect(body, {'op': 'info'});
            return {'files': true};
          }),
        ),
      );
      for (var i = 1; i <= 4; i++) {
        await tester.tap(find.text('Выбрать файл'));
        await tester.pumpAndSettle();
        expect(picks, i);
        expect(find.text('old.txt'), i.isOdd ? findsOneWidget : findsNothing);
        expect(
          find.text('Отправить на ПК'),
          i.isOdd ? findsOneWidget : findsNothing,
        );
      }
      expect(find.text('Максимальный размер — 8 МиБ.'), findsOneWidget);
    },
  );

  test(
    'Resume midway through a page, including a partial final page',
    () async {
      const page = 24 * 4608;
      final bytes = Uint8List(page * 2 + 37)..fillRange(0, page * 2 + 37, 255);
      final file = PhoneFile('image.jpg', bytes);
      final id = 'c' * 32;
      var stored = page + 4608;
      final calls = <int>[];
      final result = await file.send(
        id,
        (body) async {
          final part = base64Decode(body['data']);
          if (part.isNotEmpty) {
            expect(body['offset'], stored);
            expect(part.length, lessThanOrEqualTo(page - stored % page));
            calls.add(part.length);
            stored += part.length;
          }
          return {
            'offset': stored,
            'complete': stored == bytes.length,
            if (stored == bytes.length) ...{
              'sha256': file.hash,
              'folder': '$id-${file.hash}-$stored',
            },
          };
        },
        active: () => true,
        progress: (_) {},
      );
      expect(calls, [page - 4608, 37]);
      expect(result, endsWith('/received.bin'));
    },
  );

  test(
    'Resume after a lost chunk ACK and verify completed receipt without replay',
    () async {
      final bytes = Uint8List.fromList(List.generate(120321, (i) => i % 251));
      final file = PhoneFile('private-name.pdf', bytes);
      final id = 'a' * 32;
      final received = <int>[];
      var failed = false, writes = 0;
      final offsets = <int>[];
      Future<Json> call(Json body) async {
        final wire = jsonEncode(body);
        expect(wire.length, lessThan(150000));
        expect(wire, isNot(contains('private-name')));
        final block = base64Decode(body['data']);
        if (block.isNotEmpty) {
          expect(body['offset'], received.length);
          received.addAll(block);
          writes++;
          if (!failed) {
            failed = true;
            throw Exception('lost ACK');
          }
        }
        final done = received.length == bytes.length;
        return {
          'complete': done,
          'offset': received.length,
          if (done) ...{
            'sha256': file.hash,
            'folder': '$id-${file.hash}-${bytes.length}',
          },
        };
      }

      Future<String> run() =>
          file.send(id, call, active: () => true, progress: offsets.add);
      await expectLater(run(), throwsException);
      offsets.clear();
      expect(await run(), endsWith('/received.bin'));
      expect(offsets.first, 4608 * 24);
      expect(received, bytes);
      final count = writes;
      await run();
      expect(writes, count);
    },
  );
  test(
    'Pause and refuse a wrong hash, offset, registration or disabled host',
    () async {
      final f = PhoneFile('photo.png', Uint8List(5000));
      final id = 'b' * 32;
      for (final reply in <Json>[
        {'offset': 5001, 'complete': false},
        {
          'complete': true,
          'offset': 5000,
          'sha256': 'bad',
          'folder': '$id-${f.hash}-5000',
        },
        {'complete': true, 'offset': 5000, 'sha256': f.hash, 'folder': 'wrong'},
        {'error': 'denied'},
        {'error': 'inbox_full'},
        {'error': 'checksum'},
      ]) {
        await expectLater(
          f.send(id, (_) async => reply, active: () => true, progress: (_) {}),
          throwsFormatException,
        );
      }
      var running = true;
      await expectLater(
        f.send(
          id,
          (body) async {
            expect(body['data'], '');
            running = false;
            return {'offset': 0, 'complete': false};
          },
          active: () => running,
          progress: (_) => fail('paused'),
        ),
        throwsFormatException,
      );
      expect(() => PhoneFile('empty', Uint8List(0)), throwsFormatException);
      expect(
        () => PhoneFile('large', Uint8List(phoneFileMax + 1)),
        throwsFormatException,
      );
    },
  );
}
