import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/mobile.dart';

void main() {
  testWidgets(
    'Only local route metadata is displayed and history is isolated per PC',
    (tester) async {
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      var transport = 'direct';
      var failed = false;
      messenger.setMockMethodCallHandler(wire, (call) async {
        if (call.method == 'historyRead') {
          return jsonEncode([
            for (final name in ['Home', 'Work'])
              {'id': 'same-id', 'name': name, 'host': name, 'tasks': []},
          ]);
        }
        expect(call.method, 'sessions');
        expect(call.arguments['measure'], true);
        final body = jsonEncode({
          'enabled': false,
          'tasks': true,
          'transport': 'spoofed',
          'prompt': 'secret',
        });
        if (call.arguments['host'] == 'Work') return body;
        if (failed) {
          throw PlatformException(
            code: 'connection',
            message: 'Нет ответа',
            details: 'p2p',
          );
        }
        return {'body': body, 'transport': transport};
      });
      addTearDown(() => messenger.setMockMethodCallHandler(wire, null));
      await tester.pumpWidget(const MaterialApp(home: Mobile()));
      await tester.pumpAndSettle();
      expect(find.textContaining('Прямой P2P'), findsOneWidget);
      expect(find.textContaining('Маршрут неизвестен'), findsOneWidget);
      expect(find.textContaining('spoofed'), findsNothing);
      transport = 'relay';
      await tester.tap(find.text('Home'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Ретранслятор · '), findsOneWidget);
      failed = true;
      await tester.tap(find.byIcon(Icons.refresh));
      await tester.pumpAndSettle();
      expect(find.textContaining('мс · Сбой'), findsOneWidget);
      await tester.tap(find.byTooltip('История соединений'));
      await tester.pumpAndSettle();
      expect(find.text('Связь с ПК'), findsOneWidget);
      expect(find.textContaining('Прямой P2P'), findsOneWidget);
      expect(find.textContaining('Ретранслятор · '), findsOneWidget);
      expect(find.textContaining('Маршрут неизвестен'), findsNothing);
      expect(find.textContaining('secret'), findsNothing);
    },
  );
  test('Unknown metadata never renders addresses or raw errors', () {
    expect(
      ConnectionCheck('https://secret.invalid', 51, false).summary,
      'Маршрут неизвестен · 51 мс · Сбой',
    );
    expect(ConnectionCheck('lan', 7, true).summary, 'LAN · 7 мс · Ответ');
  });
}
