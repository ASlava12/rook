import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/module_monitor.dart';

void main() {
  test('Grafana responds with its database health', () async {
    final port = int.parse(Platform.environment['ROOK_TEST_GRAFANA_PORT']!);
    final origin = 'http://127.0.0.1:$port';
    for (var i = 0; ; i++) {
      try {
        final result = await MonitorGrant(
          MonitorService.grafana,
          origin,
        ).read(approve: (uri) async => uri.toString() == '$origin/api/health');
        expect(result, 'Grafana · база данных доступна');
        return;
      } on MonitorError catch (e) {
        if (i >= 12) {
          fail(e.message);
        }
        await Future<void>.delayed(const Duration(seconds: 1));
      }
    }
  });
}
