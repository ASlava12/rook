import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/module_monitor.dart';

void main() {
  test(
    'Zabbix 7.0 web API counts unresolved triggers with an API token',
    () async {
      final env = Platform.environment;
      final base = 'https://127.0.0.1:${int.parse(env['ROOK_ZBX_PORT']!)}';
      final trust = SecurityContext(withTrustedRoots: false)
        ..setTrustedCertificates(env['ROOK_ZBX_CERT']!);
      Future<String> read(String token) =>
          MonitorGrant(MonitorService.zabbix, base).read(
            approve: (uri) async => uri.toString() == '$base/api_jsonrpc.php',
            authorize: (_) async => token,
            trust: trust,
          );
      for (var i = 0; ; i++) {
        try {
          expect(await read(env['ROOK_ZBX_TOKEN']!), endsWith(' — 2'));
          break;
        } on MonitorError catch (e) {
          if (i >= 6) {
            fail(e.message);
          }
          await Future<void>.delayed(const Duration(seconds: 1));
        }
      }
      await expectLater(
        read('wrong'),
        throwsA(
          isA<MonitorError>().having(
            (e) => e.message,
            'rpc',
            contains('problem.get'),
          ),
        ),
      );
    },
  );
}
