import 'dart:async';
import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/mobile.dart';

String id(int i) => i.toString().padLeft(26, '0');

class Fleet {
  final requests = <Json>[];
  final saves = <String>[];
  final int count;
  Fleet(this.count);
  Future<Json> Function(Json) response = (body) async => {'enabled': false};

  Future<void> start(WidgetTester tester) async {
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(wire, (call) async {
      if (call.method == 'historyRead') {
        return jsonEncode([
          {
            'id': 'phone',
            'host': 'local',
            'name': 'Work PC',
            'tasks': [
              for (int i = 1; i <= count; i++)
                {
                  'status': 'running',
                  'receipt': id(i),
                  'text': 'private task $i',
                },
              {'status': 'completed', 'receipt': id(count + 1), 'text': 'old'},
            ],
          },
        ]);
      }
      if (call.method == 'historyWrite') {
        saves.add(call.arguments);
        return null;
      }
      final body = jsonDecode(call.arguments['body']) as Json;
      requests.add(body);
      return jsonEncode(await response(body));
    });
    addTearDown(() => messenger.setMockMethodCallHandler(wire, null));
    await tester.pumpWidget(const MaterialApp(home: Mobile()));
    await tester.pumpAndSettle();
  }
}

Future<void> tick(WidgetTester tester) async {
  await tester.pump(const Duration(seconds: 8));
  await tester.pumpAndSettle();
}

void main() {
  testWidgets(
    'Overview rotates at eight, sends only receipts, and expires stalled counters',
    (tester) async {
      final fleet = Fleet(10);
      final stalled = Completer<Json>();
      fleet.response = (body) async {
        if (fleet.requests.length > 2) return stalled.future;
        return {
          'enabled': false,
          'tasks': true,
          'task_status': [
            for (final key in body['receipts'])
              {
                'receipt': key,
                'status': key == id(2)
                    ? 'blocked'
                    : key == id(3)
                    ? null
                    : 'running',
                'iterations': 1,
                'tokens': 15,
              },
          ],
        };
      };
      await fleet.start(tester);
      expect(fleet.requests.single, {
        'op': 'list',
        'receipts': [for (int i = 1; i <= 8; i++) id(i)],
      });
      expect(
        find.textContaining(
          'В работе: 7 · Требуют внимания: 1 · Статус не подтверждён: 2',
        ),
        findsOneWidget,
      );
      expect(find.textContaining('private task'), findsNothing);
      await tick(tester);
      expect(fleet.requests.last['receipts'].take(2), [id(9), id(10)]);
      expect(find.text('В работе: 9 · Требуют внимания: 1'), findsOneWidget);
      expect(
        jsonDecode(fleet.saves.last).first['tasks'][2]['status'],
        'pending',
      );
      await tester.pump(const Duration(seconds: 31));
      await tester.pumpAndSettle();
      expect(find.text('Статус не подтверждён: 10'), findsOneWidget);
      stalled.complete({'enabled': false, 'tasks': false});
      await tester.pumpAndSettle();
      expect(find.textContaining('Задания отключены'), findsOneWidget);
      expect(fleet.requests, hasLength(3));
    },
  );

  testWidgets(
    'Bad dashboard batches are rejected together and old servers retain chat lists',
    (tester) async {
      final fleet = Fleet(2);
      fleet.response = (body) async => {
        'enabled': false,
        'tasks': true,
        'task_status': [
          {'receipt': id(1), 'status': 'completed'},
          {'receipt': id(55), 'status': 'running'},
        ],
      };
      await fleet.start(tester);
      expect(fleet.saves, isEmpty);
      expect(find.textContaining('Статус не подтверждён: 2'), findsOneWidget);
      fleet.response = (body) async => body.containsKey('receipts')
          ? {'error': 'invalid'}
          : {'enabled': true, 'items': []};
      await tick(tester);
      expect(fleet.requests.last, {'op': 'list'});
      expect(find.textContaining('активных чатов 0'), findsOneWidget);
      expect(fleet.saves, isEmpty);
    },
  );

  testWidgets('A late overview cannot revert a newer individual status', (
    tester,
  ) async {
    final fleet = Fleet(1);
    final late = Completer<Json>();
    fleet.response = (body) async {
      if (body['op'] == 'list') return late.future;
      if (body['op'] == 'info') return {'enabled': false, 'tasks': true};
      return {'receipt': id(1), 'status': null, 'iterations': 0, 'tokens': 0};
    };
    await fleet.start(tester);
    await tester.tap(find.text('Work PC'));
    await tester.pumpAndSettle();
    expect(find.text('В очереди'), findsOneWidget);
    expect(find.text('Показан последний известный статус'), findsNothing);
    late.complete({
      'enabled': false,
      'tasks': true,
      'task_status': [
        {'receipt': id(1), 'status': 'blocked'},
      ],
    });
    await tester.pumpAndSettle();
    expect(find.text('В очереди'), findsOneWidget);
    expect(jsonDecode(fleet.saves.last).first['tasks'][0]['status'], 'pending');
  });
}
