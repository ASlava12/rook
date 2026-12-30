import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/modules.dart';

void main() {
  test('typed fields and fallback reject malformed input', () {
    final fields = <Json>[
      {'name': 'n', 'kind': 'integer'},
      {'name': 'b', 'kind': 'boolean', 'required': true},
    ];
    expect(formValues(fields, {'b': 'false'}), {'b': false});
    expect(
      () => formValues(fields, {'n': '1.2', 'b': 'true'}),
      throwsFormatException,
    );
    expect(() => formValues(null, {'': '[]'}), throwsFormatException);
    expect(formValues(null, {'': '{"a":[1]}'}), {
      'a': [1],
    });
  });
  test(
    'native bounds use Unicode scalars, numeric ranges and unique choices',
    () {
      final fields = <Json>[
        {
          'name': 'tags',
          'kind': 'array',
          'required': true,
          'choices': ['one', 'two'],
          'minItems': 1,
          'maxItems': 1,
        },
        {'name': 'name', 'kind': 'string', 'maxLength': 1},
        {'name': 'count', 'kind': 'integer', 'minimum': 0, 'maximum': 3},
        {
          'name': 'color',
          'kind': 'string',
          'choices': ['green'],
        },
      ];
      const good = {'tags': '["one"]', 'name': '🌏', 'count': '0'};
      expect(formValues(fields, good), {
        'tags': ['one'],
        'name': '🌏',
        'count': 0,
      });
      for (final bad in [
        {'tags': '[]'},
        {'tags': '["one","one"]'},
        {'tags': '["one","two"]'},
        {'tags': '["unknown"]'},
        {'name': '🌏🌏'},
        {'count': '4'},
        {'count': '-1'},
        {'color': 'yellow'},
      ]) {
        expect(
          () => formValues(fields, {...good, ...bad}),
          throwsFormatException,
        );
      }
    },
  );
  testWidgets(
    'schema choices require explicit input and review before invocation',
    (tester) async {
      const item = {
        'server': 'fixture',
        'tool': 'pick',
        'generation': 1,
        'catalog_generation': 2,
      };
      final messages = <Json>[];
      Future<Json> send(Json req) async {
        messages.add(req);
        return switch (req['action']) {
          'forms' => {
            'items': [item],
          },
          'bind_form' => {
            ...item,
            'app': 'lease',
            'fields': null,
            'controls': [
              {
                'name': 'target',
                'kind': 'string',
                'required': true,
                'choices': ['local', 'remote'],
              },
              {'name': 'preview', 'kind': 'boolean'},
              {
                'name': 'tags',
                'kind': 'array',
                'choices': ['one', 'two'],
              },
            ],
          },
          'prepare' => {
            ...item,
            'app': 'lease',
            'arguments': 'review',
            'nonce': 'nonce',
          },
          'close' || 'confirm' => {},
          _ => throw StateError('unexpected'),
        };
      }

      await tester.pumpWidget(
        MaterialApp(home: Scaffold(body: ModulePanel(send))),
      );
      Future<void> tap(Finder f) async {
        await tester.tap(f);
        await tester.pumpAndSettle();
      }

      await tap(find.text('Загрузить каталог'));
      await tap(find.text('pick'));
      await tap(find.text('Проверить аргументы'));
      expect(messages, hasLength(2));
      await tap(find.byKey(const ValueKey('target')));
      await tap(find.text('local').last);
      await tap(find.byKey(const ValueKey('preview')));
      await tap(find.text('false').last);
      await tap(find.text('one'));
      await tap(find.text('two'));
      await tap(find.text('Пропустить поле'));
      await tap(find.text('two'));
      await tap(find.text('Проверить аргументы'));
      expect(messages.last['arguments'], {
        'target': 'local',
        'preview': false,
        'tags': ['two'],
      });
      await tap(find.text('Отмена'));
      expect(messages[3]['approved'], isFalse);
      expect(messages.last['action'], 'close');
    },
  );
  for (final mode in ['allow', 'decline', 'lost', 'mismatch']) {
    testWidgets('native MCP review $mode', (tester) async {
      final requests = <Json>[];
      const item = {
        'server': 'fixture',
        'tool': 'count',
        'generation': 1,
        'catalog_generation': 2,
      };
      Future<Json> send(Json body) async {
        requests.add(body);
        switch (body['action']) {
          case 'forms':
            return {
              'items': [item],
            };
          case 'bind_form':
            return {
              ...item,
              'app': 'lease',
              'fields': [
                {'name': 'label', 'kind': 'string', 'required': true},
              ],
            };
          case 'prepare':
            return {
              ...item,
              'app': 'lease',
              'tool': mode == 'mismatch' ? 'other' : 'count',
              'arguments': 'redacted',
              'nonce': 'nonce',
            };
          case 'confirm':
            if (mode == 'lost') {
              throw Exception();
            }
            return {
              'content': [
                {'text': '<html>output'},
              ],
              'isError': false,
            };
          case 'close':
            return {'closed': true};
          default:
            throw StateError('unexpected');
        }
      }

      await tester.pumpWidget(
        MaterialApp(home: Scaffold(body: ModulePanel(send))),
      );
      Future<void> tap(String name) async {
        await tester.tap(find.text(name));
        await tester.pumpAndSettle();
      }

      expect(requests, isEmpty);
      await tap('Загрузить каталог');
      await tap('count');
      await tester.enterText(find.byType(TextFormField), 'hello');
      await tap('Проверить аргументы');
      expect(requests[2]['arguments'], {'label': 'hello'});
      if (mode != 'mismatch') {
        expect(requests, hasLength(3));
        expect(find.textContaining('redacted'), findsOneWidget);
        await tap(mode == 'decline' ? 'Отмена' : 'Выполнить');
        expect(requests[3], {
          'action': 'confirm',
          'app': 'lease',
          'nonce': 'nonce',
          'approved': mode != 'decline',
        });
      } else {
        expect(requests, hasLength(4));
      }
      expect(requests.last['action'], 'close');
      expect(
        find.text('В черновик'),
        mode == 'allow' ? findsOneWidget : findsNothing,
      );
      if (mode == 'lost') {
        expect(find.textContaining('Исход неизвестен'), findsOneWidget);
      }
    });
  }
}
