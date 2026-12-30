import 'dart:convert';
import 'package:file_selector/file_selector.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/wasm.dart';

import 'package:flutter/services.dart';

class Fixture extends CachingAssetBundle {
  @override
  Future<ByteData> load(String key) async {
    if (key == 'assets/outline.wasm' || key == 'assets/commits.wasm') {
      return ByteData.sublistView(
        Uint8List.fromList([0, 97, 115, 109, 1, 0, 0, 0]),
      );
    }
    return rootBundle.load(key);
  }
}

void main() {
  testWidgets('review includes exact byte count and cancel keeps editor', (
    tester,
  ) async {
    await tester.pumpWidget(
      MaterialApp(
        home: DefaultAssetBundle(
          bundle: Fixture(),
          child: const Scaffold(body: WasmPanel()),
        ),
      ),
    );
    await tester.tap(find.text('Заголовки Markdown'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextField), '# й');
    await tester.tap(find.text('Проверить запуск'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Объём в байтах — 4'), findsOneWidget);
    await tester.tap(find.text('Отмена'));
    await tester.pumpAndSettle();
    expect(find.text('# й'), findsOneWidget);
    expect(find.text('В черновик'), findsNothing);
  });

  testWidgets('a file grant is attached to one module and can be removed', (
    tester,
  ) async {
    final bytes = utf8.encode('private');
    await tester.pumpWidget(
      MaterialApp(
        home: DefaultAssetBundle(
          bundle: Fixture(),
          child: Scaffold(
            body: WasmPanel(
              pickText: () async => XFile.fromData(bytes, path: 'draft.md'),
            ),
          ),
        ),
      ),
    );
    Future<void> tap(String label) async {
      await tester.tap(find.text(label).first);
      await tester.pumpAndSettle();
    }

    const load = 'Загрузить текст из файла';
    await tap(load);
    expect(find.text('private'), findsNothing);
    await tap('Заголовки Markdown');
    await tap(load);
    expect(tester.widget<TextField>(find.byType(TextField)).readOnly, isTrue);
    expect(find.text('private'), findsOneWidget);
    await tap('Проверить запуск');
    expect(find.textContaining('копию файла «draft.md»'), findsOneWidget);
    await tap('Отмена');
    await tester.tap(find.byTooltip('Отозвать доступ к копии'));
    await tester.pumpAndSettle();
    expect(find.text('private'), findsNothing);
    expect(tester.widget<TextField>(find.byType(TextField)).readOnly, isFalse);
    await tap(load);
    await tap('Заголовки Markdown');
    expect(find.text('draft.md'), findsNothing);
    expect(find.text('private'), findsNothing);
  });

  testWidgets('Git module loads without automatic command access', (
    tester,
  ) async {
    await tester.pumpWidget(
      MaterialApp(
        home: DefaultAssetBundle(
          bundle: Fixture(),
          child: const Scaffold(body: WasmPanel(projectRoot: 'missing')),
        ),
      ),
    );
    const action = 'Прочитать журнал Git';
    expect(
      tester
          .widget<TextButton>(find.widgetWithText(TextButton, action))
          .onPressed,
      isNull,
    );
    await tester.tap(find.text('Сводка коммитов'));
    await tester.pumpAndSettle();
    expect(find.text('Сводка коммитов'), findsNWidgets(2));
    expect(
      tester
          .widget<TextButton>(find.widgetWithText(TextButton, action))
          .onPressed,
      isNotNull,
    );
    expect(find.text('Прочитать один раз'), findsNothing);
    expect(find.text('Git · последние коммиты'), findsNothing);
  });

  test(
    'each source pins its module, supersedes earlier reviews and revokes before start',
    () async {
      final bytes = Uint8List.fromList([0, 97, 115, 109, 1, 0, 0, 0]);
      for (final kind in AttachmentKind.values) {
        final snapshot = WasmAttachment(bytes, kind, 'name', 'payload');
        final old = snapshot.prepare(bytes, {});
        final current = snapshot.prepare(bytes, {});
        await expectLater(old.run(), throwsStateError);
        expect(
          () => snapshot.prepare(Uint8List.fromList([...bytes, 0]), {}),
          throwsStateError,
        );
        snapshot.revoke();
        await expectLater(current.run(), throwsStateError);
        expect(() => snapshot.prepare(bytes, {}), throwsStateError);
      }
    },
  );
  testWidgets(
    'monitoring requires selection, separate review and explicit transfer',
    (t) async {
      var fetches = 0;
      const report = 'Grafana · база данных доступна\n2026-01-01T10:00:00Z';
      await t.pumpWidget(
        MaterialApp(
          home: DefaultAssetBundle(
            bundle: Fixture(),
            child: Scaffold(
              body: WasmPanel(
                pickReport: (_) async {
                  fetches++;
                  return report;
                },
              ),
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

      final action = find.text('Получить сводку мониторинга');
      await tap(action);
      expect(fetches, 0);
      await tap(find.text('Заголовки Markdown'));
      expect(fetches, 0);
      await tap(action);
      expect(t.widget<TextField>(find.byType(TextField)).readOnly, isTrue);
      expect(find.text(report), findsOneWidget);
      expect(find.text('Однократный запуск WASM'), findsNothing);
      await tap(find.text('Проверить запуск'));
      expect(find.textContaining('только сводку мониторинга'), findsOneWidget);
      expect(find.textContaining(report), findsNWidgets(2));
      await tap(find.text('Отмена'));
      await tap(find.byTooltip('Отозвать доступ к копии'));
      expect(find.text(report), findsNothing);
      expect(fetches, 1);
      await tap(action);
      await tap(find.text('Сводка коммитов'));
      expect(find.text(report), findsNothing);
      expect(find.text('В черновик'), findsNothing);
    },
  );
}
