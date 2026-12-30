import 'dart:async';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/journal.dart';
import 'package:rook_app/recovery.dart';

const root = '01ARZ3NDEKTSV4RRFFQ69G5FAV';
const child = '01ARZ3NDEKTSV4RRFFQ69G5FAW';
const op = '01ARZ3NDEKTSV4RRFFQ69G5FAX';

Json receipt(String owner, {bool running = false, int seq = 4}) => {
  'session': owner,
  'status': running ? 'running' : 'interrupted',
  'unknown': [
    {
      'session': root,
      'id': op,
      'tool': 'run_command',
      'call_seq': seq,
      'arguments': 'python -B effect.py',
    },
  ],
};

Future<void> open(WidgetTester t, RecoveryRequest request) async {
  await t.pumpWidget(
    MaterialApp(
      home: Scaffold(
        body: TaskJournal(
          session: root,
          recovery: request,
          read: (_) async => null,
        ),
      ),
    ),
  );
  await t.pumpAndSettle();
  await t.tap(find.text('Проверка операций'));
  await t.pumpAndSettle();
}

void main() {
  testWidgets(
    'Related owners page from the selected chat and refresh after review',
    (t) async {
      final calls = <String>[];
      var done = false;
      await open(t, (owner, body, after) async {
        calls.add('$owner/${after ?? "-"}');
        if (body != null) {
          done = true;
          return {'acknowledged': body['operation']};
        }
        return {
          'root': root,
          'next': done || after != null ? null : root,
          'owners': done
              ? []
              : after == null
              ? [receipt(root, running: true)]
              : [
                  {...receipt(child, seq: 9), 'workspace': 'worker-dir'},
                ],
        };
      });
      await t.tap(find.text('Следующая страница'));
      await t.pumpAndSettle();
      await t.tap(find.text('run_command · вызов #9'));
      await t.pumpAndSettle();
      expect(find.textContaining('worker-dir'), findsOneWidget);
      await t.enterText(find.byType(TextField), 'Checked output');
      await t.pumpAndSettle();
      await t.tap(find.text('Записать проверку'));
      await t.pumpAndSettle();
      expect(calls, ['$root/-', '$root/$root', '$child/-', '$root/-']);
      expect(
        find.textContaining('В дереве задачи нет операций'),
        findsOneWidget,
      );
    },
  );

  testWidgets('Older services do not imply that the family is clear', (
    t,
  ) async {
    await open(t, (owner, body, after) async => []);
    expect(find.textContaining('обновите службу'), findsOneWidget);
    expect(find.textContaining('В дереве задачи нет операций'), findsNothing);
  });

  testWidgets('Only a deliberate review goes to the owning receipt once', (
    t,
  ) async {
    final writes = <Json>[];
    final owners = <String>[];
    final result = Completer<Json>();
    await open(t, (owner, body, after) async {
      owners.add(owner);
      if (body == null) {
        return [
          receipt(root, running: true, seq: 7),
          if (writes.isEmpty) receipt(child),
        ];
      }
      writes.add(body);
      return result.future;
    });
    await t.tap(find.text('run_command · вызов #7'));
    await t.pumpAndSettle();
    expect(find.byType(TextField), findsNothing);
    await t.tap(find.text('run_command · вызов #4'));
    await t.pumpAndSettle();
    expect(find.text('python -B effect.py'), findsOneWidget);
    final submit = find.widgetWithText(FilledButton, 'Записать проверку');
    for (final value in ['  ', 'я' * 2049]) {
      await t.enterText(find.byType(TextField), value);
      await t.pumpAndSettle();
      expect(t.widget<FilledButton>(submit).onPressed, isNull);
    }
    await t.enterText(find.byType(TextField), 'Проверил файл');
    await t.pumpAndSettle();
    final onPressed = t.widget<FilledButton>(submit).onPressed!;
    onPressed();
    onPressed();
    await t.pump();
    expect(writes, [
      {'operation': op, 'note': 'Проверил файл'},
    ]);
    result.complete({'acknowledged': op});
    await t.pump();
    await t.pumpAndSettle();
    expect(owners, [root, child, root]);
    expect(find.textContaining('Проверка записана'), findsOneWidget);
    expect(find.text('run_command · вызов #4'), findsNothing);
    expect(find.text('run_command · вызов #7'), findsOneWidget);
  });

  for (final lost in [true, false]) {
    testWidgets('Unconfirmed review requires a fresh read (lost=$lost)', (
      t,
    ) async {
      var writes = 0;
      await open(t, (owner, body, after) async {
        if (body == null) return writes == 0 ? [receipt(root)] : [];
        writes++;
        if (lost) throw TimeoutException('lost');
        return {'acknowledged': child};
      });
      await t.tap(find.text('run_command · вызов #4'));
      await t.pumpAndSettle();
      await t.enterText(find.byType(TextField), 'Checked on disk');
      await t.pumpAndSettle();
      await t.tap(find.text('Записать проверку'));
      await t.pumpAndSettle();
      expect(find.textContaining('Сохранение не подтверждено'), findsOneWidget);
      expect(find.text('Записать проверку'), findsNothing);
      await t.tap(find.text('Обновить список'));
      await t.pumpAndSettle();
      expect(find.textContaining('нет операций'), findsOneWidget);
      expect(writes, 1);
    });
  }
}
