import 'dart:convert';
import 'dart:io';
import 'package:file_selector/file_selector.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/wasm.dart';
import 'package:rook_app/wasm_form.dart';

const header = [0, 97, 115, 109, 1, 0, 0, 0];
List<int> size(int n) => n < 128 ? [n] : [128 | (n & 127), ...size(n >> 7)];
List<int> section(Object data, {String name = 'rook.form.v1'}) {
  final body = [
    ...size(name.length),
    ...ascii.encode(name),
    ...utf8.encode(jsonEncode(data)),
  ];
  return [0, ...size(body.length), ...body];
}

void main() {
  test('bounded section framing, unique names, controls only', () {
    const f = {'name': 'mode', 'kind': 'string'};
    final form = section([f]);
    List? parse(List<int> data) =>
        wasmFields(Uint8List.fromList([...header, ...data]));
    expect(parse([]), isNull);
    expect(parse(form), [f]);
    for (final data in [
      [0, 127],
      [0, 0],
      [1, 128],
      [0, 1, 20],
      [0, 128, 128, 128, 128, 128, 1],
      [...form, ...form],
      section([f], name: 'rook.form.v2'),
      section([f, f]),
      section([
        {...f, 'default': 'yes'},
      ]),
      section([
        {...f, 'command': 'git'},
      ]),
      section([
        {...f, 'kind': 'file'},
      ]),
      section([
        {
          ...f,
          'choices': ['a', 'a'],
        },
      ]),
      section([
        {
          ...f,
          'choices': ['a\u202eb'],
        },
      ]),
      section([
        {
          ...f,
          'choices': ['https://example.org'],
        },
      ]),
      section([
        {...f, 'minLength': 10, 'maxLength': 2},
      ]),
      section([
        {...f, 'minLength': -1},
      ]),
      section([
        {...f, 'kind': 'array'},
      ]),
      section(['a' * 16384]),
      section(List.generate(33, (n) => {...f, 'name': 'field$n'})),
    ]) {
      expect(() => parse(data), throwsFormatException);
    }
  });
  testWidgets(
    'a custom WASM can declare controls but cannot execute on file selection',
    (t) async {
      final bytes = File('assets/lines.wasm').readAsBytesSync();
      await t.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: WasmPanel(
              pickModule: () async =>
                  XFile.fromData(bytes, path: 'custom.wasm'),
            ),
          ),
        ),
      );
      Future<void> tap(Finder f) async {
        await t.ensureVisible(f);
        await t.pumpAndSettle();
        await t.tap(f);
        await t.pumpAndSettle();
      }

      await tap(find.text('Открыть .wasm'));
      expect(find.text('custom.wasm'), findsOneWidget);
      expect(find.text('Однократный запуск WASM'), findsNothing);
      await t.enterText(find.byType(TextFormField), '2');
      await tap(find.byKey(const ValueKey('side')));
      await tap(find.text('last').last);
      await tap(find.text('Проверить запуск'));
      expect(find.textContaining('{"lines":2,"side":"last"}'), findsOneWidget);
      await tap(find.text('Отмена'));
      await tap(find.text('Открыть .wasm'));
      expect(
        t.widget<TextFormField>(find.byType(TextFormField)).initialValue,
        '',
      );
      expect(find.text('Не выбрано'), findsOneWidget);
      expect(find.text('В черновик'), findsNothing);
    },
  );
}
