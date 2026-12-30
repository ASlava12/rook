import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/mobile.dart';
import 'package:rook_app/chats.dart';

Json listing() => {
  'enabled': true,
  'can_continue': true,
  'continue_lookup': true,
  'total': 1,
  'items': [
    {'title': 'Record', 'session': 'session', 'revision': 12},
  ],
};

void main() {
  for (final op in ['read', 'continue']) {
    testWidgets(
      'Local inspection blocks phone retry after $op until refreshed',
      (tester) async {
        final changes = <Json?>[];
        final commands = <String>[];
        var blocked = true;
        await tester.pumpWidget(
          MaterialApp(
            home: Chats(
              'PC',
              (request) async {
                if (request['op'] == 'list') return listing();
                commands.add(request['op']);
                if (request['op'] == 'continue') {
                  return {'error': 'review_required'};
                }
                return blocked
                    ? {'review_required': true, 'reply': 'old answer'}
                    : {'reply': 'fresh answer'};
              },
              persist: (previous, next) async {
                changes.add(next);
              },
            ),
          ),
        );
        await tester.pumpAndSettle();
        await tester.tap(find.text(op == 'read' ? 'Ответ' : 'Продолжить'));
        await tester.pumpAndSettle();
        if (op == 'continue') {
          await tester.enterText(find.byType(TextField), 'Check the result');
          await tester.tap(find.text('Отправить'));
          await tester.pumpAndSettle();
          expect(changes, hasLength(2));
          expect(changes.last, isNull);
        }
        expect(
          find.textContaining('Исход операции неизвестен'),
          findsOneWidget,
        );
        expect(find.text('old answer'), findsNothing);
        expect(find.text('Продолжить'), findsNothing);
        blocked = false;
        await tester.tap(find.text('Обновить статус'));
        await tester.pumpAndSettle();
        expect(find.text('fresh answer'), findsOneWidget);
        await tester.tap(find.text('Закрыть'));
        await tester.pumpAndSettle();
        expect(find.text('Продолжить'), findsOneWidget);
        expect(commands, [op, 'read']);
        await tester.pumpWidget(const SizedBox());
      },
    );
  }

  testWidgets(
    'Lost chat acknowledgement survives phone restart without resending text',
    (tester) async {
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      var saved = jsonEncode([
        {
          'id': 'phone',
          'name': 'Home PC',
          'host': '127.0.0.1',
          'port': 9030,
          'tasks': [],
        },
      ]);
      var status = 'pending';
      final sends = <Json>[];
      final lookups = <Json>[];
      String? before;
      messenger.setMockMethodCallHandler(wire, (call) async {
        if (call.method == 'historyRead') return saved;
        if (call.method == 'historyWrite') {
          saved = call.arguments;
          return null;
        }
        if (call.method == 'sessions') {
          final body = jsonDecode(call.arguments['body']);
          switch (body['op']) {
            case 'list':
              return jsonEncode(listing());
            case 'info':
              return jsonEncode({'enabled': true, 'tasks': false});
            case 'continue':
              before = saved;
              sends.add(body);
              throw PlatformException(code: 'offline');
            case 'continue_status':
              lookups.add(body);
              return jsonEncode({...body, 'status': status});
          }
        }
        return null;
      });
      addTearDown(() => messenger.setMockMethodCallHandler(wire, null));
      Future<void> start() async {
        await tester.pumpWidget(const MaterialApp(home: Mobile()));
        await tester.pumpAndSettle();
        for (final name in ['Home PC', 'Агенты и чаты']) {
          await tester.tap(find.text(name));
          await tester.pumpAndSettle();
        }
      }

      await start();
      await tester.tap(find.text('Продолжить'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextField), 'private text');
      await tester.tap(find.text('Отправить'));
      await tester.pumpAndSettle();
      final ids = {'id': sends.single['id'], 'session': 'session'};
      expect(jsonDecode(before!).first['pending_chat'], ids);
      expect(saved, isNot(contains('private text')));
      expect(find.text('Продолжить'), findsNothing);
      expect(find.text('Снять отметку'), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
      status = 'admitted';
      await start();
      expect(find.textContaining('ПК принял сообщение'), findsOneWidget);
      expect(jsonDecode(saved).first.containsKey('pending_chat'), isFalse);
      expect(lookups, [
        for (var i = 0; i < 2; i++) {'op': 'continue_status', ...ids},
      ]);
      expect(sends, hasLength(1));
      await tester.pumpWidget(const SizedBox());
    },
  );
  for (final legacy in [true, false]) {
    testWidgets(
      'Untrusted receipt keeps guard until manual confirmation legacy=$legacy',
      (tester) async {
        final ops = <String>[];
        final changes = <Json?>[];
        await tester.pumpWidget(
          MaterialApp(
            home: Chats(
              'PC',
              (request) async {
                ops.add(request['op']);
                return request['op'] == 'list'
                    ? {...listing(), 'continue_lookup': !legacy}
                    : {'session': 'other', 'id': 'id', 'status': 'admitted'};
              },
              pending: {'session': 'session', 'id': 'id'},
              persist: (previous, next) async {
                changes.add(next);
              },
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(ops, ['list', if (!legacy) 'continue_status']);
        expect(changes, isEmpty);
        expect(find.text('Продолжить'), findsNothing);
        await tester.tap(find.text('Снять отметку'));
        await tester.pumpAndSettle();
        expect(changes, isEmpty);
        await tester.tap(find.text('Снять отметку').last);
        await tester.pumpAndSettle();
        expect(changes, [null]);
        expect(find.text('Продолжить'), findsOneWidget);
        await tester.pumpWidget(const SizedBox());
      },
    );
  }
}
