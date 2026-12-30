import 'dart:async';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/session_shelf.dart';
import 'package:rook_app/history_search.dart';
import 'package:rook_app/model_picker.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:shared_preferences_platform_interface/in_memory_shared_preferences_async.dart';
import 'package:shared_preferences_platform_interface/shared_preferences_async_platform_interface.dart';

void main() {
  final rows = <Json>[
    {'id': 'a', 'title': 'Первый', 'goal': 'Проверка кода', 'model': 'Qwen'},
    {'id': 'b', 'title': 'Второй', 'model': 'Qwen'},
    {'id': 'c', 'title': 'Третий', 'model': 'Claude'},
  ];
  late SessionShelf shelf;
  setUp(() async {
    SharedPreferencesAsyncPlatform.instance =
        InMemorySharedPreferencesAsync.empty();
    shelf = SessionShelf(SharedPreferencesAsync());
    await shelf.load();
  });

  testWidgets('Compact rail pins, archives, restores and persists only IDs', (
    t,
  ) async {
    await t.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: SizedBox(
            width: 215,
            child: SessionRail(
              shelf: shelf,
              rows: rows,
              current: 'a',
              open: (_) {},
              changed: () {},
            ),
          ),
        ),
      ),
    );
    Future<void> choose(String id, String label) async {
      await t.tap(
        find.descendant(
          of: find.byKey(ValueKey(id)),
          matching: find.byIcon(Icons.more_horiz),
        ),
      );
      await t.pumpAndSettle();
      await t.tap(find.text(label));
      await t.pumpAndSettle();
    }

    await choose('b', 'Закрепить');
    expect(
      t.getTopLeft(find.text('Второй')).dy,
      lessThan(t.getTopLeft(find.text('Первый')).dy),
    );
    await choose('c', 'В архив');
    expect(find.text('Третий'), findsNothing);
    final copy = SessionShelf(SharedPreferencesAsync());
    await copy.load();
    expect(copy.find(rows, '').map((r) => r['id']), ['b', 'a', 'c']);
    expect(copy.find(rows, 'qWeN кода').single['id'], 'a');
    expect(await copy.prefs.getStringList(SessionShelf.key), ['p:b', 'a:c']);
    await t.tap(find.byTooltip('Открыть архив'));
    await t.pumpAndSettle();
    expect(find.text('Второй'), findsNothing);
    await choose('c', 'Вернуть из архива');
    expect(find.text('Архив пуст'), findsOneWidget);
    expect(shelf.archived, isEmpty);
    await t.tap(find.byTooltip('К чатам'));
    await t.pumpAndSettle();
    await t.enterText(find.byType(TextField), 'claude');
    await t.pumpAndSettle();
    expect(find.text('Третий'), findsOneWidget);
    expect(find.text('Второй'), findsNothing);
  });
  testWidgets('Keyboard selection can open archived sessions in the project', (
    t,
  ) async {
    await shelf.update('b', 'archive');
    String? selected;
    await t.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Builder(
            builder: (c) => TextButton(
              onPressed: () async {
                selected = await showDialog<String>(
                  context: c,
                  builder: (_) => SessionPicker(shelf, rows),
                );
              },
              child: const Text('pick'),
            ),
          ),
        ),
      ),
    );
    await t.tap(find.text('pick'));
    await t.pumpAndSettle();
    await t.enterText(find.byType(TextField), 'qwen');
    await t.pumpAndSettle();
    await t.sendKeyEvent(LogicalKeyboardKey.arrowDown);
    await t.pumpAndSettle();
    await t.testTextInput.receiveAction(TextInputAction.done);
    await t.pumpAndSettle();
    expect(selected, 'b');
  });
  testWidgets(
    'Search keeps the cursor, retries and opens the matching byte offset',
    (t) async {
      final calls = <String>[];
      final delayed = Completer<Json>();
      var fail = true;
      await t.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: HistorySearch((route) async {
              calls.add(route);
              if (route == 'history/8?offset=420') {
                return {
                  'entry': {'seq': 8, 'body': 'from byte 420'},
                };
              }
              final p = Uri.parse(route).queryParameters;
              if (p['q'] == 'old') return delayed.future;
              expect(p['q'], 'a & б');
              if (!p.containsKey('seq')) {
                return {
                  'hits': [],
                  'scanned_events': 3,
                  'next': {'seq': 4, 'offset': 10, 'through': 11},
                };
              }
              expect(p['through'], '11');
              expect(p['seq'], '4');
              expect(p['offset'], '10');
              if (fail) {
                fail = false;
                throw Exception('offline');
              }
              return {
                'hits': [
                  {'seq': 8, 'kind': 'user', 'offset': 420, 'snippet': 'found'},
                ],
                'scanned_events': 4,
              };
            }),
          ),
        ),
      );
      for (final q in ['old', 'a & б']) {
        await t.enterText(find.byType(TextField), q);
        await t.pump();
        await t.tap(find.byTooltip('Найти'));
        await t.pump();
      }
      delayed.complete({
        'hits': [
          {'seq': 1, 'offset': 0, 'snippet': 'stale'},
        ],
        'scanned_events': 1,
      });
      await t.pumpAndSettle();
      expect(find.text('stale'), findsNothing);
      await t.tap(find.text('Повторить загрузку'));
      await t.pumpAndSettle();
      expect(calls[2], calls[3]);
      await t.tap(find.text('found'));
      await t.pumpAndSettle();
      expect(find.text('from byte 420'), findsOneWidget);
    },
  );

  testWidgets(
    'Switching an existing chat preserves its revision and uses offered efforts',
    (t) async {
      Json? result;
      await t.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: Builder(
              builder: (c) => TextButton(
                onPressed: () async {
                  result = await showDialog<Json>(
                    context: c,
                    builder: (_) => const ModelPicker(
                      {
                        'models': ['local', 'remote'],
                        'model': 'local',
                        'effort': 'high',
                        'efforts': ['low', 'high'],
                      },
                      {
                        'selected': 'remote',
                        'revision': 7,
                        'pending': true,
                        'selected_effort': 'low',
                      },
                    ),
                  );
                },
                child: const Text('configure'),
              ),
            ),
          ),
        ),
      );
      await t.tap(find.text('configure'));
      await t.pumpAndSettle();
      expect(
        t.widget<ChoiceChip>(find.widgetWithText(ChoiceChip, 'low')).selected,
        true,
      );
      expect(find.text('medium'), findsNothing);
      await t.tap(find.text('remote').last);
      await t.pumpAndSettle();
      await t.tap(find.text('local').last);
      await t.pumpAndSettle();
      await t.tap(find.text('high'));
      await t.pumpAndSettle();
      await t.tap(find.text('Для следующего запроса'));
      await t.pumpAndSettle();
      expect(result?['expected_revision'], 7);
      expect(result?['model'], 'local');
      expect(result?['effort'], 'high');
      expect(result?['id'], matches(RegExp(r'^[a-f0-9]{32}$')));
    },
  );
  testWidgets('Many sessions stay lazy when filtering and pinning', (t) async {
    final many = List.generate(
      3000,
      (i) => <String, dynamic>{'title': 'chat $i', 'id': 'i$i'},
    );
    await shelf.update('i2891', 'pin');
    await t.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: SizedBox(
            width: 215,
            child: SessionRail(
              shelf: shelf,
              rows: many,
              current: 'i0',
              open: (_) {},
              changed: () {},
            ),
          ),
        ),
      ),
    );
    expect(find.text('chat 2891'), findsOneWidget);
    expect(find.byIcon(Icons.more_horiz).evaluate().length, lessThan(40));
    await t.enterText(find.byType(TextField), 'chat 2999');
    await t.pumpAndSettle();
    expect(
      find.descendant(
        of: find.byKey(const ValueKey('i2999')),
        matching: find.text('chat 2999'),
      ),
      findsOneWidget,
    );
    expect(find.byIcon(Icons.more_horiz), findsOneWidget);
  });
}
