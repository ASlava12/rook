import 'dart:async';
import 'local_tls.dart';
import 'dart:convert';
import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/module_monitor.dart';
import 'package:rook_app/wasm.dart';

void main() {
  test(
    'local TLS, no redirection or replay, response filtering and revocation',
    () async {
      final (context,trust)=await localTls();
      final server = await HttpServer.bindSecure(
        InternetAddress.loopbackIPv4,
        0,
        context,
      );
      addTearDown(() => server.close(force: true));
      final base = 'https://127.0.0.1:${server.port}';
      const secret = 'fixture-key-42';
      final received = <Uri>[];
      final credentials = <String?>[];
      var mode = 'prom';
      final active = Completer<void>();
      server.listen(
        (req) async {
          received.add(req.uri);
          credentials.add(req.headers.value(HttpHeaders.authorizationHeader));
          final r = req.response;
          r.headers.contentType = ContentType.json;
          switch (mode) {
            case 'zabbix':
              expect(req.method, 'POST');
              expect(req.uri.path, '/zabbix/api_jsonrpc.php');
              expect(req.headers.contentType?.mimeType, 'application/json');
              expect(jsonDecode(await utf8.decoder.bind(req).join()), {
                'jsonrpc': '2.0',
                'id': 1,
                'method': 'problem.get',
                'params': {
                  'countOutput': true,
                  'recent': false,
                  'source': 0,
                  'object': 0,
                },
              });
              r.write(
                jsonEncode({
                  'jsonrpc': '2.0',
                  'id': 1,
                  'result': '11',
                  'extra': secret,
                }),
              );
            case 'prom':
              r.write(
                jsonEncode({
                  'status': 'success',
                  'data': {
                    'resultType': 'vector',
                    'result': [
                      {
                        'metric': {'up_value': '0', 'secret': secret},
                        'value': [100, '7'],
                      },
                    ],
                  },
                }),
              );
            case 'redirect':
              r.statusCode = 307;
              r.headers.set('location', '$base/capture');
            case 'grafana':
              r.write(jsonEncode({'database': 'ok', 'version': secret}));
            case 'large':
              r.write('x' * 65537);
            case 'bad':
              r.write(secret);
            case 'denied':
              r.statusCode = 401;
              r.write(secret);
            case 'hang':
              active.complete();
              return;
          }
          await r.close();
        },
        onError: (Object error) {
          if (error is! HandshakeException) {
            throw error;
          }
        },
      );
      final rejected = throwsA(isA<MonitorError>());
      final service = MonitorService.prometheus;
      Future<bool> allow(Uri uri) async => true;
      Future<String> authorized(MonitorGrant grant) => grant.read(
        approve: allow,
        authorize: (uri) async {
          expect(uri.origin, base);
          return secret;
        },
        trust: trust,
      );
      await expectLater(
        MonitorGrant(
          service,
          base,
        ).read(approve: allow, authorize: (_) async => secret),
        rejected,
      );
      expect(received, isEmpty);
      final cancelled = MonitorGrant(service, base);
      await expectLater(
        cancelled.read(
          approve: allow,
          authorize: (_) async {
            cancelled.revoke();
            return secret;
          },
          trust: trust,
        ),
        throwsStateError,
      );
      await expectLater(authorized(cancelled), throwsStateError);
      expect(received, isEmpty);
      final grant = MonitorGrant(service, base);
      final output = await authorized(grant);
      expect(output, contains('С ошибкой — 7'));
      expect(output, isNot(contains(secret)));
      expect(received.single.path, '/api/v1/query');
      expect(received.single.queryParameters, {
        'query': MonitorService.expression,
      });
      expect(credentials.single, 'Bearer $secret');
      await expectLater(authorized(grant), throwsStateError);
      if (Platform.environment['ROOK_TEST_WASM'] case final String worker) {
        final code = File('assets/lines.wasm').readAsBytesSync();
        final attachment = WasmAttachment(
          code,
          AttachmentKind.monitor,
          'monitor',
          output,
        );
        const options = {'lines': '999', 'side': 'first'};
        final call = attachment.prepare(code, options);
        final filtered = await call.run(executable: worker);
        expect(filtered, output);
        expect(filtered, isNot(contains(secret)));
        expect(filtered, isNot(contains(base)));
        expect(filtered, isNot(contains('up_value')));
        await expectLater(call.run(executable: worker), throwsStateError);
        final next = attachment.prepare(code, options);
        final stopped = next.run(executable: worker);
        attachment.revoke();
        await expectLater(stopped, throwsStateError);
        expect(() => attachment.prepare(code, options), throwsStateError);
        expect(received, hasLength(1));
      }
      mode = 'redirect';
      await expectLater(authorized(MonitorGrant(service, base)), rejected);
      expect(received, hasLength(2));
      mode = 'grafana';
      final status = await MonitorGrant(
        MonitorService.grafana,
        base,
      ).read(approve: allow, trust: trust);
      expect(status, 'Grafana · база данных доступна');
      expect(received.last.path, '/api/health');
      expect(credentials.last, isNull);
      for (mode in ['large', 'bad', 'denied']) {
        await expectLater(
          authorized(MonitorGrant(service, base)),
          throwsA(
            isA<MonitorError>().having(
              (e) => e.message,
              'safe error',
              isNot(contains(secret)),
            ),
          ),
        );
      }
      mode = 'zabbix';
      final zbx = MonitorGrant(MonitorService.zabbix, '$base/zabbix');
      final summary = await authorized(zbx);
      expect(summary, endsWith(' — 11'));
      expect(summary, isNot(contains(secret)));
      expect(credentials.last, 'Bearer $secret');
      await expectLater(authorized(zbx), throwsStateError);
      mode = 'hang';
      final stopped = MonitorGrant(service, base);
      final pending = expectLater(authorized(stopped), throwsStateError);
      await active.future.timeout(const Duration(seconds: 3));
      stopped.revoke();
      await pending.timeout(const Duration(seconds: 2));
      expect(received, hasLength(8));
    },
  );
}
