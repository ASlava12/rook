import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:crypto/crypto.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/automations.dart';

Future<T> until<T>(Future<T?> Function() probe) async {
  for (var n = 0; n < 150; n++) {
    final r = await probe();
    if (r != null) return r;
    await Future<void>.delayed(const Duration(milliseconds: 100));
  }
  throw StateError('Timed out waiting for scheduler');
}

void main() {
  for (final deadline in [false, true]) {
    test(
      'concurrent signed event and schedule isolate permissions and ${deadline ? "time" : "token"} limits',
      () async {
        final bin = File(
          Platform.environment['ROOK_TEST_DAEMON'] ??
              (Platform.isWindows
                  ? '../target/debug/rookd.exe'
                  : '../target/debug/rookd'),
        ).absolute;
        final home = await (await Directory(
          '../target',
        ).absolute.create()).createTemp('automation-');
        final folder = await Directory('${home.path}/repo').create();
        final other = await Directory('${home.path}/events').create();
        final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
        final release = Completer<void>();
        final requests = <String, List<Json>>{'calendar': [], 'event': []};
        server.listen((req) async {
          final data = jsonDecode(await utf8.decoder.bind(req).join()) as Json;
          final messages = data['messages'].toString();
          final kind = messages.contains('LOCAL_SCHEDULE_711')
              ? 'calendar'
              : 'event';
          final series = requests[kind]!..add(data);
          final step = series.length;
          await release.future;
          final late = deadline && kind == 'event' && step == 2;
          if (late) await Future<void>.delayed(const Duration(seconds: 6));
          if (step > 2) {
            req.response.statusCode = 400;
            await req.response.close();
            return;
          }
          final stream = data['stream'] == true;
          final payload = jsonEncode({
            'choices': [
              {
                'index': 0,
                'finish_reason': 'tool_calls',
                (stream ? 'delta' : 'message'): {
                  'role': 'assistant',
                  'tool_calls': [
                    {
                      'index': 0,
                      'id': '$kind-$step',
                      'type': 'function',
                      'function': {
                        'name': 'write_file',
                        'arguments': jsonEncode({
                          'path': '$kind-$step.txt',
                          'content': '$kind-$step',
                        }),
                      },
                    },
                  ],
                },
              },
            ],
            'usage': {
              'prompt_tokens': late || step == 1
                  ? 12
                  : (kind == 'calendar' ? 65536 : 30000),
              'completion_tokens': 7,
            },
          });
          req.response.headers.contentType = ContentType.parse(
            stream ? 'text/event-stream' : 'application/json',
          );
          req.response.write(
            stream ? 'data: $payload\n\ndata: [DONE]\n\n' : payload,
          );
          await req.response.close();
        });
        final log = StringBuffer();
        Process? process;
        String base = '';
        final secret = randomId(32);
        Future<AutomationCall> start() async {
          final addr = File('${home.path}/rookd.addr');
          if (await addr.exists()) await addr.delete();
          final p = await Process.start(
            bin.path,
            ['--port', '0'],
            workingDirectory: folder.path,
            environment: {
              'ROOK_HOME': home.path,
              'ROOK_CONFIG_DIR': home.path,
              'NO_PROXY': '127.0.0.1',
            },
          );
          process = p;
          p.stdout.transform(utf8.decoder).listen(log.write);
          p.stderr.transform(utf8.decoder).listen(log.write);
          final origin = await until<String>(() async {
            if (!await addr.exists()) return null;
            final url = (await addr.readAsString()).trim();
            return RegExp(r'^http://127\.0\.0\.1:\d+$').hasMatch(url)
                ? url
                : null;
          });
          base = origin;
          return automationApi(origin);
        }

        try {
          await File(
            '${home.path}/secrets.toml',
          ).writeAsString('[hook]\nvalue="$secret"\n');
          await File('${home.path}/config.toml').writeAsString("""
[sandbox]
stance="autonomous"
[work]
max_parallel_runs=2
[agent]
model="fixture"
[models.fixture]
api="openai"
model="fixture"
url="http://127.0.0.1:${server.port}/v1"
proxy="direct"
parallel=2
[inbound]
enabled=true
[inbound.routes.queued]
workspace=${jsonEncode(folder.path)}
secret="hook"
task="WAIT_FOR_WORKSPACE"
max_iterations=1
max_tokens=30000
max_seconds=${deadline ? 5 : 90}
[inbound.routes.alerts]
workspace=${jsonEncode(other.path)}
secret="hook"
task="EVENT_ONLY_542"
autonomous=true
max_iterations=1
max_tokens=30000
max_seconds=${deadline ? 5 : 90}
""");
          final api = await start();
          final id = scheduleId();
          final spec = {
            'goal': 'Review LOCAL_SCHEDULE_711',
            'workspace': folder.path,
            'timing': 'every 1d',
            'timezone': 'Europe/Moscow',
            'stance': 'readonly',
            'max_seconds': 300,
            'max_tokens': 65536,
            'max_iterations': 2,
          };
          Future<Json> deliver(String route) async {
            final now = DateTime.now().millisecondsSinceEpoch ~/ 1000;
            const body = '{"event":"disk warning"}';
            final digest = Hmac(sha256, utf8.encode(secret)).convert(
              utf8.encode(
                'rook-inbound-v1\x00$route\x00notice\x00$now\x00$body',
              ),
            );
            final client = HttpClient()..findProxy = (_) => 'DIRECT';
            try {
              final req = await client.postUrl(
                Uri.parse('$base/api/inbound/$route'),
              );
              req.headers.set('x-rook-delivery', 'notice');
              req.headers.set('x-rook-timestamp', now);
              req.headers.set('x-rook-signature', 'v1=$digest');
              req.headers.contentType = ContentType.json;
              req.write(body);
              final reply = await req.close();
              final raw = await utf8.decoder.bind(reply).join();
              expect(reply.statusCode, 202, reason: raw);
              return jsonDecode(raw) as Json;
            } finally {
              client.close(force: true);
            }
          }

          await api('tasks', {'id': id, 'spec': spec}, false);
          final session = (await api(
            'tasks/$id/control',
            'run_now',
            false,
          ))['pending'];
          await until<bool>(
            () async => requests['calendar']!.isEmpty ? null : true,
          );
          final queued = await deliver('queued');
          await until<bool>(() async {
            final page = await api('events', {'action': 'list'}, false);
            final row = (page['receipts'] as List).single;
            expect(row['id'], queued['id']);
            expect(row['state'], 'pending');
            expect(row['run'], isNull);
            return row['error'].toString().contains(
                  'workspace already has work',
                )
                ? true
                : null;
          });
          expect(requests['event'], isEmpty);
          final receipt = await deliver('alerts');
          // Keep both provider requests open to prove the runs actually overlap.
          await until<bool>(
            () async => requests['event']!.isEmpty ? null : true,
          );
          expect(
            requests['event']!.single['messages'].toString(),
            contains('EVENT_ONLY_542'),
          );
          expect(
            requests['event']!.single['messages'].toString(),
            isNot(contains('LOCAL_SCHEDULE_711')),
          );
          expect(
            requests['calendar']!.single['messages'].toString(),
            isNot(contains('EVENT_ONLY_542')),
          );
          Future<Json> inspect() async =>
              await api('events', {
                    'action': 'inspect',
                    'id': receipt['id'],
                  }, false)
                  as Json;
          final run = await until<Json>(
            () async => (await inspect())['run'] as Json?,
          );
          expect(run['id'], isNot(session));
          expect(
            run['generation'],
            isNot((await api('work/$session', null, false))['generation']),
          );
          release.complete();
          Future<Json> limited(String key) => until<Json>(() async {
            final state = await api('work/$key', null, false) as Json;
            if (state['status'] == 'retry_wait') {
              fail('Unexpected retry after the budget was spent');
            }
            return state['status'] == 'limited' ? state : null;
          });
          final event = await limited(run['id']);
          final calendar = await limited(session);
          expect(
            (requests['calendar']!.last['messages'] as List)
                .where((m) => m['role'] == 'tool')
                .toString(),
            contains('read-only'),
          );
          expect(event['autonomous'], isTrue);
          expect(calendar['autonomous'], isFalse);
          for (final kind in requests.keys) {
            expect(requests[kind], hasLength(2));
            final state = kind == 'event' ? event : calendar;
            expect(state['max_tokens'], kind == 'event' ? 30000 : 65536);
            final late = deadline && kind == 'event';
            expect(
              state['max_seconds'],
              late
                  ? 5
                  : kind == 'event'
                  ? 90
                  : 300,
            );
            expect(state['max_iterations'], kind == 'event' ? 1 : 2);
            // 12 + 7 tokens on the first step, max + 7 on the second.
            expect(state['tokens'], late ? 38 : state['max_tokens'] + 26);
            expect(
              state['reason'],
              late ? 'run time budget reached' : 'run token budget reached',
            );
            final transcript =
                (await api(
                      'sessions/${state["session"]}/transcript',
                      null,
                      false,
                    ))['items']
                    as List;
            expect(
              transcript.where((e) => e['kind'] == 'tool-call'),
              hasLength(1),
            );
          }
          expect(
            await File('${other.path}/event-1.txt').readAsString(),
            'event-1',
          );
          expect(await File('${folder.path}/calendar-1.txt').exists(), isFalse);
          for (final kind in requests.keys) {
            expect(
              await File('${other.path}/$kind-2.txt').exists(),
              isFalse,
              reason: '$kind crossed event budget',
            );
            expect(
              await File('${folder.path}/$kind-2.txt').exists(),
              isFalse,
              reason: '$kind dispatched a tool after exhausting its own budget',
            );
          }
        } catch (e) {
          printOnFailure(log.toString());
          printOnFailure(
            requests.map((k, v) => MapEntry(k, v.length)).toString(),
          );
          printOnFailure(await other.list().map((f) => f.path).join(','));
          printOnFailure(await folder.list().map((f) => f.path).join(','));
          rethrow;
        } finally {
          if (!release.isCompleted) release.complete();
          process?.kill();
          await process?.exitCode;
          await server.close(force: true);
          await home.delete(recursive: true);
        }
      },
      timeout: const Timeout(Duration(minutes: 2)),
    );
  }
}
