import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/automations.dart';

Future<void> show(WidgetTester t, AutomationCall call) async {
  await t.pumpWidget(
    MaterialApp(home: Scaffold(body: AutomationPanel('/repo', call))),
  );
  await t.pumpAndSettle();
}

Future<void> tap(WidgetTester t, String label) async {
  final item = find.text(label).last;
  await t.ensureVisible(item);
  await t.pumpAndSettle();
  await t.tap(item);
  await t.pumpAndSettle();
}

void main() {
  test('Extra analysis keeps the complete goal outside fixed receipts', () {
    final task = scheduleInstruction('logs', 'a.log', 'Найди причину');
    expect(task, contains('Найди причину'));
    expect(task, isNot(contains('errors_24h')));
  });
  testWidgets('Presets bind permissions and include only the selected input', (
    t,
  ) async {
    final specs = <Json>[];
    await show(t, (route, body, delete) async {
      if (body == null) return [];
      final data = body as Json;
      specs.add(data['spec'] as Json);
      return data;
    });
    for (final item in [
      ('Диагностика и ремонт', 'Сбой очереди, queue.log', 'assist'),
      ('Запуск тестов', 'cargo test', 'assist'),
      ('Обзор PR по файлу изменений', 'change.diff', 'readonly'),
      ('Утренняя сводка журналов', 'app.log', 'readonly'),
      ('Ошибки за сутки по кодам', 'service.log', 'readonly'),
    ]) {
      await tap(t, 'Создать');
      await tap(t, 'Своя задача');
      await tap(t, item.$1);
      expect(
        find.textContaining('Модель может прочитать исходный журнал'),
        item.$2 == 'app.log' ? findsOneWidget : findsNothing,
      );
      expect(find.text('Автономно'), findsNothing);
      await tap(t, 'Проверить');
      expect(find.text('Включить'), findsNothing);
      await t.enterText(find.byType(TextField).first, item.$2);
      await tap(t, 'Проверить');
      await tap(t, 'Включить');
      expect(specs.last['stance'], item.$3);
      expect(specs.last['goal'], contains(item.$2));
    }
    expect(specs[3]['goal'], contains('"summary":"errors_24h"'));
    expect(specs[3].containsKey('local_report'), isFalse);
    expect(specs.last['local_report'], 'errors24h');
    expect(specs.first.containsKey('local_report'), isFalse);
    expect(specs.last['goal'], '/errors_24h "service.log"');
    expect(specs.last['timing'], 'daily 09:00');
  });
  testWidgets(
    'schedule retries reuse ID and preserve safe limits after uncertain admission',
    (t) async {
      final requests = <Json>[];
      await show(t, (route, body, delete) async {
        expect(route, 'tasks');
        if (body == null) return [];
        requests.add(body as Json);
        if (requests.length == 1) throw Exception('lost ACK');
        return body;
      });
      await tap(t, 'Создать');
      await tap(t, 'Проверить');
      expect(requests, isEmpty);
      await t.enterText(find.byType(TextField).first, 'Обзор');
      await tap(t, 'Проверить');
      await tap(t, 'Включить');
      expect(find.text('lost ACK'), findsOneWidget);
      await tap(t, 'Проверить');
      await tap(t, 'Включить');
      expect(requests.length, 2);
      expect(requests.first, requests.last);
      expect(requests.first['spec'], {
        'goal': 'Обзор',
        'workspace': '/repo',
        'timing': 'weekdays 09:00',
        'timezone': 'Europe/Moscow',
        'stance': 'readonly',
        'max_seconds': 1800,
        'max_tokens': 65536,
        'max_iterations': 8,
      });
    },
  );
  testWidgets('schedule history and confirmed controls are project scoped', (
    t,
  ) async {
    final task = <String, dynamic>{
      'id': scheduleId(),
      'history': [
        <String, dynamic>{
          'session': scheduleId(),
          'at': 42,
          'status': 'Completed',
          'reason': 'done',
        },
      ],
      'enabled': true,
      'spec': <String, dynamic>{
        'workspace': '/repo',
        'goal': 'QA',
        'stance': 'readonly',
        'timing': 'every 1h',
        'timezone': 'UTC',
      },
    };
    final controls = <Object?>[];
    await show(t, (route, body, delete) async {
      if (route == 'tasks') {
        return [
          task,
          <String, dynamic>{
            'id': scheduleId(),
            'spec': <String, dynamic>{'workspace': '/other', 'goal': 'private'},
          },
        ];
      }
      if (route.contains('/reports/')) {
        final session = task['history'][0]['session'];
        expect(route, 'tasks/${task["id"]}/reports/$session');
        expect(body, isNull);
        return <String, dynamic>{
          'task': task['id'],
          'session': session,
          'at': 42,
          'reply': 'Снимок готов',
        };
      }
      expect(route, 'tasks/${task["id"]}/control');
      controls.add(body);
      return task;
    });
    expect(find.text('private'), findsNothing);
    await tap(t, 'QA');
    expect(find.text('done'), findsOneWidget);
    final report = find.byTooltip('Открыть отчёт');
    await t.ensureVisible(report);
    await t.pumpAndSettle();
    await t.tap(report);
    await t.pumpAndSettle();
    expect(find.text('Отчёт запуска'), findsOneWidget);
    expect(
      find
          .byType(SelectableText)
          .evaluate()
          .any((e) => (e.widget as SelectableText).data == 'Снимок готов'),
      isTrue,
    );
    await tap(t, 'Закрыть');
    await tap(t, 'Запустить сейчас');
    await tap(t, 'Отмена');
    expect(controls, isEmpty);
    await tap(t, 'Отключить');
    await tap(t, 'Подтвердить');
    expect(controls, ['disable']);
  });
  testWidgets('A report from a different launch stays hidden', (t) async {
    final session = scheduleId();
    final id = scheduleId();
    await show(t, (route, body, delete) async {
      if (route == 'tasks') {
        return [
          <String, dynamic>{
            'id': id,
            'enabled': true,
            'history': <Json>[
              {
                'session': session,
                'status': 'Completed',
                'at': 42,
                'reason': 'done',
              },
            ],
            'spec': <String, dynamic>{
              'workspace': '/repo',
              'goal': 'QA',
              'stance': 'readonly',
              'timing': 'every 1h',
              'timezone': 'UTC',
            },
          },
        ];
      }
      return <String, dynamic>{
        'task': id,
        'session': scheduleId(),
        'at': 42,
        'reply': 'wrong snapshot',
      };
    });
    await tap(t, 'QA');
    final button = find.byTooltip('Открыть отчёт');
    await t.ensureVisible(button);
    await t.pumpAndSettle();
    await t.tap(button);
    await t.pumpAndSettle();
    expect(find.text('Отчёт запуска'), findsNothing);
    expect(
      find.textContaining('Не удалось открыть сохранённый отчёт'),
      findsOneWidget,
    );
  });
  testWidgets('Cancel stays bound to the displayed launch', (t) async {
    final session = scheduleId();
    final row = <String, dynamic>{
      'id': scheduleId(),
      'enabled': true,
      'pending': session,
      'history': <Json>[
        {'session': session, 'status': 'Queued', 'at': 42, 'reason': 'waiting'},
      ],
      'spec': <String, dynamic>{
        'workspace': '/repo',
        'goal': 'QA',
        'stance': 'assist',
        'timing': 'daily 09:00',
        'timezone': 'UTC',
      },
    };
    Object? sent;
    await show(t, (route, body, delete) async {
      if (route == 'tasks') return [row];
      sent = body;
      return row;
    });
    await tap(t, 'QA');
    await tap(t, 'Отменить запуск');
    expect(find.textContaining(session), findsWidgets);
    row['pending'] = scheduleId();
    await tap(t, 'Подтвердить');
    expect(sent, {'cancel_session': session});
  });
  testWidgets(
    'paged events are filtered and cancellation matches the inspected generation',
    (t) async {
      final cursor = scheduleId(),
          event = scheduleId(),
          run = scheduleId(),
          generation = scheduleId();
      Json? cancelled;
      await show(t, (route, body, delete) async {
        if (route == 'tasks') return [];
        final q = body as Json;
        if (route == 'work/$run/control') {
          cancelled = q;
          return {};
        }
        expect(route, 'events');
        if (q['action'] == 'list') {
          final second = q['after'] == cursor;
          return {
            'receipts': [
              <String, dynamic>{
                'id': event,
                'route': second ? 'Review' : 'Hidden',
                'workspace': second ? '/repo' : '/other',
                'state': 'started',
              },
            ],
            'after': second ? null : cursor,
          };
        }
        expect(q, {'action': 'inspect', 'id': event});
        return <String, dynamic>{
          'id': event,
          'workspace': '/repo',
          'task': 'Review job',
          'route': 'Review',
          'run': <String, dynamic>{'id': run, 'generation': generation},
          'work': <String, dynamic>{'status': 'running'},
        };
      });
      await tap(t, 'События');
      expect(find.textContaining('Hidden'), findsNothing);
      await tap(t, 'Далее');
      await tap(t, 'Review · Запущено');
      await tap(t, 'Отменить задачу');
      await tap(t, 'Подтвердить');
      expect(cancelled?['generation'], generation);
      expect(cancelled?['action'], 'cancel');
    },
  );
}
