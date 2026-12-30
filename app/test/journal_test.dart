import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/journal.dart';

void main() {
  testWidgets('Page through original goal and inspect only selected calls', (
    t,
  ) async {
    t.view.physicalSize = const Size(1200, 1000);
    t.view.devicePixelRatio = 1;
    addTearDown(t.view.resetPhysicalSize);
    addTearDown(t.view.resetDevicePixelRatio);
    final calls = <String>[];
    bool changed = false;
    await t.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: TaskJournal(
            read: (path) async {
              calls.add(path);
              if (path == 'tasks') {
                return changed
                    ? null
                    : {
                        'status': 'needs_review',
                        'steps': [
                          {
                            'step': 'first',
                            'index': 1,
                            'kind': 'requirement',
                            'done': true,
                          },
                          {
                            'step': 'second',
                            'index': 2,
                            'kind': 'assumption',
                            'done': false,
                          },
                        ],
                        'evidence': {
                          'goal_event': 0,
                          'partial': true,
                          'uncertain_calls': [9],
                          'results': [
                            {'result_id': 5, 'kind': 'command', 'failed': true},
                          ],
                        },
                      };
              }
              if (path == 'history/9?offset=0') {
                return {
                  'entry': {'seq': 9, 'kind': 'call', 'body': 'operation'},
                };
              }
              if (path == 'history/0?offset=0') {
                return {
                  'entry': {'seq': 0, 'kind': 'user', 'body': 'original'},
                  'next_offset': 8,
                };
              }
              if (path == 'history/0?offset=8') {
                return {
                  'entry': {'seq': 0, 'kind': 'user', 'body': 'tail'},
                  'previous_offset': 0,
                };
              }
              if (path == 'history/5?offset=0') {
                return {
                  'entry': {'seq': 5, 'kind': 'result', 'body': 'output'},
                };
              }
              throw Exception(path);
            },
          ),
        ),
      ),
    );
    await t.pumpAndSettle();
    expect(calls, ['tasks', 'history/0?offset=0']);
    expect(find.text('original'), findsOneWidget);
    expect(find.text('Первый открытый пункт · 2'), findsOneWidget);
    expect(find.text('2 · Предположение'), findsOneWidget);
    await t.tap(find.text('Далее'));
    await t.pumpAndSettle();
    expect(find.text('tail'), findsOneWidget);
    await t.tap(find.text('#9 · Вызов без подтверждения'));
    await t.pumpAndSettle();
    expect(find.text('operation'), findsOneWidget);
    final result = find.text('#5 · Команда · ошибка');
    await t.scrollUntilVisible(
      result,
      150,
      scrollable: find
          .descendant(
            of: find.byType(ListView),
            matching: find.byType(Scrollable),
          )
          .first,
    );
    await t.pumpAndSettle();
    await t.tap(result);
    await t.pumpAndSettle();
    expect(find.text('output'), findsOneWidget);
    changed = true;
    await t.tap(find.byTooltip('Обновить журнал'));
    await t.pumpAndSettle();
    expect(find.textContaining('нет сохранённой задачи'), findsOneWidget);
    expect(find.text('tail'), findsNothing);
    expect(find.text('output'), findsNothing);
  });
  testWidgets('Session review survives an empty current sample', (t) async {
    bool pending = true;
    await t.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: TaskJournal(
            session: '01ARZ3NDEKTSV4RRFFQ69G5FAV',
            read: (path) async {
              expect(path, 'tasks');
              return {
                'steps': [],
                'status': 'running',
                'evidence': {'review_required': pending, 'uncertain_calls': []},
              };
            },
          ),
        ),
      ),
    );
    await t.pumpAndSettle();
    expect(find.textContaining('предыдущей задаче'), findsOneWidget);
    expect(
      find.text('rook session recovery 01ARZ3NDEKTSV4RRFFQ69G5FAV --family'),
      findsOneWidget,
    );
    expect(find.textContaining('Вызов без подтверждения'), findsNothing);
    pending = false;
    await t.tap(find.byTooltip('Обновить журнал'));
    await t.pumpAndSettle();
    expect(find.textContaining('предыдущей задаче'), findsNothing);
    expect(find.textContaining('rook session recovery'), findsNothing);
  });
  testWidgets('Never show unrelated history as the goal', (t) async {
    for (final entry in [
      {'seq': 7, 'kind': 'user', 'body': 'wrong'},
      {'seq': 6, 'kind': 'result', 'body': 'wrong'},
    ]) {
      await t.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: TaskJournal(
              key: UniqueKey(),
              read: (path) async => path == 'tasks'
                  ? {
                      'steps': [],
                      'status': 'running',
                      'evidence': {'goal_event': 6},
                    }
                  : {'entry': entry},
            ),
          ),
        ),
      );
      await t.pumpAndSettle();
      expect(find.text('wrong'), findsNothing);
      expect(find.text('Запись #6 недоступна.'), findsOneWidget);
    }
  });
}
