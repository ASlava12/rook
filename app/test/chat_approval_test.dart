import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/chats.dart';

void main() {
  for (final scenario in [
    'legacy',
    'expired',
    'changed',
    'close',
    'deny',
    'allow',
    'lost',
    'cancel',
    'missing',
  ]) {
    testWidgets('One phone decision per request - $scenario', (tester) async {
      final checks = <Map>[];
      final decisions = <Map>[];
      const scope = {'session': 's', 'epoch': 'e'};
      const handle = {'id': 'i', 'ticket': 't'};
      const args = '{"path":"note","content":"ok"}';
      await tester.pumpWidget(
        MaterialApp(
          home: Chats(
            'Office PC',
            (r) async {
              switch (r['op']) {
                case 'list':
                  return {
                    'enabled': true,
                    'manage': true,
                    if (scenario != 'legacy') 'can_approve': true,
                    'total': 1,
                    'items': [
                      {'title': 'Example', ...scope, 'pending_approval': true},
                    ],
                  };
                case 'review':
                  expect(r, {'op': 'review', ...scope});
                  return {
                    ...scope,
                    ...handle,
                    if (scenario == 'changed') 'epoch': 'next',
                    'seconds': scenario == 'expired' ? 0 : 90,
                    'tool': 'write_file',
                    'arguments': args,
                  };
                case 'decide':
                  decisions.add(r);
                  if (scenario == 'lost') throw Exception('offline');
                  return {'ok': true, 'id': 'i', 'epoch': 'e'};
                default:
                  throw StateError('unexpected');
              }
            },
            authorize: scenario == 'missing'
                ? null
                : (request) async {
                    checks.add(Map.of(request));
                    return scenario != 'cancel';
                  },
          ),
        ),
      );
      await tester.pumpAndSettle();
      Future<void> tap(String label) async {
        final button = find.text(label);
        await tester.ensureVisible(button);
        await tester.tap(button);
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 400));
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 400));
      }

      if (scenario == 'legacy' || scenario == 'missing') {
        expect(find.text('Проверить действие'), findsNothing);
      } else {
        await tap('Проверить действие');
        if (['expired', 'changed'].contains(scenario)) {
          expect(find.text('Разрешить один раз'), findsNothing);
          expect(find.textContaining('недоступен или истёк'), findsOneWidget);
        } else {
          expect(
            tester.widget<SelectableText>(find.byType(SelectableText)).data,
            args,
          );
          if (scenario == 'close') {
            await tap('Закрыть');
          } else if (scenario == 'deny') {
            await tap('Отклонить');
          } else {
            await tap('Разрешить один раз');
            expect(decisions, isEmpty);
            await tap('Подтвердить');
            if (scenario == 'lost') {
              expect(
                find.textContaining('Нет подтверждения решения'),
                findsOneWidget,
              );
            }
          }
        }
      }
      await tester.pump(const Duration(seconds: 16));
      if (scenario == 'cancel') {
        expect(checks, hasLength(1));
      } else {
        expect(checks, decisions);
      }
      expect(decisions, [
        if (['deny', 'allow', 'lost'].contains(scenario))
          {
            'op': 'decide',
            ...scope,
            ...handle,
            'allow_once': scenario != 'deny',
          },
      ]);
      await tester.pumpWidget(const SizedBox());
    });
  }
}
