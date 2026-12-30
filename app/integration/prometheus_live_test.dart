import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/module_monitor.dart';

void main() {
  test('Prometheus reports one healthy and one failed target', () async {
    final port = int.parse(Platform.environment['ROOK_TEST_PROM_PORT']!);
    final origin = 'http://127.0.0.1:$port';
    String? result;
    for (var i = 0; i < 10; i++) {
      try {
        result = await MonitorGrant(
          MonitorService.prometheus,
          origin,
        ).read(approve: (uri) async => uri.origin == origin);
        if (result.contains('Успешно — 1') &&
            result.contains('С ошибкой — 1')) {
          return;
        }
      } on MonitorError catch (e) {
        result = e.message;
      }
      await Future<void>.delayed(const Duration(seconds: 1));
    }
    fail('Unexpected counts: $result');
  });
}
