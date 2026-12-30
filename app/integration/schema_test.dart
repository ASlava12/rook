import 'dart:convert';
import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/schema_reader.dart';

void main() {
  final exe = Platform.environment['ROOK_TEST_SCHEMA']!;
  final mysql = Platform.environment['ROOK_TEST_MYSQL_PREFIX'];
  test('SQLite only returns schema, leaves the database unchanged', () async {
    final dir = await (await Directory(
      '../target',
    ).absolute.create(recursive: true)).createTemp('rook-schema-');
    addTearDown(() => dir.delete(recursive: true));
    final file = File('${dir.path}/test db.sqlite');
    final fixture = await Process.run('python', [
      '-I',
      '-c',
      """import sqlite3,sys
con=sqlite3.connect(sys.argv[1])
con.execute("CREATE TABLE sample(id INTEGER, title TEXT DEFAULT 'secret')")
con.execute("INSERT INTO sample VALUES(42,'private')")
con.commit()
con.close()""",
      file.path,
    ]);
    expect(fixture.exitCode, 0);
    final before = await file.readAsBytes();
    final grant = SchemaGrant.sqlite(file.path);
    final rows = await grant.read(approve: (_) async => true, executable: exe);
    expect(rows.map((r) => r.column), ['id', 'title']);
    expect(rows.map((r) => r.type), ['INTEGER', 'TEXT']);
    await expectLater(
      grant.read(approve: (_) async => true, executable: exe),
      throwsStateError,
    );
    expect(await file.readAsBytes(), before);
    expect(await dir.list().length, 1);
  });
  if (mysql != null) {
    test(
      'TLS and metadata on real MySQL and PostgreSQL',
      () async {
        final lab = await Process.start('wsl.exe', [
          '-d',
          'Ubuntu',
          '--exec',
          'python3',
          'integration/schema_lab.py',
          mysql,
        ]);
        final errors = lab.stderr.drain<void>();
        addTearDown(() async {
          await lab.stdin.close();
          final rc = await lab.exitCode.timeout(const Duration(seconds: 25));
          await errors;
          expect(rc, 0);
        });
        final line = await lab.stdout
            .transform(utf8.decoder)
            .transform(const LineSplitter())
            .first
            .timeout(const Duration(seconds: 45));
        final config = jsonDecode(line);
        for (final kind in [DatabaseKind.mysql, DatabaseKind.postgres]) {
          SchemaGrant grant({bool trust = false}) => SchemaGrant.server(
            kind,
            '127.0.0.1',
            config[kind.name],
            'fixture',
            'reader',
            ca: trust ? config['ca'] : null,
          );
          Future<List<ColumnInfo>> read(SchemaGrant g) => g.read(
            approve: (summary) async {
              expect(summary, isNot(contains(config['password'])));
              return true;
            },
            password: (_) async => config['password'],
            executable: exe,
          );
          await expectLater(
            read(grant()),
            throwsA(
              isA<FormatException>().having(
                (e) => e.message,
                'TLS',
                contains('TLS'),
              ),
            ),
          );
          final rows = await read(grant(trust: true));
          expect(rows.map((r) => r.table), ['widgets', 'widgets']);
          expect(rows.map((r) => r.column), ['id', 'title']);
          expect(
            jsonEncode(rows.map((r) => r.fields).toList()),
            isNot(contains('fixture-private-text')),
          );
        }
      },
      timeout: const Timeout(Duration(seconds: 90)),
    );
  }
}
