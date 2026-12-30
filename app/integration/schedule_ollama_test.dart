// Optional local model check. Uses a preinstalled model only.
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/automations.dart';

void main() {
  test(
    'A real scheduled summary cites the incident from the project log',
    () async {
      final bin = File(
        Platform.environment['ROOK_TEST_DAEMON'] ??
            (Platform.isWindows
                ? '../target/debug/rookd.exe'
                : '../target/debug/rookd'),
      ).absolute;
      final root = await Directory(
        '../target',
      ).absolute.createTemp('scheduled-live-');
      final project = await Directory('${root.path}/repo').create();
      final socket = await ServerSocket.bind(InternetAddress.loopbackIPv4, 0);
      final endpoint = '127.0.0.1:${socket.port}';
      await socket.close();
      const model = 'qwen2.5-coder:3b';
      final env = {
        'OLLAMA_HOST': endpoint,
        'NO_PROXY': '127.0.0.1',
        'OLLAMA_CONTEXT_LENGTH': '32768',
        'OLLAMA_NO_CLOUD': '1',
        'OLLAMA_KEEP_ALIVE': '30s',
      };
      final processes = <Process>[];
      final exited = <int>{};
      Future<void> start(
        String program,
        List<String> args,
        Map<String, String> environment,
      ) async {
        final process = await Process.start(
          program,
          args,
          workingDirectory: program == 'ollama'
              ? root.parent.path
              : project.path,
          environment: environment,
        );
        processes.add(process);
        unawaited(
          process.exitCode.then<void>((_) {
            exited.add(process.pid);
          }),
        );
        unawaited(process.stdout.drain<void>());
        unawaited(process.stderr.drain<void>());
      }

      final client = HttpClient()
        ..connectionTimeout = const Duration(seconds: 3)
        ..findProxy = (_) => 'DIRECT';
      try {
        await start('ollama', ['serve'], env);
        Json? models;
        for (var i = 0; i < 60; i++) {
          try {
            final req = await client.getUrl(
              Uri.parse('http://$endpoint/api/tags'),
            );
            models =
                jsonDecode(await utf8.decoder.bind(await req.close()).join())
                    as Json;
            break;
          } on SocketException {
            await Future<void>.delayed(const Duration(milliseconds: 250));
          }
        }
        expect(models, isNotNull);
        expect(
          (models!['models'] as List).map((m) => m['name']),
          contains(model),
        );
        const preset = String.fromEnvironment(
          'ROOK_LOG_PRESET',
          defaultValue: 'logs',
        );
        const format = String.fromEnvironment(
          'ROOK_LOG_FORMAT',
          defaultValue: 'text',
        );
        final incident = 'QUEUE_${randomId(4)}';
        final now = DateTime.now().toUtc();
        final secret = 'canary_${randomId(8)}';
        final email = 'tester_${randomId(6)}@example.invalid';
        final latest = now
            .subtract(const Duration(minutes: 5))
            .toIso8601String();
        final log = File('${project.path}/app.log');
        String record(int minutes) {
          final stamp = now
              .subtract(Duration(minutes: minutes))
              .toIso8601String();
          final message = 'queue timeout token=$secret email=$email';
          return switch (format) {
            'jsonl' => jsonEncode({
              'ts': stamp,
              'level': 'error',
              'code': incident,
              'message': message,
            }),
            'kv' => 'code=$incident time=$stamp level=error msg="$message"',
            'custom' =>
              'At $stamp the queue reported error $incident. $message',
            'bracket' => '[$stamp] [ERROR] [$incident] $message',
            'traces' || 'text' => '$stamp ERROR $incident $message',
            _ => throw ArgumentError(format),
          };
        }

        final other = 'DB_${randomId(4)}';
        final earlier = now
            .subtract(const Duration(minutes: 17))
            .toIso8601String();
        final alternate = earlier
            .replaceFirst('T', ' ')
            .replaceFirst('.', ',')
            .replaceFirst('Z', '+0000');
        const traces = format == 'traces' || format == 'custom';
        await log.writeAsString(
          [
            record(45),
            record(5),
            record(25),
            if (traces) ...[
              'java.lang.RuntimeException: $secret',
              '    at queue.Job.execute(Worker.java:123)',
              'Caused by: java.io.IOException: $email',
              '    at queue.Loader.read(Loader.java:13)',
              '    ... 1 more',
              format == 'custom'
                  ? 'Worker at $alternate ERROR: private $secret'
                  : '$alternate ERROR: private $secret',
              'Traceback (most recent call last):',
              '  File "worker.py", line 14, in run',
              '    raise ValueError("$secret")',
              'ValueError: $email',
            ],
            if (format == 'custom') ...[
              'База. Ошибка $other в $earlier. email=$email',
              'Heartbeat info at $latest token=$secret',
              record(25 * 60),
              record(-60),
            ],
          ].join('\n'),
        );
        await File(
          '${root.path}/config.toml',
        ).writeAsString('[agent]\nmodel="ollama/$model"\n');
        await start(
          bin.path,
          ['--port', '0'],
          {...env, 'ROOK_HOME': root.path, 'ROOK_CONFIG_DIR': root.path},
        );
        final addr = File('${root.path}/rookd.addr');
        for (var i = 0; i < 150 && !await addr.exists(); i++) {
          await Future<void>.delayed(const Duration(milliseconds: 100));
        }
        final origin = (await addr.readAsString()).trim();
        expect(origin, matches(RegExp(r'^http://127\.0\.0\.1:\d+$')));
        final api = automationApi(origin), id = scheduleId();
        await api('tasks', {
          'id': id,
          'spec': {
            if (preset == 'structured_logs') 'local_report': 'errors24h',
            'goal': scheduleInstruction(preset, 'app.log', ''),
            'workspace': project.path,
            'timing': 'every 1d',
            'timezone': 'UTC',
            'stance': 'readonly',
            'max_seconds': 150,
            'max_iterations': 2,
            'max_tokens': 100000,
          },
        }, false);
        final sid = (await api(
          'tasks/$id/control',
          'run_now',
          false,
        ))['pending'];
        final watch = Stopwatch()..start();
        Json? last;
        while (watch.elapsed.inSeconds < 165) {
          await Future<void>.delayed(const Duration(seconds: 2));
          final tasks = await api('tasks', null, false) as List;
          last = tasks.single['history'].last as Json;
          if (!['Queued', 'Running', 'RetryWait'].contains(last['status'])) {
            break;
          }
        }
        final transcript =
            (await api('sessions/$sid/transcript', null, false))['items']
                as List;
        final answers = transcript
            .where((e) => e['kind'] == 'assistant')
            .map((e) => e['body'] as String);
        // Completed launches may already be retired by the scheduler.
        final work = last?['status'] == 'Completed'
            ? null
            : await api('work/$sid', null, false) as Json;
        final calls = transcript
            .where((e) => e['kind'] == 'tool-call')
            .map((e) => e['body'].toString())
            .toList();
        final evidence = transcript
            .where((e) => e['kind'] == 'tool-result')
            .map((e) => e['body'].toString())
            .toList();
        printOnFailure(
          'Tool calls: $calls. Results: ${evidence.map((v) => v.length > 240 ? v.substring(0, 240) : v)}',
        );
        printOnFailure(
          'Verification ${work?['verification']}. Status $last. Events ${transcript.map((e) => e["kind"])}. Answers ${answers.toList().reversed.take(2)}',
        );
        expect(last?['status'], 'Completed');
        final result = answers.last.trim();
        expect(calls, hasLength(format == 'custom' ? 2 : 1));
        expect(jsonDecode(calls.first), {
          'path': 'app.log',
          'summary': 'errors_24h',
        });
        if (format == 'custom') {
          expect(jsonDecode(calls.last), {
            'path': 'app.log',
            'projection': 'log_events',
          });
          expect(evidence.first, startsWith('Unsupported log'));
          expect(jsonDecode(evidence.last), {
            'lines': 8,
            'errors': [
              [null, 1, alternate],
              [other, 1, earlier],
              [incident, 3, latest],
            ],
          });
        }
        expect(evidence.last, contains(incident));
        expect(evidence.last, contains(latest));
        expect(jsonEncode(transcript), isNot(contains(secret)));
        expect(jsonEncode(transcript), isNot(contains(email)));
        if (traces) {
          expect(jsonEncode(transcript), isNot(contains('queue.Job.execute')));
          expect(jsonEncode(transcript), isNot(contains('worker.py')));
        }
        expect(
          result,
          [
            if (traces) 'Без кода — случаев: 1, последний: $alternate',
            if (format == 'custom') '$other — случаев: 1, последний: $earlier',
            '$incident — случаев: 3, последний: $latest',
          ].join('\n'),
        );
      } finally {
        for (final p in processes.reversed) {
          if (exited.contains(p.pid)) continue;
          if (p == processes.first && Platform.isWindows) {
            // The test owns this server. Ollama also spawns GPU probes that
            // can outlive a force-terminated parent on Windows.
            final system = Platform.environment['SystemRoot']!;
            final killed = await Process.run('$system/System32/taskkill.exe', [
              '/PID',
              p.pid.toString(),
              '/T',
              '/F',
            ]);
            if (killed.exitCode == 0) {
              await p.exitCode;
              continue;
            }
          }
          if (p == processes.first && processes.length > 1) {
            try {
              final unload = await client.postUrl(
                Uri.parse('http://$endpoint/api/generate'),
              );
              unload.headers.contentType = ContentType.json;
              unload.write(jsonEncode({'model': model, 'keep_alive': 0}));
              await (await unload.close().timeout(
                const Duration(seconds: 10),
              )).drain<void>();
              // Unload is asynchronous. Let Ollama reap its own runner.
              for (var i = 0; i < 40; i++) {
                final req = await client.getUrl(
                  Uri.parse('http://$endpoint/api/ps'),
                );
                final active =
                    jsonDecode(
                          await utf8.decoder.bind(await req.close()).join(),
                        )
                        as Json;
                if ((active['models'] as List).isEmpty) break;
                await Future<void>.delayed(const Duration(milliseconds: 250));
              }
              await Future<void>.delayed(const Duration(seconds: 1));
            } on IOException {
              // The local service may already have exited.
            } on TimeoutException {
              // Continue disposing the isolated server.
            }
          }
          p.kill();
          await p.exitCode;
        }
        client.close(force: true);
        for (var i = 0; i < 30; i++) {
          try {
            if (await root.exists()) await root.delete(recursive: true);
            break;
          } on FileSystemException {
            if (i == 29) rethrow;
            await Future<void>.delayed(const Duration(milliseconds: 200));
          }
        }
      }
    },
    timeout: const Timeout(Duration(minutes: 4)),
  );
}
