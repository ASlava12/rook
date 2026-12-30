import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/inventory_panel.dart';
import 'package:rook_app/module_monitor.dart';

void main() {
  final invalid = throwsA(isA<MonitorError>());
  test('one HTTPS deployment table for one namespace', () async {
    for (final name in [
      '',
      '..',
      '--',
      'a/other',
      'Abc',
      'bad?',
      '-app',
      'app-',
      'a' * 64,
    ]) {
      expect(() => KubernetesGrant('https://cluster', name), invalid);
    }
    for (final server in [
      'http://127.0.0.1',
      'https://server/prefix',
      'https://x@y',
      'https://host?key=value',
    ]) {
      expect(() => KubernetesGrant(server, 'test'), invalid);
    }
    KubernetesGrant grant() =>
        KubernetesGrant('https://cluster:6443', 'my-test');
    expect(
      grant().uri.toString(),
      'https://cluster:6443/apis/apps/v1/namespaces/my-test/deployments?includeObject=None&limit=200',
    );
    await expectLater(
      grant().read(approve: (_) async => fail('no token')),
      invalid,
    );
    final stopped = grant();
    await expectLater(
      stopped.read(
        approve: (_) async => true,
        authorize: (_) async {
          stopped.revoke();
          return 'test';
        },
      ),
      throwsStateError,
    );
  });
  test(
    'only counters and names reach the selection, never an incomplete table',
    () {
      Map table(List rows) => {
        'apiVersion': 'meta.k8s.io/v1',
        'kind': 'Table',
        'metadata': {},
        'columnDefinitions': [
          for (final n in [
            'Ready',
            'Name',
            'Available',
            'Up-to-date',
            'Images',
          ])
            {'name': n},
        ],
        'rows': [
          for (final r in rows)
            {
              'cells': r,
              'object': {'token': 'secret'},
            },
        ],
      };
      final good = ['2/2', 'ok.example', 2, 2, 'private'];
      final parse = KubernetesGrant.parseTable;
      final result = parse(
        table([
          good,
          ['1/2', 'slow', 1, 1, 'private'],
          ['0/0', 'off', 0, 0, 'private'],
        ]),
      );
      expect(result.where((e) => e.attention).single.name, 'slow');
      expect(result.last.detail, 'Актуально 2 · доступно 2');
      for (final invalidTable in [
        {
          ...table([]),
          'metadata': {'continue': 'page2'},
        },
        table([good, good]),
        table([
          ['1/1', 'a', -1, 1, ''],
        ]),
        table([
          ['1/1', 'x/other', 1, 1, ''],
        ]),
        table([
          ['hello'],
        ]),
        {'kind': 'DeploymentList'},
      ]) {
        expect(() => parse(invalidTable), invalid);
      }
    },
  );
  testWidgets(
    'Kubernetes approval shows exact scope before asking for a token',
    (tester) async {
      await tester.pumpWidget(
        const MaterialApp(home: Scaffold(body: InventoryPanel())),
      );
      Future<void> tap(String s) async {
        await tester.tap(find.text(s));
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 400));
      }

      await tap('Kubernetes');
      await tester.enterText(find.byType(TextField).first, 'team');
      await tester.enterText(
        find.byType(TextField).last,
        'https://api.example.org',
      );
      await tap('Прочитать');
      expect(
        find.textContaining(
          'GET https://api.example.org/apis/apps/v1/namespaces/team/deployments',
        ),
        findsOneWidget,
      );
      expect(find.text('Bearer-токен Kubernetes'), findsNothing);
      await tap('Прочитать');
      expect(
        find.textContaining('Получатель\nhttps://api.example.org'),
        findsOneWidget,
      );
      await tap('Отмена');
      await tester.pumpAndSettle();
      expect(find.text('В черновик'), findsNothing);
    },
  );
}
