import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/chats.dart';

void main() {
  testWidgets('Review destination and data sharing before a phone prompt', (
    tester,
  ) async {
    final requests = <String>[];
    await tester.pumpWidget(
      MaterialApp(
        home: Chats('My PC', (body) async {
          requests.add(body['op']);
          if (body['op'] == 'continue') {
            return {'error': 'local_check'};
          }
          return {
            'enabled': true,
            'can_continue': true,
            'total': 1,
            'items': [
              {'title': 'Project review', 'session': 'session', 'revision': 12},
            ],
          };
        }),
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.text('Продолжить'));
    await tester.pumpAndSettle();
    expect(find.textContaining('My PC · Project review'), findsOneWidget);
    expect(find.textContaining('провайдеру модели'), findsOneWidget);
    await tester.tap(find.text('Отмена'));
    await tester.pumpAndSettle();
    expect(requests, ['list']);
    await tester.tap(find.text('Продолжить'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextField), 'inspect');
    await tester.tap(find.text('Отправить'));
    await tester.pumpAndSettle();
    expect(find.textContaining('локальной проверки проекта'), findsOneWidget);
    expect(requests, ['list', 'continue', 'list']);
    await tester.pumpWidget(const SizedBox());
  });

  for (final (rights, stop, resume) in [
    (<String, dynamic>{}, false, false),
    ({'manage': false}, false, false),
    ({'manage': true}, true, true),
    ({'manage': false, 'can_stop': true, 'can_continue': false}, true, false),
    ({'manage': false, 'can_stop': false, 'can_continue': true}, false, true),
    ({'manage': true, 'can_stop': false}, false, false),
    ({'can_stop': true, 'can_continue': true}, true, true),
  ]) {
    testWidgets('Controls require explicit management grant ($rights)', (
      tester,
    ) async {
      await tester.pumpWidget(
        MaterialApp(
          home: Chats(
            'PC',
            (request) async => {
              'enabled': true,
              ...rights,
              'total': 2,
              'items': [
                {'title': 'active', 'epoch': '1'},
                {'title': 'idle'},
              ],
            },
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('Ответ'), findsNWidgets(2));
      expect(find.text('Стоп'), stop ? findsOneWidget : findsNothing);
      expect(find.text('Продолжить'), resume ? findsOneWidget : findsNothing);
      expect(find.text('Уточнить'), findsNothing);
      await tester.pumpWidget(const SizedBox());
    });
  }
}
