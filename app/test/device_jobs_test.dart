import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/device_jobs.dart';

void main() {
  testWidgets(
    'A pending job that started meanwhile requires a fresh confirmation',
    (tester) async {
      final stops = <Json>[];
      var phase = 0;
      Future<Json> send(Json cmd) async {
        if (cmd['action'] == 'cancel_controller_job') {
          stops.add(cmd);
          phase++;
          if (phase == 1) throw Exception('changed');
          return {'status': 'cancelled'};
        }
        final first = cmd['after'] == null;
        return {
          'device': 'lost',
          'after': first ? 'cursor' : null,
          'jobs': [
            {
              'id': first ? 'old' : 'task',
              'route': 'home',
              'received_at': 123,
              'status': first
                  ? 'completed'
                  : ['pending', 'running', 'cancelled'][phase],
              'can_cancel': !first && phase != 2,
              if (!first && phase > 0) 'generation': 'run1',
              if (!first && phase == 2) 'active': true,
            },
          ],
        };
      }

      await tester.pumpWidget(
        MaterialApp(home: Scaffold(body: DeviceJobs('lost', send))),
      );
      await tester.pumpAndSettle();
      expect(find.text('Отменить'), findsNothing);
      await tester.tap(find.text('Далее'));
      await tester.pumpAndSettle();
      Future<void> stop(bool confirm) async {
        await tester.tap(find.text('Отменить'));
        await tester.pumpAndSettle();
        await tester.tap(find.text(confirm ? 'Отменить задание' : 'Отмена'));
        await tester.pumpAndSettle();
      }

      await stop(false);
      expect(stops, isEmpty);
      await stop(true);
      expect(find.textContaining('Отмена не подтверждена'), findsOneWidget);
      expect(find.text('home · Выполняется'), findsOneWidget);
      expect(stops, [
        {
          'action': 'cancel_controller_job',
          'device': 'lost',
          'id': 'task',
          'generation': null,
        },
      ]);
      await stop(true);
      expect(stops.last['generation'], 'run1');
      expect(find.text('home · Отменено'), findsOneWidget);
      expect(find.textContaining('Операция ещё не закрыта'), findsOneWidget);
      expect(find.text('Отменить'), findsNothing);
      await tester.tap(find.text('В начало'));
      await tester.pumpAndSettle();
      expect(find.text('home · Завершено'), findsOneWidget);
    },
  );
  testWidgets('Mismatched registration never exposes jobs or cancellation', (
    tester,
  ) async {
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: DeviceJobs(
            'lost',
            (_) async => {
              'device': 'other',
              'jobs': [
                {'id': 'foreign', 'can_cancel': true},
              ],
            },
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.textContaining('Не удалось прочитать задания'), findsOneWidget);
    expect(find.text('Отменить'), findsNothing);
  });
}
