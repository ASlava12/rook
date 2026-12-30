import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/module_monitor.dart';

void main() {
  test(
    'Kubernetes TLS, namespace RBAC, fixed table and unavailable replicas',
    () async {
      final env = Platform.environment;
      final port = int.parse(env['ROOK_KUBE_PORT']!);
      final origin = 'https://127.0.0.1:$port';
      final trust = SecurityContext(withTrustedRoots: false)
        ..setTrustedCertificates(env['ROOK_KUBE_CA']!);
      Future<bool> allow(Uri uri) async => uri.origin == origin;
      Future<String?> auth(Uri uri) async => env['ROOK_KUBE_TOKEN'];
      final grant = KubernetesGrant(origin, 'default');
      await expectLater(
        KubernetesGrant(
          origin,
          'default',
        ).read(approve: allow, authorize: auth),
        throwsA(
          isA<MonitorError>().having((e) => e.message, 'TLS', contains('TLS')),
        ),
      );
      await expectLater(
        KubernetesGrant(
          origin,
          'kube-system',
        ).read(approve: allow, authorize: auth, trust: trust),
        throwsA(
          isA<MonitorError>().having((e) => e.message, 'RBAC', contains('403')),
        ),
      );
      try {
        final rows = await grant.read(
          approve: allow,
          authorize: auth,
          trust: trust,
        );
        expect(rows, hasLength(int.parse(env['ROOK_EXPECT_ROWS']!)));
        if (rows.isNotEmpty) {
          expect(rows.single.name, 'api-test');
          expect(rows.single.state, 'Готово 0/2');
          expect(rows.single.attention, isTrue);
        }
      } on MonitorError catch (e) {
        fail(e.message);
      }
      await expectLater(
        grant.read(approve: allow, authorize: auth, trust: trust),
        throwsStateError,
      );
    },
  );
}
