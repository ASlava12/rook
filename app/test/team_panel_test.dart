import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/team_panel.dart';

void main() {
  test('board and role limits count UTF-8 bytes', () {
    expect(validTeamName('Отчёт-2', 48), isTrue);
    expect(validTeamName('я' * 16, 32), isTrue);
    for (final key in ['я' * 17, 'a/b', 'a.b', ' ', '']) {
      expect(validTeamName(key, 32), isFalse);
    }
  });
  testWidgets('archived board shows task, note and most recent report', (
    t,
  ) async {
    Json? choice;
    final data = <String, dynamic>{
      'roles': <String, dynamic>{},
      'team_budget_usd': 2,
      'boards': <String, dynamic>{
        'weekly': <String, dynamic>{
          'last_budget': <String, dynamic>{
            'limit_nano_usd': 1000000000,
            'usage': <String, dynamic>{
              'committed': 12300000,
              'uncertain': 1,
              'allocated': 10000000,
              'admitted': 3,
              'refused': 1,
              'outstanding': 0,
            },
          },
          'tasks': [
            <String, dynamic>{'id': 1, 'title': 'задача', 'done': true},
          ],
          'notes': [
            <String, dynamic>{'text': 'итог'},
          ],
          'roles': <String, dynamic>{
            'reviewer': [
              <String, dynamic>{
                'task': 'check',
                'status': 'finished',
                'session': 'child',
                'reply': 'tested',
              },
            ],
          },
        },
      },
    };
    await t.pumpWidget(
      MaterialApp(
        home: Builder(
          builder: (context) => Scaffold(
            body: TextButton(
              onPressed: () async {
                choice = await showDialog<Json>(
                  context: context,
                  builder: (_) => TeamPanel(data, null),
                );
              },
              child: const Text('open'),
            ),
          ),
        ),
      ),
    );
    await t.tap(find.text('open'));
    await t.pumpAndSettle();
    expect(find.textContaining('Лимит на ход команды · 2 USD'), findsOneWidget);
    expect(find.textContaining('0.0123 из 1 USD'), findsOneWidget);
    expect(
      find.textContaining('Выделено удалённым агентам · 0.01 USD'),
      findsOneWidget,
    );
    expect(find.textContaining('0.000000001 USD'), findsOneWidget);
    expect(find.textContaining('разрешено 3, отклонено 1'), findsOneWidget);
    expect(find.textContaining('1/1'), findsOneWidget);
    expect(find.textContaining('итог'), findsOneWidget);
    await t.ensureVisible(find.text('reviewer'));
    await t.pumpAndSettle();
    await t.tap(find.text('reviewer'));
    await t.pumpAndSettle();
    expect(find.textContaining('tested'), findsOneWidget);
    await t.tap(find.text('Выбрать'));
    await t.pumpAndSettle();
    expect(choice, {'name': 'weekly'});
  });
}
