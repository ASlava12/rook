import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/module_command.dart';

void main() {
  final distro = Platform.environment['ROOK_TEST_DISTRO'] ?? 'Ubuntu';
  for (final service in Inventory.values) {
    test('read-only WSL ${service.title} inventory', () async {
      final grant = InventoryGrant(service, distro);
      final rows = await grant.read((display) async {
        expect(display, contains('--exec'));
        expect(display, contains(service.command.first));
        return true;
      });
      await expectLater(grant.read((_) async => true), throwsStateError);
      if (service == Inventory.systemd) {
        expect(rows.any((e) => e.name.endsWith('.service')), isTrue);
      } else if (Platform.environment['ROOK_TEST_CONTAINER']
          case final String name) {
        expect(rows.any((e) => e.name == name && e.state == 'running'), isTrue);
      }
      for (final row in rows) {
        expect(row.name, isNotEmpty);
      }
    });
  }
}
