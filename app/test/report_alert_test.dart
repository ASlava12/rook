import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/mobile.dart';

void main() {
  testWidgets(
    'Report watch needs consent, a clean baseline and can stop offline',
    (tester) async {
      final bus = tester.binding.defaultBinaryMessenger;
      var granted = false, allowed = false, clean = false;
      final writes = <Map>[];
      var reads = 0;
      bus.setMockMethodCallHandler(wire, (call) async {
        switch (call.method) {
          case 'historyRead':
            return '[{"host":"localhost","id":"phone","name":"Office","port":9030,"pin":"key","tasks":[]}]';
          case 'historyWrite':
            writes.add(jsonDecode(call.arguments).single);
            return true;
          case 'sessions':
            if (jsonDecode(call.arguments['body'])['op'] == 'report_status') {
              reads++;
              return jsonEncode({
                'markers': ['a' * 24],
                if (!clean) 'reply': 'private',
              });
            }
            return jsonEncode({
              'enabled': true,
              'items': [],
              'tasks': false,
              'report_alerts': granted,
            });
          case 'alertPermission':
            return allowed;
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
      const start = 'Уведомлять об отчётах · 24 ч';
      expect(find.text(start), findsNothing);
      granted = true;
      await tester.tap(find.byIcon(Icons.refresh));
      await tester.pumpAndSettle();
      await tap(start);
      await tap('Отмена');
      await tap(start);
      await tap('Включить на сутки');
      expect(reads, 0);
      allowed = true;
      await tap(start);
      await tap('Включить на сутки');
      expect(writes, isEmpty);
      clean = true;
      await tap(start);
      await tap('Включить на сутки');
      expect(writes.single['reportWatch']['markers'], ['a' * 24]);
      expect(
        writes.single['reportWatch']['id'],
        matches(RegExp(r'^[a-f0-9]{32}$')),
      );
      granted = false;
      await tap('Отключить уведомления об отчётах');
      expect(writes.last.containsKey('reportWatch'), false);
      expect(reads, 2);
      await tester.pumpWidget(const SizedBox());
    },
  );
}
