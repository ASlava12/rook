import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/chats.dart';
import 'package:rook_app/common.dart';

void main() {
  testWidgets(
    'Only a deliberate request loads known charges, unknown usage and branch scope',
    (tester) async {
      final reads = <Json>[];
      var supported = false;
      Future<Json> send(Json cmd) async {
        if (cmd['op'] == 'list') {
          return {
            'enabled': true,
            'total': 1,
            if (supported) 'costs': true,
            'items': [
              {
                'title': 'Budget',
                'agent': 'Dev',
                'model': 'latest',
                'session': 'saved',
              },
            ],
          };
        }
        reads.add(cmd);
        return {
          'models': [
            {
              'model': 'first',
              'input': 42,
              'output': 3,
              'reported': 1,
              'calls': 2,
              'priced': 1,
              'known_usd': 0.0000001,
            },
            {'model': null, 'reported': 0, 'calls': 1, 'priced': 0},
            {
              'other': true,
              'input': 13,
              'output': 4,
              'reported': 1,
              'calls': 1,
              'priced': 1,
              'known_usd': 0,
            },
          ],
          'known_usd': 0.0000001,
          'has_delegates': true,
          'delegated': 0.125,
          'branch': true,
          'unassigned': 2,
        };
      }

      await tester.pumpWidget(MaterialApp(home: Chats('PC', send)));
      await tester.pumpAndSettle();
      expect(find.text('Расход'), findsNothing);
      supported = true;
      await tester.tap(find.byIcon(Icons.refresh));
      await tester.pumpAndSettle();
      expect(reads, isEmpty);
      await tester.tap(find.text('Расход'));
      await tester.pumpAndSettle();
      expect(reads, [
        {'op': 'costs', 'session': 'saved'},
      ]);
      for (final text in [
        'Ответы в чате · < 0.000001 USD',
        'Включена история до создания ветки.',
        '42 вх. · 3 вых. токенов',
        'Данные о токенах · 1 из 2',
        'Модель неизвестна',
        'Токены неизвестны',
        'Оценено · 0 из 1 · нет оценки',
        'Другие модели',
        'Оценено · 1 из 1 · 0.000000 USD',
        'Подагенты отдельно · 0.125000 USD',
        'Записей без разбивки · 2',
      ]) {
        expect(find.text(text), findsOneWidget);
      }
      await tester.tap(find.text('Закрыть'));
      await tester.pumpAndSettle();
      expect(reads, hasLength(1));
    },
  );
}
