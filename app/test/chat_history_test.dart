import 'dart:async';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/chat_history.dart';
import 'package:rook_app/common.dart';

Json row(
  int id,
  String body, {
  String kind = 'user',
  bool internal = false,
  bool truncated = false,
}) => {
  'seq': id,
  'kind': kind,
  'body': body,
  'internal': internal,
  'truncated': truncated,
};

void main() {
  test(
    'Skips internal pages in bounded batches and retries the failed cursor',
    () async {
      int calls = 0;
      final history = ChatHistory((route) async {
        if (++calls <= 4) {
          return {
            'items': [row(10 - calls, 'hidden', internal: true)],
            'previous': 10 - calls,
          };
        }
        expect(route, 'history?before=6');
        if (calls == 5) throw Exception('offline');
        return {
          'items': [
            row(0, 'first'),
            row(1, 'tool data', kind: 'tool'),
            row(2, 'reply', kind: 'assistant'),
          ],
        };
      });
      await history.older();
      expect(calls, 4);
      expect(history.saved, isEmpty);
      await history.older();
      expect(history.failure, 'offline');
      await history.older();
      expect(history.failure, isNull);
      expect(history.more, isFalse);
      expect(history.saved.map((e) => e.body), ['reply', 'first']);
    },
  );

  test('No overlapping requests and no cursor loop', () async {
    final pending = Completer<Json>();
    int count = 0;
    final history = ChatHistory((route) async {
      count++;
      return pending.future;
    });
    expect(history.hasSnapshot, isFalse);
    final first = history.older();
    await history.older();
    expect(count, 1);
    pending.complete({
      'items': [row(2, 'once')],
      'previous': 2,
    });
    await first;
    expect(history.hasSnapshot, isTrue);
    await history.older();
    expect(history.failure, isNotNull);
    expect(history.saved.length, 1);
  });

  testWidgets('Reading earlier messages keeps existing text in place', (
    t,
  ) async {
    final sc = ScrollController();
    addTearDown(sc.dispose);
    final history = ChatHistory(
      (route) async => route == 'history'
          ? {
              'items': [for (var i = 10; i < 24; i++) row(i, 'message $i')],
              'previous': 10,
            }
          : {
              'items': [for (var i = 0; i < 10; i++) row(i, 'message $i')],
            },
    );
    await history.older();
    await t.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ChatFeed(
            history: history,
            live: const [ChatLine(true, 'live')],
            current: 'stream',
            scroll: sc,
          ),
        ),
      ),
    );
    expect(
      t.getTopLeft(find.text('stream')).dy,
      greaterThan(t.getTopLeft(find.text('live')).dy),
    );
    final more = find.text('Показать более ранние сообщения');
    await t.scrollUntilVisible(
      more,
      200,
      scrollable: find.byType(Scrollable).first,
    );
    await t.pumpAndSettle();
    final y = t.getTopLeft(find.text('message 10')).dy;
    await t.tap(more);
    await t.pumpAndSettle();
    expect(t.getTopLeft(find.text('message 10')).dy, closeTo(y, 1));
    expect(find.text('message 9'), findsOneWidget);
    expect(history.saved.length, 24);
  });

  testWidgets('Expand a preview without displaying internal events', (t) async {
    final sc = ScrollController();
    addTearDown(sc.dispose);
    final history = ChatHistory(
      (route) async => switch (route) {
        'history' => {
          'items': [row(1, 'preview', truncated: true)],
        },
        'history/1?offset=0' => {
          'entry': row(1, 'full first page'),
          'next_offset': 15,
        },
        'history/1?offset=15' => {'entry': row(1, 'hidden', internal: true)},
        _ => throw Exception(route),
      },
    );
    await history.older();
    await t.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ChatFeed(
            history: history,
            live: const [],
            current: '',
            scroll: sc,
          ),
        ),
      ),
    );
    await t.tap(find.text('Открыть полностью'));
    await t.pumpAndSettle();
    expect(find.text('full first page'), findsOneWidget);
    await t.tap(find.text('Далее'));
    await t.pumpAndSettle();
    expect(find.text('hidden'), findsNothing);
    expect(find.text('Запись #1 недоступна.'), findsOneWidget);
  });
}
