import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/mobile.dart';

void main() {
  testWidgets(
    'Changing a task grant refreshes actions without hiding local history or chats',
    (tester) async {
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      var grant = <String, dynamic>{'tasks': false};
      final unexpected = <String>[];
      messenger.setMockMethodCallHandler(wire, (call) async {
        if (call.method == 'historyRead') {
          return jsonEncode([
            {
              'name': 'Home PC',
              'host': '127.0.0.1',
              'id': 'phone',
              'port': 9030,
              'tasks': [
                {
                  'text': 'local job',
                  'status': 'completed',
                  'receipt': 'already-done',
                },
                {
                  'text': 'waiting job',
                  'status': 'pending',
                  'receipt': 'waiting',
                },
              ],
            },
          ]);
        }
        if (call.method == 'sessions') {
          final body = jsonDecode(call.arguments['body']);
          if (body['op'] == 'list') {
            return jsonEncode({'enabled': true, 'items': []});
          }
          if (body['op'] == 'info') {
            return jsonEncode({'enabled': true, ...grant});
          }
        }
        if (call.method == 'query' &&
            grant['tasks'] != false &&
            grant['tasks'] is! String) {
          return jsonEncode({'receipt': 'waiting', 'status': 'pending'});
        }
        if (call.method == 'historyWrite') return null;
        unexpected.add(call.method);
        return '{}';
      });
      addTearDown(() => messenger.setMockMethodCallHandler(wire, null));
      await tester.pumpWidget(const MaterialApp(home: Mobile()));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Home PC'));
      await tester.pumpAndSettle();
      void check(bool allowed) {
        expect(find.text('Агенты и чаты'), findsOneWidget);
        expect(find.text('local job'), findsOneWidget);
        for (final finder in [
          find.byType(Compose),
          find.text('Результат'),
          find.text('Отменить'),
        ]) {
          expect(finder, allowed ? findsOneWidget : findsNothing);
        }
      }

      check(false);
      expect(find.text('В сети · задания отключены на ПК'), findsOneWidget);
      for (final value in [true, false, 'true', null]) {
        grant = {'tasks': ?value};
        await tester.tap(find.byIcon(Icons.refresh));
        await tester.pumpAndSettle();
        check(value == true || value == null);
      }
      expect(unexpected, isEmpty);
      await tester.pumpWidget(const SizedBox());
    },
  );
}
