import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/chats.dart';
import 'package:rook_app/common.dart';

void main() {
  testWidgets('Only a capable chat grant offers reports', (tester) async {
    for (final frame in [
      {'enabled': false, 'schedule_reports': true},
      {'enabled': true, 'items': [], 'total': 0},
    ]) {
      await tester.pumpWidget(
        MaterialApp(home: Chats('PC', (_) async => frame, key: UniqueKey())),
      );
      await tester.pumpAndSettle();
      expect(find.byTooltip('Отчёты по расписанию'), findsNothing);
    }
  });
  testWidgets('Cursor, frozen reply, refresh and lost access', (tester) async {
    var denied = false;
    Future<Json> send(Json p) async {
      if (denied) return {'enabled': false};
      switch (p['op']) {
        case 'list':
          return {
            'enabled': true,
            'schedule_reports': true,
            'items': [],
            'total': 0,
          };
        case 'reports':
          final old = p['before'] == 'B';
          return {
            'more': !old,
            'items': [
              {
                'session': old ? 'A' : 'B',
                'title': old ? 'Yesterday' : 'Today',
                'at': 123456,
              },
            ],
          };
        case 'report':
          return {'session': p['session'], 'reply': 'Snapshot', 'more': true};
        default:
          throw StateError('unexpected');
      }
    }

    await tester.pumpWidget(MaterialApp(home: Chats('PC', send)));
    await tester.pumpAndSettle();
    Future<void> tap(Finder f) async {
      await tester.tap(f);
      await tester.pumpAndSettle();
    }

    await tap(find.byTooltip('Отчёты по расписанию'));
    await tap(find.text('Старее'));
    await tap(find.text('Yesterday'));
    expect(find.text('Snapshot'), findsOneWidget);
    expect(find.textContaining('4096'), findsOneWidget);
    await tap(find.text('Закрыть'));
    await tap(find.text('Новее'));
    expect(find.text('Today'), findsOneWidget);
    denied = true;
    await tap(find.text('Today'));
    expect(find.text('Today'), findsNothing);
    expect(find.textContaining('Проверьте соединение'), findsOneWidget);
    denied = false;
    await tap(find.byTooltip('Обновить отчёты'));
    expect(find.text('Today'), findsOneWidget);
  });
}
