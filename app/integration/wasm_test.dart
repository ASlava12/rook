import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/wasm.dart';
import 'package:rook_app/module_command.dart';

void main() {
  final path = Platform.environment['ROOK_TEST_WASM']!;
  final code = File('assets/outline.wasm').readAsBytesSync();
  test('embedded form controls the reviewed isolated line filter', () async {
    final bytes = File('assets/lines.wasm').readAsBytesSync();
    final args = {'lines': '2', 'side': 'last'};
    final grant = WasmGrant.forModule(bytes, 'one\nдва\r\n三\n', args);
    args['side'] = 'first';
    expect(grant.header, '{"lines":2,"side":"last"}');
    expect(await grant.run(executable: path), 'два\r\n三\n');
    expect(
      await WasmGrant.forModule(
        bytes,
        'one\nдва\n三',
        args,
      ).run(executable: path),
      'one\nдва\n',
    );
    expect(
      await WasmGrant.forModule(bytes, '', args).run(executable: path),
      '',
    );
    expect(
      () => WasmGrant.forModule(bytes, 'x' * 32768, args),
      throwsFormatException,
    );
    expect(
      () => WasmGrant.forModule(bytes, 'text', {
        'lines': '1000',
        'side': 'first',
      }),
      throwsFormatException,
    );
  });
  test('worker uses reviewed snapshot once', () async {
    final copy = List<int>.of(code);
    final grant = WasmGrant(copy, '# Раздел\nскрыть\n## Раз');
    copy[0] = 255;
    expect(await grant.run(executable: path), '# Раздел\n## Раз');
    await expectLater(grant.run(executable: path), throwsStateError);
  });
  test('revocation blocks pending and future calls', () async {
    final before = WasmGrant(code, '# test')..revoke();
    await expectLater(before.run(executable: path), throwsStateError);
    final pending = WasmGrant(code, '# test');
    final future = pending.run(executable: path);
    pending.revoke();
    await expectLater(future, throwsStateError);
  });
  test('reject malformed module and large Unicode input', () async {
    await expectLater(
      WasmGrant([1, 2, 3], '').run(executable: path),
      throwsFormatException,
    );
    expect(() => WasmGrant(code, 'ё' * 17000), throwsFormatException);
  });

  test(
    'Git review is revocable and hands a snapshot to the isolated worker',
    () async {
      final parent = await Directory(
        '../target',
      ).absolute.create(recursive: true);
      final dir = await parent.createTemp('module git & ');
      try {
        Future<void> git(List<String> args) async {
          final result = await Process.run(
            GitHistoryGrant.executable,
            [
              '-c',
              'user.name=Rook',
              '-c',
              'user.email=test@example.invalid',
              '-c',
              'commit.gpgsign=false',
              ...args,
            ],
            workingDirectory: dir.path,
            environment: {
              'GIT_CONFIG_GLOBAL': 'NUL',
              'GIT_CONFIG_NOSYSTEM': '1',
            },
          );
          expect(result.exitCode, 0, reason: result.stderr.toString());
        }

        await git(['init', '--quiet']);
        await git([
          'commit',
          '--allow-empty',
          '-m',
          'Первый коммит',
          '-m',
          'body not for WASM',
        ]);
        final cancelled = GitHistoryGrant(dir.path);
        await expectLater(cancelled.read((_) async => false), throwsStateError);
        await expectLater(cancelled.read((_) async => true), throwsStateError);
        final revoked = GitHistoryGrant(dir.path);
        await expectLater(
          revoked.read((_) async {
            revoked.revoke();
            return true;
          }),
          throwsStateError,
        );
        final allowed = GitHistoryGrant(dir.path);
        final snapshot = await allowed.read((cmd) async {
          expect(cmd, contains('--no-lazy-fetch'));
          expect(cmd, contains('--git-dir='));
          expect(cmd, contains('--no-show-signature'));
          return true;
        });
        await expectLater(allowed.read((_) async => true), throwsStateError);
        expect(snapshot, contains('Первый коммит'));
        expect(snapshot, isNot(contains('body not for WASM')));
        await git(['commit', '--allow-empty', '-m', 'later']);
        final output = await WasmGrant(
          File('assets/commits.wasm').readAsBytesSync(),
          snapshot,
        ).run(executable: path);
        expect(output, '- `${snapshot.substring(0, 8)}` Первый коммит\n');
      } finally {
        await dir.delete(recursive: true);
      }
    },
  );
}
