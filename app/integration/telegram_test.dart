import 'dart:convert';
import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/local_api.dart';
import 'package:rook_app/telegram_panel.dart';

Future<T> until<T>(Future<T?> Function() probe) async {
  for (int i = 0; i < 100; i++) {
    final result = await probe();
    if (result != null) return result;
    await Future<void>.delayed(const Duration(milliseconds: 100));
  }
  throw StateError('Telegram fixture timed out');
}

void main() {
  test(
    'rookd admits an authorized status and resolves a lost receipt once',
    () async {
      final exe = File(
        Platform.environment['ROOK_TEST_DAEMON'] ?? '../target/debug/rookd.exe',
      ).absolute;
      final home = await (await Directory(
        '../target',
      ).absolute.create()).createTemp('tg-');
      final workspace = await Directory('${home.path}/project').create();
      final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
      final sent = <Json>[];
      bool delivered = false;
      server.listen((req) async {
        final body = jsonDecode(await utf8.decoder.bind(req).join()) as Json;
        Object result;
        switch (req.uri.pathSegments.last) {
          case 'getMe':
            result = {'id': 123, 'is_bot': true};
          case 'getUpdates':
            result = delivered
                ? []
                : [
                    for (final id in [3, 1])
                      {
                        'update_id': 43 - id,
                        'message': {
                          'message_id': 43 - id,
                          'chat': {'id': -10},
                          'from': {'id': id, 'is_bot': false},
                          'text': '/status',
                        },
                      },
                  ];
            delivered = true;
            await Future<void>.delayed(const Duration(milliseconds: 80));
          case 'sendMessage':
            sent.add(body);
            result = sent.length == 1 ? {} : {'message_id': 123};
          default:
            fail('Unexpected API request');
        }
        req.response.headers.contentType = ContentType.json;
        req.response.write(jsonEncode({'ok': true, 'result': result}));
        await req.response.close();
      });
      Process? process;
      final log = StringBuffer();
      try {
        await File(
          '${home.path}/secrets.toml',
        ).writeAsString('[bot]\nvalue="123:fixture-only"\n');
        await File('${home.path}/config.toml').writeAsString('''
[agent]
model="local"
[models.local]
api="openai"
model="mock"
url="http://127.0.0.1:${server.port}/v1"
proxy="direct"
[telegram]
enabled=true
secret="bot"
workspace=${jsonEncode(workspace.path)}
allowed_users=[1]
allowed_chats=[-10]
api_url="http://127.0.0.1:${server.port}"
poll_secs=1
request_secs=5
''');
        process = await Process.start(
          exe.path,
          ['--port', '0'],
          workingDirectory: workspace.path,
          environment: {
            'ROOK_HOME': home.path,
            'ROOK_CONFIG_DIR': home.path,
            'NO_PROXY': '127.0.0.1',
            'no_proxy': '127.0.0.1',
          },
        );
        process.stdout.transform(utf8.decoder).listen(log.write);
        process.stderr.transform(utf8.decoder).listen(log.write);
        final address = File('${home.path}/rookd.addr');
        final origin = await until<String>(() async {
          if (!await address.exists()) return null;
          final value = (await address.readAsString()).trim();
          return RegExp(r'^http://127\.0\.0\.1:\d+$').hasMatch(value)
              ? value
              : null;
        });
        Future<Json> send(String action, [Json args = const {}]) =>
            telegramRequest(origin, {'action': action, ...args});
        await until<bool>(() async {
          final status = await send('status');
          expect(status['adapter_error'], isNull);
          return status['uncertain'] == 1 ? true : null;
        });
        final route = ((await send('routes'))['routes'] as List).single;
        final rows = await localRequest(origin, 'sessions?tree=true');
        expect(
          projectSessions(
            (rows['items'] as List).cast<Json>(),
            workspace.path,
          ).single['id'],
          route['session'],
        );
        expect(((await send('inputs'))['inputs'] as List).single['update'], 42);
        expect((await send('input', {'update': 42}))['text'], '/status');
        final id = ((await send('outbox'))['outbox'] as List).single['id'];
        Future<Json> inspect() => send('inspect', {'id': id});
        final first = await inspect();
        expect(first['state'], 'uncertain');
        expect(sent.single['text'], first['text']);
        final decision = {
          'id': id,
          'attempts': first['attempts'],
          'note': 'Reviewed locally',
        };
        expect((await send('retry', decision))['state'], 'pending');
        await until<bool>(
          () async => (await inspect())['state'] == 'sent' ? true : null,
        );
        await expectLater(send('retry', decision), throwsException);
        expect(sent.length, 2);
        expect(sent.last['text'], sent.first['text']);
        expect((await inspect())['message'], 123);
      } catch (e) {
        printOnFailure(log.toString());
        rethrow;
      } finally {
        process?.kill();
        await process?.exitCode;
        await server.close(force: true);
        await home.delete(recursive: true);
      }
    },
  );
}
