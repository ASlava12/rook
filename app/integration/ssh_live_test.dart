import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:path/path.dart' as p;
import 'package:rook_app/ssh.dart';
import 'package:rook_app/tools.dart';

void main() {
  test(
    'Windows OpenSSH in Rterm checks host key and opens a remote PTY',
    () async {
      final env = Platform.environment;
      final dir = env['ROOK_SSH_TEST']!;
      final exe = env['ROOK_TEST_RUNTIME'] == null
          ? File('../desktop/rterm/target/release/rook-rterm.exe').absolute.path
          : p.join(env['ROOK_TEST_RUNTIME']!, 'bin', 'rook-rterm.exe');
      Future<(int, String)> run(String hosts, {bool disconnect = false}) async {
        final target = SshTarget(
          '127.0.0.1',
          'runner',
          int.parse(env['ROOK_SSH_PORT']!),
          identity: p.join(dir, 'user'),
          knownHosts: p.join(dir, hosts),
        );
        final session = RtermSession(dir, executable: exe, ssh: target);
        addTearDown(session.close);
        final term = RtermTerminal();
        term.onOutput = session.input;
        var sent = false;
        final result = await session
            .run((value) {
              term.write(value);
              if (!sent && term.buffer.getText().contains(r'$')) {
                sent = true;
                if (disconnect) {
                  session.close();
                  return;
                }
                session.input(
                  'test -t 0 && echo ROOK-\$(whoami)-PTY;exit 17\r',
                );
              }
            })
            .timeout(const Duration(seconds: 15));
        if (disconnect) {
          expect(sent, isTrue);
          expect(session.running, isFalse);
        }
        return (result, term.buffer.getText());
      }

      final empty = File(p.join(dir, 'empty'));
      await empty.writeAsString('');
      final unknown = await run('empty');
      expect(unknown.$1, 255, reason: unknown.$2);
      expect(await empty.length(), 0);
      final bad = await run('wrong_hosts');
      expect(bad.$1, 255, reason: bad.$2);
      expect(bad.$2, contains('HOST IDENTIFICATION HAS CHANGED'));
      final good = await run('known_hosts');
      expect(good.$1, 17, reason: good.$2);
      expect(good.$2, contains('ROOK-runner-PTY'));
      await run('known_hosts', disconnect: true);
    },
    timeout: const Timeout(Duration(seconds: 45)),
  );
}
