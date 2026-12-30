import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/module_monitor.dart';
import 'package:rook_app/monitor_panel.dart';

void main() {
  const prom = MonitorService.prometheus;
  final invalid = throwsA(isA<MonitorError>());
  test('only an exact server origin with a fixed query', () {
    for (final origin in [
      'http://localhost',
      'http://192.168.1.1',
      'http://127.0.0.1.evil.invalid',
      'https://user:pass@example.org',
      'https://example.org/a',
      'https://example.org#x',
      'https://example.org:0',
      'https://example.org:65536',
      'https://example.org?token=x',
      'https://host%2fevil',
      'https://host\\@example.org',
    ]) {
      expect(() => prom.endpoint(origin), invalid, reason: origin);
    }
    expect(prom.endpoint('http://[::1]:9090').host, '::1');
    expect(prom.endpoint('https://metrics.example.org/').queryParameters, {
      'query': MonitorService.expression,
    });
  });
  test(
    'no secret callback for HTTP, refusal or revoked network grant',
    () async {
      Future<String?> deny(Uri uri) async => fail('token requested');
      final local = MonitorGrant(prom, 'http://127.0.0.1');
      await expectLater(
        local.read(approve: (_) async => true, authorize: deny),
        invalid,
      );
      final declined = MonitorGrant(prom, 'https://metrics.example.org');
      await expectLater(
        declined.read(approve: (_) async => false, authorize: deny),
        throwsStateError,
      );
      final revoked = MonitorGrant(prom, 'https://metrics.example.org');
      await expectLater(
        revoked.read(
          approve: (_) async {
            revoked.revoke();
            return true;
          },
          authorize: deny,
        ),
        throwsStateError,
      );
      final cancelled = MonitorGrant(prom, 'https://metrics.example.org');
      await expectLater(
        cancelled.read(
          approve: (_) async => true,
          authorize: (_) async => null,
        ),
        throwsStateError,
      );
      await expectLater(
        cancelled.read(approve: (_) async => true, authorize: deny),
        throwsStateError,
      );
    },
  );
  test(
    'never turn missing, duplicate or invalid samples into healthy status',
    () {
      Object frame(List rows) => {
        'status': 'success',
        'data': {'resultType': 'vector', 'result': rows},
      };
      final row = {
        'metric': {'up_value': '1'},
        'value': [100, '3'],
      };
      expect(prom.summary(frame([])), contains('нет данных'));
      expect(prom.summary(frame([row])), contains('Успешно — 3'));
      expect(() => prom.summary(frame([row, row])), invalid);
      expect(
        () => prom.summary(
          frame([
            {
              ...row,
              'value': [100, 'NaN'],
            },
          ]),
        ),
        invalid,
      );
      expect(
        () => MonitorService.grafana.summary({'database': 'unexpected'}),
        invalid,
      );
    },
  );
  test('Zabbix accepts a fixed API path, requires TLS and a token', () async {
    const service = MonitorService.zabbix;
    expect(
      service.endpoint('https://server/zabbix/').path,
      '/zabbix/api_jsonrpc.php',
    );
    for (final path in [
      '/root',
      '/zabbix/api_jsonrpc.php',
      '/zabbix?x',
      '//zabbix',
      '/zabbix/..',
    ]) {
      expect(() => service.endpoint('https://server$path'), invalid);
    }
    await expectLater(
      MonitorGrant(
        service,
        'https://server',
      ).read(approve: (_) async => fail('requested without token')),
      invalid,
    );
    await expectLater(
      MonitorGrant(service, 'http://127.0.0.1').read(
        approve: (_) async => true,
        authorize: (_) async => fail('HTTP secret'),
      ),
      invalid,
    );
    final frame = {'jsonrpc': '2.0', 'id': 1, 'result': '0'};
    expect(service.summary(frame), endsWith(' — 0'));
    for (final data in [
      {...frame, 'id': 2},
      {
        ...frame,
        'error': {'message': 'private'},
      },
      for (final n in [
        -1,
        1.1,
        false,
        '1a',
        '012',
        '1\nprivate',
        '9' * 11,
        null,
      ])
        {...frame, 'result': n},
    ]) {
      expect(() => service.summary(data), invalid);
    }
  });
  testWidgets('Zabbix approval shows fixed method and path', (tester) async {
    await tester.pumpWidget(
      const MaterialApp(home: Scaffold(body: MonitorPanel())),
    );
    await tester.tap(find.text('Zabbix'));
    await tester.pumpAndSettle();
    expect(
      tester.widget<SwitchListTile>(find.byType(SwitchListTile)).value,
      isTrue,
    );
    await tester.enterText(
      find.byType(TextField),
      'https://site.example.org/zabbix',
    );
    await tester.pump();
    await tester.tap(find.text('Проверить'));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    expect(
      find.textContaining(
        'POST https://site.example.org/zabbix/api_jsonrpc.php\nproblem.get',
      ),
      findsOneWidget,
    );
    await tester.tap(find.text('Отмена'));
    await tester.pumpAndSettle();
    expect(find.text('Передать токен один раз?'), findsNothing);
    await tester.tap(find.text('Grafana'));
    await tester.pumpAndSettle();
    expect(
      tester.widget<SwitchListTile>(find.byType(SwitchListTile)).value,
      isFalse,
    );
    expect(
      tester.widget<TextField>(find.byType(TextField)).controller!.text,
      isEmpty,
    );
    expect(find.textContaining('Проверка соединения Grafana'), findsOneWidget);
  });
  testWidgets(
    'separate HTTPS token prompt names recipient and forgets cancelled secret',
    (tester) async {
      await tester.pumpWidget(
        const MaterialApp(home: Scaffold(body: MonitorPanel())),
      );
      Future<void> tap(String name) async {
        await tester.tap(find.text(name));
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 400));
        await tester.pump();
      }

      await tester.enterText(
        find.byType(TextField),
        'https://site.example.org:8443',
      );
      await tap('Разовый Bearer-токен');
      for (var i = 0; i < 2; i++) {
        await tap('Проверить');
        expect(
          find.textContaining('GET https://site.example.org:8443/api/v1/query'),
          findsOneWidget,
        );
        await tap('Разрешить');
        expect(
          find.textContaining('Получатель\nhttps://site.example.org:8443'),
          findsOneWidget,
        );
        final token = find.byType(TextField).last;
        expect(tester.widget<TextField>(token).obscureText, isTrue);
        expect(tester.widget<TextField>(token).controller!.text, isEmpty);
        await tester.enterText(token, 'private');
        await tap('Отмена');
        await tester.pumpAndSettle();
        expect(find.text('В черновик'), findsNothing);
      }
    },
  );
}
