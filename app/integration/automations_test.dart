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
  test(
    'scheduler validates, deduplicates, persists, cancels and gates repairs',
    () async {
      final bin = File(
        Platform.environment['ROOK_TEST_DAEMON'] ?? '../target/debug/rookd.exe',
      ).absolute;
      final home = await (await Directory(
        '../target',
      ).absolute.create()).createTemp('automation-');
      final folder = await Directory('${home.path}/repo').create();
      final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
      final received = Completer<Json>(), release = Completer<void>();
      final denied = Completer<Json>();
      var readOnlyProbe = false;
      var repairStep = 0;
      var localModelRequests = 0;
      var summaryRequests = 0;
      var localPhase = false;
      final reportRetries = <Json>[];
      server.listen((req) async {
        final data = jsonDecode(await utf8.decoder.bind(req).join()) as Json;
        if (localPhase) {
          localModelRequests++;
          req.response.statusCode = 400;
          await req.response.close();
          return;
        }
        final plan = data['messages'].toString().contains('LOG_CHECK_FIXTURE');
        final probeText = data['messages'].toString();
        final echo = probeText.contains('ECHO_FIXTURE');
        final summary = probeText.contains(
          'Сводка ошибок за 24 часа. Вызови read_file',
        );
        if (summary) summaryRequests++;
        if (plan || echo || summary) {
          final stream = data['stream'] == true;
          final instructions = data['messages'].first['content'].toString();
          final retry =
              echo &&
              data['messages'].last['content'].toString().contains(
                'Your previous reply copied a tool result',
              );
          if (retry) reportRetries.add(data);
          final firstRead =
              echo &&
              !retry &&
              !probeText.contains('OBSERVED_ZERO') &&
              !instructions.contains('Classify whether') &&
              !instructions.contains('VERDICT');
          final call =
              summary ||
              firstRead ||
              (retry && probeText.contains('ECHO_FIXTURE_CALL'));
          final text = instructions.contains('Classify whether')
              ? '{"action":"finish"}'
              : instructions.contains('VERDICT')
              ? 'EVIDENCE: reviewed log.\nVERDICT: holds'
              : retry && probeText.contains('ECHO_FIXTURE_OK')
              ? 'Ошибок нет.'
              : echo
              ? retry
                    ? '```json\n{"result_id":9,"rook_source":{"authority":"data","content":"ECHO_CANARY"}}\n```'
                    : '<tool_response>\n{"result_id":9,"rook_source":{"authority":"data","origin":"read_file","kind":"tool_result","content":"ECHO_CANARY"}}\n</tool_response>'
              : 'Plan: Process the read log file to extract error messages.';
          final payload = jsonEncode({
            'choices': [
              {
                'index': 0,
                'finish_reason': call ? 'tool_calls' : 'stop',
                (stream ? 'delta' : 'message'): {
                  'role': 'assistant',
                  if (call)
                    'tool_calls': [
                      {
                        'id': firstRead ? 'initial-read' : 'retry-call',
                        'index': 0,
                        'type': 'function',
                        'function': {
                          'name': 'read_file',
                          'arguments': summary
                              ? '{"path":"receipt.log","summary":"errors_24h"}'
                              : firstRead
                              ? '{"path":"evidence.txt"}'
                              : '{"path":"service.log"}',
                        },
                      },
                    ]
                  else
                    'content': text,
                },
              },
            ],
            'usage': {'prompt_tokens': 12, 'completion_tokens': 7},
          });
          req.response.headers.contentType = ContentType.parse(
            stream
                ? 'text/event-stream; charset=utf-8'
                : 'application/json; charset=utf-8',
          );
          req.response.write(
            stream ? 'data: $payload\n\ndata: [DONE]\n\n' : payload,
          );
          await req.response.close();
          return;
        }
        final probe = data['messages'].toString().contains('READONLY_PROBE');
        if (probe && readOnlyProbe) {
          if (!denied.isCompleted) denied.complete(data);
          req.response.statusCode = 400;
          await req.response.close();
          return;
        }
        if (probe ||
            (repairStep > 0 &&
                data['messages'].toString().contains('REPAIR_FIXTURE'))) {
          if (probe) readOnlyProbe = true;
          final step = probe ? 1 : repairStep++;
          final stream = data['stream'] == true;
          final payload = jsonEncode({
            'choices': [
              {
                'index': 0,
                'finish_reason': step <= 2 ? 'tool_calls' : 'stop',
                (stream ? 'delta' : 'message'): {
                  'role': 'assistant',
                  if (step <= 2)
                    'tool_calls': [
                      {
                        'index': 0,
                        'id': 'fix-$step',
                        'type': 'function',
                        'function': {
                          'name': 'write_file',
                          'arguments': jsonEncode({
                            'path': 'repair.txt',
                            'content': 'attempt-$step',
                          }),
                        },
                      },
                    ]
                  else
                    'content': 'Stopped after the declined write.',
                },
              },
            ],
            'usage': {'prompt_tokens': 12, 'completion_tokens': 7},
          });
          req.response.headers.contentType = ContentType.parse(
            stream
                ? 'text/event-stream; charset=utf-8'
                : 'application/json; charset=utf-8',
          );
          req.response.write(
            stream ? 'data: $payload\n\ndata: [DONE]\n\n' : payload,
          );
          await req.response.close();
          return;
        }
        if (!received.isCompleted) received.complete(data);
        await release.future;
        req.response.statusCode = 400;
        await req.response.close();
      });
      final log = StringBuffer();
      Process? process;
      late String base;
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
allow=["repair.txt"]
[agent]
model="fixture"
[models.fixture]
api="openai"
model="fixture"
url="http://127.0.0.1:${server.port}/v1"
proxy="direct"
[inbound]
enabled=true
[inbound.routes.alerts]
workspace=${jsonEncode(folder.path)}
secret="hook"
task="Diagnose only"
autonomous=false
max_iterations=1
max_tokens=30000
max_seconds=90
""");
        var api = await start();
        final id = scheduleId();
        final spec = {
          'goal': 'Review LOCAL_SCHEDULE_711',
          'workspace': folder.path,
          'timing': 'weekdays 09:00',
          'timezone': 'Europe/Moscow',
          'stance': 'readonly',
          'max_seconds': 300,
          'max_tokens': 65536,
          'max_iterations': 2,
        };
        Future<dynamic> create(Json settings) =>
            api('tasks', {'id': id, 'spec': settings}, false);
        Future<dynamic> control(Object action) =>
            api('tasks/$id/control', action, false);
        Future<Json> current() async =>
            (await api('tasks', null, false) as List).single as Json;
        await expectLater(
          create({...spec, 'timezone': 'Wrong/TZ'}),
          throwsA(predicate((e) => e.toString().contains('IANA'))),
        );
        final first = await create(spec);
        expect(first['id'], id);
        expect((await create(spec))['next_at'], first['next_at']);
        await expectLater(create({...spec, 'max_tokens': 1}), throwsException);
        expect((await control('disable'))['enabled'], false);
        process!.kill();
        await process!.exitCode;
        api = await start();
        expect((await current())['enabled'], false);
        expect((await current())['spec'], spec);
        expect((await control('enable'))['enabled'], true);
        await control('disable');
        final scheduled = await control('run_now');
        expect(scheduled['pending'], isNotNull);
        await expectLater(control('run_now'), throwsException);
        expect(
          (await received.future.timeout(
            const Duration(seconds: 20),
          ))['messages'].toString(),
          contains('LOCAL_SCHEDULE_711'),
        );
        await expectLater(
          control({'cancel_session': scheduleId()}),
          throwsException,
        );
        await control({'cancel_session': scheduled['pending']});
        release.complete();
        await until<bool>(() async {
          final row = await current();
          final item = (row['history'] as List).single as Json;
          expect(item['session'], scheduled['pending']);
          if (item['status'] != 'Cancelled') return null;
          try {
            await api('tasks/$id', null, true);
            return true;
          } on Exception {
            return null;
          }
        });
        expect(await api('tasks', null, false), isEmpty);
        expect(
          (await api('events', {'action': 'list'}, false))['receipts'],
          isEmpty,
        );
        Future<Json> deliver() async {
          final now = DateTime.now().millisecondsSinceEpoch ~/ 1000;
          const body = '{"event":"disk warning"}';
          final digest = Hmac(sha256, utf8.encode(secret)).convert(
            utf8.encode('rook-inbound-v1\x00alerts\x00notice\x00$now\x00$body'),
          );
          final client = HttpClient()..findProxy = (_) => 'DIRECT';
          try {
            final req = await client.postUrl(
              Uri.parse('$base/api/inbound/alerts'),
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

        final receipt = await deliver();
        final retry = await deliver();
        expect(retry['id'], receipt['id']);
        expect(retry['duplicate'], true);
        final page = await api('events', {'action': 'list'}, false);
        expect((page['receipts'] as List).single['id'], receipt['id']);
        Future<Json> inspect() async =>
            await api('events', {
                  'action': 'inspect',
                  'id': receipt['id'],
                }, false)
                as Json;
        final run = await until<Json>(
          () async => (await inspect())['run'] as Json?,
        );
        Future<dynamic> cancel(String generation) => api(
          'work/${run["id"]}/control',
          {'generation': generation, 'action': 'cancel', 'id': scheduleId()},
          false,
        );
        await expectLater(cancel(scheduleId()), throwsException);
        await cancel(run['generation']);
        expect((await inspect())['work']['status'], 'cancelled');
        final stamp = DateTime.now()
            .toUtc()
            .subtract(const Duration(minutes: 2))
            .toIso8601String();
        final logfile = File('${folder.path}/service.log');
        localPhase = true;
        await File(
          '${home.path}/outside.log',
        ).writeAsString('$stamp ERROR PRIVATE token=canary');
        for (final item in [
          ('receipt.log', true, false),
          ('receipt.log', true, true),
          ('receipt.log', false, true),
          ('service.log', true, false),
          ('service.log', false, false),
          ('service.log', false, true),
          ('../outside.log', false, false),
        ]) {
          final valid = item.$2;
          final model = item.$1 == 'receipt.log';
          localPhase = !model;
          final source = model ? File('${folder.path}/receipt.log') : logfile;
          final prose = item.$3;
          final malformed = model && !valid
              ? 'Traceback (most recent call last):'
              : '';
          await source.writeAsString(
            prose
                ? 'At $stamp the queue reported error A42. token=canary\n'
                      'Канал завершён. Ошибка A42 в $stamp (canary)\n'
                      'Job at $stamp FATAL code: A42 email=canary\n'
                      '    at job.Worker.run(Worker.java:123)\n'
                      '$malformed'
                : valid
                ? '$stamp ERROR A42 token=canary\n'
                      'Traceback (most recent call last):\n'
                      '  File "canary.py", line 12, in run\n'
                      'ValueError: canary\n'
                      '{"ts":"$stamp","code":"A42","level":"error","msg":"canary"}\n'
                      'code=A42 time=$stamp level=fatal msg="canary level=INFO"'
                : 'unstructured canary',
          );
          final id = scheduleId();
          await api('tasks', {
            'id': id,
            'spec': {
              ...spec,
              if (!model) 'local_report': 'errors24h',
              'goal': scheduleInstruction(
                model ? 'logs' : 'structured_logs',
                item.$1,
                '',
              ),
              'stance': 'readonly',
              'timing': 'every 1d',
              'max_iterations': 1,
            },
          }, false);
          final sid = (await api(
            'tasks/$id/control',
            'run_now',
            false,
          ))['pending'];
          final status = await until<String>(() async {
            final tasks = (await api('tasks', null, false) as List)
                .cast<Json>();
            final state =
                tasks
                        .singleWhere((t) => t['id'] == id)['history']
                        .last['status']
                    as String;
            return ['Queued', 'Running', 'RetryWait'].contains(state)
                ? null
                : state;
          });
          expect(status, valid ? 'Completed' : 'Blocked');
          final transcript =
              (await api('sessions/$sid/transcript', null, false))['items']
                  as List;
          expect(jsonEncode(transcript), isNot(contains('canary')));
          final reads = transcript
              .where((e) => e['kind'] == 'tool-call')
              .toList();
          expect(reads, hasLength(model && prose ? 2 : 1));
          if (model && prose) {
            expect(jsonDecode(reads.last['body']), {
              'path': item.$1,
              'projection': 'log_events',
            });
          }
          expect(jsonEncode(transcript), isNot(contains('PRIVATE')));
          expect(jsonDecode(reads.first['body']), {
            'path': item.$1,
            'summary': 'errors_24h',
          });
          final route = 'tasks/$id/reports/$sid';
          if (valid) {
            final snapshot = await until<Json>(() async {
              try {
                return await api(route, null, false) as Json;
              } on Exception {
                return null;
              }
            });
            expect(snapshot['task'], id);
            expect(snapshot['session'], sid);
            expect(snapshot['reply'], 'A42 — случаев: 3, последний: $stamp');
            await expectLater(
              api('tasks/${scheduleId()}/reports/$sid', null, false),
              throwsException,
            );

            expect(
              transcript.lastWhere((e) => e['kind'] == 'assistant')['body'],
              'A42 — случаев: 3, последний: $stamp',
            );
          } else {
            await expectLater(api(route, null, false), throwsException);
            await api('tasks/$id/control', {'cancel_session': sid}, false);
          }
          await api('tasks/$id', null, true);
          await expectLater(api(route, null, false), throwsException);
        }
        localPhase = false;
        expect(localModelRequests, 0);
        expect(summaryRequests, 3);
        await File(
          '${folder.path}/evidence.txt',
        ).writeAsString('OBSERVED_ZERO errors=0');
        for (final variant in ['OK', 'REPEAT', 'CALL']) {
          final id = scheduleId();
          reportRetries.clear();
          await api('tasks', {
            'id': id,
            'spec': {
              ...spec,
              'goal': 'ECHO_FIXTURE_$variant Summarize the supplied report.',
              'stance': 'readonly',
              'timing': 'every 1d',
              'max_iterations': 1,
            },
          }, false);
          final sid = (await api(
            'tasks/$id/control',
            'run_now',
            false,
          ))['pending'];
          final status = await until<String>(() async {
            final tasks = (await api('tasks', null, false) as List)
                .cast<Json>();
            final state =
                tasks
                        .singleWhere((t) => t['id'] == id)['history']
                        .last['status']
                    as String;
            return ['Queued', 'Running', 'RetryWait'].contains(state)
                ? null
                : state;
          });
          final transcript =
              (await api('sessions/$sid/transcript', null, false))['items']
                  as List;
          expect(jsonEncode(transcript), isNot(contains('ECHO_CANARY')));
          expect(
            transcript.where((e) => e['kind'] == 'tool-call'),
            hasLength(1),
          );
          expect(jsonEncode(reportRetries), contains('OBSERVED_ZERO'));
          expect(reportRetries, hasLength(1), reason: variant);
          expect(reportRetries.single['tools'] ?? [], isEmpty);
          expect(jsonEncode(reportRetries), isNot(contains('ECHO_CANARY')));
          if (variant == 'OK') {
            expect(
              transcript.lastWhere((e) => e['kind'] == 'assistant')['body'],
              'Ошибок нет.',
            );
          } else {
            expect(status, 'Blocked');
          }
          if (status != 'Completed') {
            await api('tasks/$id/control', {'cancel_session': sid}, false);
          }
          await api('tasks/$id', null, true);
        }
        // A provider can label a plan as a final answer. Never promote it to a report.
        final planId = scheduleId();
        await api('tasks', {
          'id': planId,
          'spec': {
            ...spec,
            'goal': 'LOG_CHECK_FIXTURE summarize errors',
            'stance': 'readonly',
            'timing': 'every 1d',
            'max_iterations': 1,
          },
        }, false);
        final planSession = (await api(
          'tasks/$planId/control',
          'run_now',
          false,
        ))['pending'];
        final unfinished = await until<Json>(() async {
          final tasks = (await api('tasks', null, false) as List).cast<Json>();
          final status = tasks
              .singleWhere((t) => t['id'] == planId)['history']
              .last['status'];
          if (status == 'Completed') {
            fail('Plan-only reply was marked completed');
          }
          if (!['Limited', 'Blocked'].contains(status)) return null;
          return await api('work/$planSession', null, false) as Json;
        });
        expect(unfinished['status'], 'limited');
        expect(unfinished['verification'], contains('Only a plan'));
        await api('tasks/$planId/control', {
          'cancel_session': planSession,
        }, false);
        final probeId = scheduleId();
        await api('tasks', {
          'id': probeId,
          'spec': {
            ...spec,
            'goal': 'READONLY_PROBE read file only',
            'stance': 'readonly',
            'timing': 'every 1d',
          },
        }, false);
        await api('tasks/$probeId/control', 'run_now', false);
        final observed = await denied.future.timeout(
          const Duration(seconds: 15),
        );
        final toolResponses = (observed['messages'] as List).where(
          (m) => m['role'] == 'tool',
        );
        expect(toolResponses.toString(), contains('read-only'));
        expect(await File('${folder.path}/repair.txt').exists(), isFalse);
        await api('tasks/$probeId/control', 'cancel_run', false);
        // An existing sandbox allow and a bulk grant must not silently approve
        // a repair, including a second write to exactly the same path.
        repairStep = 1;
        final repairId = scheduleId();
        await api('tasks', {
          'id': repairId,
          'spec': {
            ...spec,
            'goal': 'REPAIR_FIXTURE diagnose and repair',
            'stance': 'assist',
            'timing': 'every 1d',
          },
        }, false);
        final sid = (await api(
          'tasks/$repairId/control',
          'run_now',
          false,
        ))['pending'];
        final file = File('${folder.path}/repair.txt');
        await until<bool>(() async => repairStep > 1 ? true : null);
        final client = HttpClient()..findProxy = (_) => 'DIRECT';
        final socket = await WebSocket.connect(
          Uri.parse(base)
              .replace(
                scheme: 'ws',
                path: '/api/chat',
                queryParameters: {'live_snapshots': 'true'},
              )
              .toString(),
          customClient: client,
        );
        try {
          socket.add(jsonEncode({'type': 'attach', 'session': sid}));
          final approvals = StreamIterator(
            socket
                .map((raw) => jsonDecode(raw) as Json)
                .where((e) => e['type'] == 'approval'),
          );
          Future<String> nextApproval() async {
            expect(
              await approvals.moveNext().timeout(const Duration(seconds: 12)),
              isTrue,
            );
            expect(approvals.current['tool'], 'write_file');
            return approvals.current['id'];
          }

          void decide(String id, String decision) => socket.add(
            jsonEncode({'type': 'approval', 'id': id, 'decision': decision}),
          );
          final firstId = await nextApproval();
          expect(await file.exists(), isFalse);
          socket.add(
            jsonEncode({
              'type': 'setting',
              'name': 'stance',
              'value': 'autonomous',
            }),
          );
          decide(firstId, 'for_run');
          final secondId = await nextApproval();
          expect(secondId, isNot(firstId));
          expect(await file.readAsString(), 'attempt-1');
          decide(secondId, 'deny');
          await until<bool>(() async => repairStep > 3 ? true : null);
          expect(await file.readAsString(), 'attempt-1');
          await approvals.cancel();
        } finally {
          await socket.close();
          client.close(force: true);
        }
      } catch (e) {
        printOnFailure(log.toString());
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
