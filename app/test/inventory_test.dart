import 'dart:async';
import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/inventory_panel.dart';
import 'package:rook_app/module_command.dart';

void main() {
  test('inventory runs only fixed WSL queries', () {
    for (final bad in ['--exec', 'Ubuntu & other', 'a/b', 'a;b', 'a\nb', '']) {
      expect(
        () => InventoryGrant(Inventory.docker, bad).arguments(),
        throwsFormatException,
      );
    }
    for (final service in Inventory.values) {
      final args = InventoryGrant(service, 'Ubuntu-24.04').arguments();
      expect(args.take(5), [
        '--distribution',
        'Ubuntu-24.04',
        '--cd',
        '/',
        '--exec',
      ]);
      expect(args, contains('/usr/bin/timeout'));
      expect(args, contains(service.command.first));
      expect(args, isNot(contains('sh')));
    }
  });
  test('Docker keeps states but discards free form text', () {
    final rows = Inventory.docker.parse(
      'ok|running|Up 10 minutes (healthy)\nwarn|running|Up (unhealthy)\nstop|exited|Exited (0) note\nbad|exited|Exited (137) private\n',
    );
    expect(rows.where((r) => r.attention).map((r) => r.name), ['bad', 'warn']);
    expect(rows.first.detail, 'exit 137');
    expect(rows.last.detail, 'exit 0');
    expect(
      () => Inventory.docker.parse('x|running|a\nx|dead|b'),
      throwsFormatException,
    );
    expect(
      () => Inventory.docker.parse('x|unexpected|value'),
      throwsFormatException,
    );
  });
  test('systemd omits descriptions and flags restart loops', () {
    final rows = Inventory.systemd.parse(
      jsonEncode([
        for (final state in ['failed', 'active', 'activating'])
          {
            'unit': '$state.service',
            'load': 'loaded',
            'active': state,
            'sub': state == 'activating' ? 'auto-restart' : 'exited',
            'description': 'secret',
          },
      ]),
    );
    expect(rows.where((r) => r.attention), hasLength(2));
    expect(rows.last.name, 'active.service');
    expect(rows.last.detail, 'exited');
    expect(() => Inventory.systemd.parse('{}'), throwsFormatException);
  });
  testWidgets('a hidden selection is not sent to draft', (tester) async {
    String? draft;
    await tester.pumpWidget(
      MaterialApp(
        home: Builder(
          builder: (ctx) => Scaffold(
            body: TextButton(
              onPressed: () async {
                draft = await showDialog<String>(
                  context: ctx,
                  builder: (_) => InventoryPanel(
                    reader: (grant, _) async => grant.service.parse(
                      'broken|dead|x\nnormal|running|private',
                    ),
                  ),
                );
              },
              child: const Text('open'),
            ),
          ),
        ),
      ),
    );
    Future<void> tap(String text) async {
      await tester.tap(find.text(text));
      await tester.pumpAndSettle();
    }

    await tap('open');
    await tap('Прочитать');
    await tap('normal');
    await tap('Требуют внимания · 1');
    expect(find.text('normal'), findsNothing);
    expect(
      tester
          .widget<FilledButton>(find.widgetWithText(FilledButton, 'В черновик'))
          .onPressed,
      isNull,
    );
    await tap('Снять выбор');
    await tap('broken');
    await tap('В черновик');
    expect(draft, contains('broken'));
    expect(draft, isNot(contains('normal')));
  });
  testWidgets('revoked response cannot replace a new inventory', (
    tester,
  ) async {
    final old = Completer<List<ServiceRow>>();
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: InventoryPanel(
            reader: (grant, _) => grant.service == Inventory.docker
                ? old.future
                : Future.value(const [
                    ServiceRow('ok.service', 'active', 'running', false),
                  ]),
          ),
        ),
      ),
    );
    Future<void> tap(String text) async {
      await tester.tap(find.text(text));
      await tester.pumpAndSettle();
    }

    await tap('Прочитать');
    await tap('Отозвать');
    await tap('systemd');
    await tap('Прочитать');
    old.complete(const [ServiceRow('old', 'running', '', false)]);
    await tester.pumpAndSettle();
    expect(find.text('ok.service'), findsOneWidget);
    expect(find.text('old'), findsNothing);
  });
}
