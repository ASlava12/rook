import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/telegram_panel.dart';

void main() {
  late Json item;
  late List<Json> decisions;
  late bool loseReply;
  setUp(() {
    item = {
      'chat': 12,
      'topic': 5,
      'session': 'mine',
      'attempts': 1,
      'id': 'out',
      'text': 'hello',
      'state': 'uncertain',
    };
    decisions = [];
    loseReply = false;
  });
  Future<Json> send(Json req) async {
    switch (req['action']) {
      case 'status':
        return {'enabled': true, 'adapter_error': 'hidden'};
      case 'routes':
        return {
          'routes': req['after'] == null
              ? [
                  {'session': 'other', 'chat': 99},
                ]
              : [item],
          'after': req['after'] == null ? 'cursor' : null,
        };
      case 'outbox':
        return {
          'outbox': [item],
        };
      case 'inspect':
        return {...item};
      case 'inputs':
        return {
          'inputs': [
            {'update': 42, 'session': 'mine'},
          ],
        };
      case 'input':
        return {'update': 42, 'session': 'other', 'text': 'secret'};
      default:
        decisions.add(req);
        if (loseReply) throw Exception('lost');
        item['state'] = req['action'] == 'retry' ? 'pending' : 'discarded';
        return item;
    }
  }

  Future<void> tap(WidgetTester t, String label) async {
    await t.tap(find.text(label).last);
    await t.pumpAndSettle();
  }

  Future<void> start(WidgetTester t) async {
    await t.pumpWidget(MaterialApp(home: TelegramPanel(send, {'mine'})));
    await t.pumpAndSettle();
    expect(find.textContaining('hidden'), findsNothing);
    expect(find.textContaining('99'), findsNothing);
  }

  testWidgets('pages and detail stay in project', (t) async {
    await start(t);
    await tap(t, 'Далее');
    expect(find.text('Чат 12 · тема 5'), findsOneWidget);
    await tap(t, 'Назад');
    await tap(t, 'Входящие');
    await tap(t, 'Обновление №42');
    expect(find.textContaining('недоступна'), findsOneWidget);
    expect(find.text('secret'), findsNothing);
  });
  for (final mode in ['retry', 'discard', 'cancel', 'stale', 'lost']) {
    testWidgets('review delivery $mode', (t) async {
      await start(t);
      await tap(t, 'Исходящие');
      await tap(t, 'Чат 12 · тема 5');
      final label = mode == 'discard' || mode == 'cancel'
          ? 'Снять с отправки'
          : 'Повторить отправку';
      await tap(t, label);
      await t.enterText(find.byType(TextField), 'checked');
      await tap(t, 'Далее');
      if (mode == 'stale') {
        item['attempts'] = 2;
      }
      loseReply = mode == 'lost';
      await tap(t, mode == 'cancel' ? 'Отмена' : label);
      if (mode == 'stale' || mode == 'cancel') {
        expect(decisions, isEmpty);
        return;
      }
      expect(decisions.single, {
        'action': mode == 'discard' ? 'discard' : 'retry',
        'id': 'out',
        'attempts': 1,
        'note': 'checked',
      });
      if (loseReply) {
        expect(find.textContaining('неизвестен'), findsOneWidget);
      }
    });
  }
}
