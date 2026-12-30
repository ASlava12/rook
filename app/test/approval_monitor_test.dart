import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/mobile.dart';

void main() {
  testWidgets(
    'Background approval watch requires capability, confirmation and permission',
    (tester) async {
      final bus = tester.binding.defaultBinaryMessenger;
      var granted = false, allowed = false, active = false;
      final starts = <Map>[];
      bus.setMockMethodCallHandler(wire, (call) async {
        switch (call.method) {
          case 'historyRead':
            return '[{"host":"localhost","id":"phone","name":"Office","port":9030,"pin":"key","tasks":[]}]';
          case 'sessions':
            return jsonEncode({
              'enabled': true,
              'items': [],
              'tasks': false,
              'approval_alerts': granted,
            });
          case 'watchingApprovals':
            return active;
          case 'approvalPermission':
            return allowed;
          case 'watchApprovals':
            starts.add(call.arguments);
            return active = true;
          case 'stopApprovals':
            return active = false;
          default:
            throw StateError(call.method);
        }
      });
      addTearDown(() => bus.setMockMethodCallHandler(wire, null));
      await tester.pumpWidget(const MaterialApp(home: Mobile()));
      await tester.pumpAndSettle();
      Future<void> tap(String text) async {
        await tester.tap(find.text(text));
        await tester.pumpAndSettle();
      }

      await tap('Office');
      const start = 'Уведомлять о разрешениях · 1 ч';
      expect(find.text(start), findsNothing);
      granted = true;
      await tester.tap(find.byIcon(Icons.refresh));
      await tester.pumpAndSettle();
      await tap(start);
      await tap('Отмена');
      expect(starts, isEmpty);
      await tap(start);
      await tap('Включить на час');
      expect(starts, isEmpty);
      allowed = true;
      await tap(start);
      await tap('Включить на час');
      expect(starts.single['id'], 'phone');
      expect(starts.single.containsKey('body'), false);
      expect(active, true);
      await tap('Остановить проверку разрешений');
      expect(active, false);
      await tester.pumpWidget(const SizedBox());
    },
  );
}
