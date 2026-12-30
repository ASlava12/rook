import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/model_picker.dart';

void main() {
  testWidgets(
    'allocation is visible without automatic recall or duplicate prompt schemas',
    (tester) async {
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: ContextUsage(
              50,
              100,
              load: () async => {
                'live_tokens': 401,
                'last_request': {
                  'catalog': {
                    'delivery': 'prompt',
                    'used_tokens': 17350,
                    'allocation': {
                      'window': 32000,
                      'reserve_output': 6000,
                      'instructions': 2000,
                      'schemas': 2100,
                      'task': 3000,
                      'overhead': 250,
                      'memory': 0,
                      'results': 8500,
                      'history': 1500,
                      'targets': {
                        'memory': 0,
                        'history': 4662,
                        'results': 13988,
                      },
                    },
                  },
                },
              },
            ),
          ),
        ),
      );
      await tester.tap(find.text('50%'));
      await tester.pumpAndSettle();
      for (final value in [
        '17350',
        '2100',
        '8500',
        '13988',
        '4662',
        'Код и результаты',
        'Ориентир',
      ]) {
        expect(find.text(value), findsOneWidget);
      }
      expect(find.textContaining('нет разбивки'), findsNothing);
      expect(find.textContaining('входят в сообщения'), findsNothing);
      await tester.tap(find.text('Закрыть'));
      await tester.pumpAndSettle();
    },
  );

  testWidgets('a saved request is separate from the live meter', (
    tester,
  ) async {
    var calls = 0;
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ContextUsage(
            50,
            100,
            load: () async {
              calls++;
              return {
                'live_tokens': 402,
                'last_request': {
                  'catalog': {
                    'used_tokens': 3050,
                    'delivery': 'native',
                    'recall_budget': {
                      'window': 32000,
                      'reserve_output': 6000,
                      'threshold': 19500,
                      'messages': 2600,
                      'native_schemas': 200,
                      'overhead': 100,
                      'allowance': 500,
                      'included': 150,
                    },
                  },
                },
              };
            },
          ),
        ),
      ),
    );
    expect(calls, 0);
    await tester.tap(find.text('50%'));
    await tester.pumpAndSettle();
    expect(calls, 1);
    for (final value in ['402', '3050', '6000', '19500', '200', '150']) {
      expect(find.text(value), findsOneWidget);
    }
    expect(
      tester
          .widget<LinearProgressIndicator>(find.byType(LinearProgressIndicator))
          .value,
      .3,
    );
    await tester.tap(find.text('Закрыть'));
    await tester.pumpAndSettle();
    expect(find.text('50%'), findsOneWidget);
    expect(calls, 1);
  });

  testWidgets(
    'older sessions and prompted tools do not invent schema charges',
    (tester) async {
      var legacy = true;
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: ContextUsage(
              0,
              0,
              load: () async => {
                'live_tokens': 14,
                'last_request': {
                  'catalog': {
                    'delivery': 'prompt',
                    'used_tokens': 210,
                    if (!legacy)
                      'recall_budget': {
                        'allowance': 0,
                        'included': 0,
                        'native_schemas': 0,
                      },
                  },
                },
              },
            ),
          ),
        ),
      );
      await tester.tap(find.byIcon(Icons.donut_small_outlined));
      await tester.pumpAndSettle();
      expect(find.textContaining('нет разбивки'), findsOneWidget);
      await tester.tap(find.text('Закрыть'));
      await tester.pumpAndSettle();
      legacy = false;
      await tester.tap(find.byIcon(Icons.donut_small_outlined));
      await tester.pumpAndSettle();
      expect(find.textContaining('входят в сообщения'), findsOneWidget);
      expect(find.byType(LinearProgressIndicator), findsNothing);
    },
  );
}
