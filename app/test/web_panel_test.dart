import 'dart:async';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/web_page.dart';
import 'package:rook_app/web_panel.dart';

void main() {
  test('links and excerpts are scoped', () {
    for (final value in [
      'https://x@y',
      'https://server:0',
      'http://example.org',
      'https://host\\other',
      'file:///c:/user',
      'javascript:alert(1)',
      'https://one\n.example',
    ]) {
      expect(() => pageAddress(value), throwsFormatException, reason: value);
    }
    final uri = pageAddress('https://example.org/path/page?secret=yes#h');
    expect(followLink(uri, '../next')!.path, '/next');
    for (final link in [
      'javascript:1',
      '//x@y',
      '#top',
      'http://127.0.0.1',
      'data:text/html,test',
    ]) {
      expect(followLink(uri, link), isNull, reason: link);
    }
    final page = WebPage(uri, [
      const PageBlock('one'),
      const PageBlock('two'),
      PageBlock('я' * 7000),
    ]);
    expect(page.draft({1, 0}), contains('["one","two"]'));
    expect(page.draft({1}), isNot(contains('secret')));
    expect(() => page.draft({2}), throwsFormatException);
  });
  testWidgets(
    'review each link, cached navigation and only visible selections',
    (t) async {
      var loads = 0;
      String? draft;
      await t.pumpWidget(
        MaterialApp(
          home: Builder(
            builder: (ctx) => Scaffold(
              body: TextButton(
                onPressed: () async {
                  draft = await showDialog<String>(
                    context: ctx,
                    builder: (_) => WebPanel(
                      load: (g, approve) async {
                        if (!await approve(g.url)) {
                          throw StateError('cancel');
                        }
                        loads++;
                        return WebPage(g.url, [
                          PageBlock(g.url.path),
                          PageBlock('next', link: g.url.resolve('/two')),
                        ]);
                      },
                    ),
                  );
                },
                child: const Text('Open'),
              ),
            ),
          ),
        ),
      );
      Future<void> tap(Finder f) async {
        await t.tap(f);
        await t.pump();
        await t.pump(const Duration(milliseconds: 450));
        await t.pump();
      }

      await tap(find.text('Open'));
      await t.enterText(
        find.byType(TextField),
        'https://site.test/one?private=1',
      );
      await tap(find.byTooltip('Прочитать'));
      await tap(find.text('Загрузить'));
      expect(loads, 1);
      await tap(find.byIcon(Icons.link));
      expect(find.textContaining('https://site.test/two'), findsOneWidget);
      await tap(find.text('Загрузить'));
      await tap(find.byTooltip('Назад'));
      await tap(find.byTooltip('Вперёд'));
      await tap(find.byTooltip('Назад'));
      expect(loads, 2);
      await tap(find.byType(Checkbox).first);
      await t.enterText(find.byType(TextField).last, 'next');
      await t.pumpAndSettle();
      expect(
        t
            .widget<FilledButton>(
              find.widgetWithText(FilledButton, 'В черновик'),
            )
            .onPressed,
        isNull,
      );
      await t.enterText(find.byType(TextField).last, '');
      await t.pumpAndSettle();
      await tap(find.text('В черновик'));
      expect(draft, isNull);
      await tap(find.text('Добавить'));
      expect(draft, contains('/one'));
      expect(draft, isNot(contains('private')));
      expect(draft, isNot(contains('next')));
    },
  );
  testWidgets('a cancelled load cannot replace a newer page', (t) async {
    final old = Completer<WebPage>();
    await t.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: WebPanel(
            load: (job, _) async => job.url.path == '/old'
                ? old.future
                : WebPage(job.url, [const PageBlock('current')]),
          ),
        ),
      ),
    );
    final address = find.byType(TextField).first;
    await t.enterText(address, 'https://site.test/old');
    await t.tap(find.byTooltip('Прочитать'));
    await t.pump();
    await t.tap(find.byTooltip('Остановить'));
    await t.pumpAndSettle();
    await t.enterText(address, 'https://site.test/new');
    await t.tap(find.byTooltip('Прочитать'));
    await t.pumpAndSettle();
    old.complete(
      WebPage(Uri.parse('https://site.test/old'), [const PageBlock('stale')]),
    );
    await t.pumpAndSettle();
    expect(find.text('current'), findsOneWidget);
    expect(find.text('stale'), findsNothing);
  });
}
