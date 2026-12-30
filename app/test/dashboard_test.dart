import 'dart:async';
import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/chats.dart';
import 'package:rook_app/mobile.dart';

void main() {
  testWidgets(
    'A pending PC does not hide live agents on a different PC, revocation clears them',
    (tester) async {
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      final slow = Completer<String>();
      var granted = true;
      var slowCalls = 0;
      messenger.setMockMethodCallHandler(wire, (call) async {
        if (call.method == 'historyRead') {
          return jsonEncode([
            for (final name in ['slow', 'fast'])
              {'id': 'shared-id', 'host': name, 'name': name, 'tasks': []},
          ]);
        }
        if (call.method != 'sessions') throw StateError(call.method);
        if (call.arguments['host'] == 'slow') {
          slowCalls++;
          return slow.future;
        }
        return jsonEncode({
          'enabled': granted,
          'active': 21,
          'total': 30,
          'items': [
            for (var i = 1; i <= 16; i++)
              {
                'epoch': 'batch',
                'stage': 'tool',
                'operation': 'read_file',
                'elapsed_secs': 85,
                'idle_secs': 63,
                'stalled': true,
                'title': 'Job $i',
                'agent': 'Agent',
                'model': 'Qwen',
                'input_tokens': 350,
                'output_tokens': 70,
              },
          ],
        });
      });
      addTearDown(() => messenger.setMockMethodCallHandler(wire, null));
      await tester.pumpWidget(const MaterialApp(home: Mobile()));
      await tester.pumpAndSettle();
      expect(find.textContaining('активных чатов 21'), findsOneWidget);
      expect(
        find.textContaining('read_file · 1 мин 25 с · Без прогресса 1 мин 3 с'),
        findsNWidgets(3),
      );
      expect(find.text('Agent · Qwen · Job 4'), findsNothing);
      await tester.tap(find.text('Agent · Qwen · Job 1'));
      await tester.pumpAndSettle();
      expect(find.textContaining('350 вх. · 70 вых.'), findsWidgets);
      granted = false;
      await tester.pageBack();
      await tester.pumpAndSettle();
      expect(find.textContaining('чаты закрыты'), findsOneWidget);
      expect(find.textContaining('read_file'), findsNothing);
      expect(slowCalls, 1);
      slow.complete(jsonEncode({'error': 'unavailable'}));
      await tester.pumpAndSettle();
      expect(find.textContaining('Нет связи'), findsOneWidget);
      expect(find.textContaining('чаты закрыты'), findsOneWidget);
    },
  );
  testWidgets(
    'Bound dashboard checks and reserve interactive requests across hosts',
    (tester) async {
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      final pending = <String, Completer<String>>{};
      final starts = <String>[];
      final info = <String>[];
      messenger.setMockMethodCallHandler(wire, (call) async {
        if (call.method == 'historyRead') {
          return jsonEncode([
            for (var i = 1; i <= 7; i++)
              {'id': 'same-id', 'host': 'pc$i', 'name': 'Host $i', 'tasks': []},
          ]);
        }
        final host = call.arguments['host'] as String;
        final op = jsonDecode(call.arguments['body'])['op'];
        if (op == 'info') {
          expect(call.arguments['overview'], isNull);
          info.add(host);
          return jsonEncode({'enabled': false, 'tasks': false});
        }
        expect(op, 'list');
        expect(call.arguments['overview'], true);
        expect(pending.containsKey(host), false);
        starts.add(host);
        final reply = Completer<String>();
        pending[host] = reply;
        return reply.future;
      });
      addTearDown(() => messenger.setMockMethodCallHandler(wire, null));
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pumpWidget(const MaterialApp(home: Mobile()));
      await tester.pumpAndSettle();
      expect(starts, ['pc1', 'pc2', 'pc3']);
      await tester.pump(const Duration(seconds: 16));
      expect(starts.length, 3);
      void finish(String host) {
        pending.remove(host)!.complete('{"enabled":false}');
      }

      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.paused);
      finish('pc2');
      await tester.pump(const Duration(seconds: 16));
      expect(starts.length, 3);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pump(const Duration(seconds: 8));
      await tester.pumpAndSettle();
      expect(starts.last, 'pc4');
      expect(pending.length, 3);
      // Three probes still open. Interactively reach a host waiting in the queue.
      await tester.ensureVisible(find.text('Host 5'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Host 5'));
      await tester.pumpAndSettle();
      expect(info, ['pc5']);
      expect(find.textContaining('задания отключены'), findsOneWidget);
      for (final host in pending.keys.toList()) {
        finish(host);
      }
      await tester.pumpAndSettle();
      expect(starts.length, 4);
      await tester.tap(find.byType(BackButton));
      await tester.pumpAndSettle();
      expect(pending.length, 3);
      while (pending.isNotEmpty && starts.length <= 11) {
        finish(pending.keys.first);
        await tester.pumpAndSettle();
      }
      expect(pending, isEmpty);
      expect(starts.skip(4), [for (var i = 1; i <= 7; i++) 'pc$i']);
    },
  );

  test('Only running tools show names and old hosts need no new fields', () {
    expect(
      activityLine({'epoch': 'e', 'stage': 'approval', 'operation': 'old'}),
      'Ждёт подтверждения',
    );
    expect(
      activityLine({'epoch': 'e', 'elapsed_secs': 7320, 'stage': 'model'}),
      'Запрос к модели · 2 ч 2 мин',
    );
    expect(
      activityLine({'epoch': null, 'operation': 'old'}),
      'Нет активного запуска',
    );
  });
}
