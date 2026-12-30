import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/mobile.dart';

void main() {
  testWidgets(
    'Only a confirmed task can opt in, denial and cancellation leave no watch',
    (tester) async {
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      const receipt = '00000000000000000000000000';
      var offline = false;
      var permission = false;
      var attempts = 0;
      var saved = jsonEncode([
        {
          'name': 'Home PC',
          'id': 'phone',
          'host': '127.0.0.1',
          'port': 9030,
          'tasks': [
            {'receipt': receipt, 'status': 'running', 'text': 'job'},
          ],
        },
      ]);
      Json job() => jsonDecode(saved).first['tasks'].first;
      messenger.setMockMethodCallHandler(wire, (call) async {
        switch (call.method) {
          case 'historyRead':
            return saved;
          case 'historyWrite':
            saved = call.arguments;
            return true;
          case 'alertPermission':
            attempts++;
            return permission;
          case 'sessions':
            return jsonEncode({'enabled': true, 'tasks': true, 'items': []});
          case 'query':
            if (offline) return '{}';
            return jsonEncode({
              'receipt': receipt,
              'status': 'running',
              'tokens': 3,
              'iterations': 1,
            });
        }
        return null;
      });
      addTearDown(() => messenger.setMockMethodCallHandler(wire, null));
      await tester.pumpWidget(const MaterialApp(home: Mobile()));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Home PC'));
      await tester.pumpAndSettle();
      expect(attempts, 0);
      Future<void> tapAlert(String title, String action) async {
        await tester.ensureVisible(find.byTooltip(title));
        await tester.tap(find.byTooltip(title));
        await tester.pumpAndSettle();
        await tester.tap(find.text(action));
        await tester.pumpAndSettle();
      }

      await tapAlert('Уведомления о задании', 'Отмена');
      expect(attempts, 0);
      await tapAlert('Уведомления о задании', 'Включить на 24 часа');
      expect(job().containsKey('watchUntil'), isFalse);
      permission = true;
      final start = now();
      await tapAlert('Уведомления о задании', 'Включить на 24 часа');
      expect(
        job()['watchUntil'],
        inInclusiveRange(start + 86400, now() + 86400),
      );
      await tapAlert('Выключить уведомления', 'Выключить');
      expect(job().containsKey('watchUntil'), isFalse);
      expect(attempts, 2);
      offline = true;
      await tester.tap(find.byIcon(Icons.refresh));
      await tester.pumpAndSettle();
      expect(find.text('Показан последний известный статус'), findsOneWidget);
      expect(find.byTooltip('Уведомления о задании'), findsNothing);
      await tester.pumpWidget(const SizedBox());
    },
  );
}
