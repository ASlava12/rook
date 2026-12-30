import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/office_panel.dart';

void main() {
  testWidgets('only visible selected cells can reach the draft', (
    tester,
  ) async {
    String? draft;
    await tester.pumpWidget(
      MaterialApp(
        home: Builder(
          builder: (c) => Scaffold(
            body: TextButton(
              onPressed: () async {
                draft = await showDialog<String>(
                  context: c,
                  builder: (_) => OfficePanel(
                    'report.xlsx',
                    reader: () async => const [
                      Excerpt('Costs', 'A1', '42', true),
                      Excerpt('Other', 'B2', 'private', false),
                    ],
                  ),
                );
              },
              child: const Text('open'),
            ),
          ),
        ),
      ),
    );
    Future<void> tap(Finder f) async {
      await tester.tap(f);
      await tester.pumpAndSettle();
    }

    await tap(find.text('open'));
    expect(find.textContaining('сохранённое значение'), findsOneWidget);
    await tap(find.byType(Checkbox).first);
    await tester.enterText(find.byType(TextField), 'private');
    await tester.pumpAndSettle();
    expect(
      tester
          .widget<FilledButton>(find.widgetWithText(FilledButton, 'В черновик'))
          .onPressed,
      isNull,
    );
    await tester.enterText(find.byType(TextField), '');
    await tester.pumpAndSettle();
    await tap(find.text('В черновик'));
    expect(draft, contains('"cached":true'));
    expect(draft, contains('A1'));
    expect(draft, isNot(contains('private')));
  });
  testWidgets('large selection cannot exceed budget', (tester) async {
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: OfficePanel(
            'test.docx',
            reader: () async => [Excerpt('', '1', 'я' * 8300, false)],
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.byType(Checkbox));
    await tester.pumpAndSettle();
    expect(
      tester
          .widget<FilledButton>(find.widgetWithText(FilledButton, 'В черновик'))
          .onPressed,
      isNull,
    );
  });
}
