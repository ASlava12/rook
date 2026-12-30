import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/revokers.dart';
import 'package:rook_app/common.dart';

void main() {
  testWidgets(
    'Pending and missed revocations remain visible and removal needs confirmation',
    (tester) async {
      var removed = false;
      var pending = 2;
      final pin = 'aa' * 32;
      Future<Json> send(List<String> cmd) async {
        switch (cmd.first) {
          case 'revokers':
            return {
              'peers': [
                if (!removed)
                  {
                    'pin': pin,
                    'address': '192.168.1.10:9030',
                    'pending': pending,
                    'missed': 1,
                  },
              ],
            };
          case 'sync-revocations':
            pending = 1;
            return {'delivered': 1, 'pending': 1};
          case 'forget-revoker':
            expect(cmd.last, pin);
            removed = true;
            return {};
          default:
            throw StateError(cmd.first);
        }
      }

      await tester.pumpWidget(
        MaterialApp(home: Scaffold(body: Revokers(send))),
      );
      await tester.pumpAndSettle();
      expect(find.textContaining('Ожидают доставки · 2'), findsOneWidget);
      await tester.tap(find.text('Отправить сейчас'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Доставлено 1 · ожидают 1'), findsOneWidget);
      expect(find.textContaining('Пропущено · 1'), findsOneWidget);
      for (final button in ['Отмена', 'Отключить']) {
        expect(removed, isFalse);
        final icon = find.byIcon(Icons.link_off);
        await tester.ensureVisible(icon);
        await tester.tap(icon);
        await tester.pumpAndSettle();
        await tester.tap(find.text(button));
        await tester.pumpAndSettle();
      }
      expect(removed, isTrue);
      expect(find.textContaining('192.168.1.10'), findsNothing);
    },
  );
  testWidgets(
    'P2P routes expose the local descriptor and require manual consent outside the active network',
    (tester) async {
      final id = 'ab' * 32;
      final local = '$id@https://private.example';
      var syncs = 0;
      Future<Json> send(List<String> cmd) async {
        if (cmd.first == 'sync-revocations') {
          syncs++;
          return {'delivered': 0, 'pending': 1};
        }
        return {
          'peers': [
            {
              'address': 'iroh:$id',
              'pin': 'cc' * 32,
              'pending': 1,
              'missed': 0,
            },
          ],
        };
      }

      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(body: Revokers(send, localPeer: local)),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('iroh:$local'), findsOneWidget);
      expect(find.textContaining('Для автоотправки'), findsOneWidget);
      for (final choice in ['Отмена', 'Отправить']) {
        expect(syncs, 0);
        await tester.tap(find.text('Отправить сейчас'));
        await tester.pumpAndSettle();
        expect(find.textContaining('Mainline'), findsOneWidget);
        await tester.tap(find.text(choice));
        await tester.pumpAndSettle();
      }
      expect(syncs, 1);
    },
  );
}
