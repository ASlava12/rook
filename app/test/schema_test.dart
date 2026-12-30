import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/schema_panel.dart';
import 'package:rook_app/schema_reader.dart';

void main() {
  test('revocation and invalid destinations prevent secret requests', () async {
    SchemaGrant grant(String host) => SchemaGrant.server(
      DatabaseKind.postgres,
      host,
      5432,
      'fixture',
      'reader',
    );
    Future<String?> deny(String _) async => fail('credential requested');
    for (final host in [
      'host/database',
      'user@host',
      'server\npath',
      'host?token=abc',
    ]) {
      await expectLater(
        grant(host).read(approve: (_) async => true, password: deny),
        throwsFormatException,
      );
    }
    final revoked = grant('localhost');
    await expectLater(
      revoked.read(
        approve: (_) async {
          revoked.revoke();
          return true;
        },
        password: deny,
      ),
      throwsStateError,
    );
    final cancelled = grant('localhost');
    await expectLater(
      cancelled.read(approve: (_) async => true, password: (_) async => null),
      throwsStateError,
    );
    await expectLater(
      cancelled.read(approve: (_) async => true, password: deny),
      throwsStateError,
    );
  });
  testWidgets(
    'password prompt follows explicit approval and is cleared on cancellation',
    (tester) async {
      await tester.pumpWidget(
        const MaterialApp(home: Scaffold(body: SchemaPanel())),
      );
      Future<void> tap(String text) async {
        await tester.tap(find.text(text));
        await tester.pumpAndSettle();
      }

      await tap('MySQL');
      await tester.enterText(find.byType(TextField).at(0), 'db.example.org');
      await tester.enterText(find.byType(TextField).at(2), 'fixture');
      await tester.enterText(find.byType(TextField).at(3), 'reader');
      for (var i = 0; i < 2; i++) {
        await tap('Прочитать схему');
        expect(
          find.textContaining('db.example.org · порт 3306'),
          findsOneWidget,
        );
        expect(find.text('Пароль'), findsNothing);
        await tap('Разрешить');
        final secret = find.byType(TextField).last;
        expect(tester.widget<TextField>(secret).obscureText, isTrue);
        expect(tester.widget<TextField>(secret).controller!.text, isEmpty);
        await tester.enterText(secret, 'private');
        await tap('Отмена');
        expect(find.text('В черновик'), findsNothing);
      }
    },
  );
}
