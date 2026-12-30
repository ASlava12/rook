// Run explicitly with flutter test integration/journal_restart_test.dart
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/chat_history.dart';
import 'package:rook_app/journal.dart';
import 'package:rook_app/history_search.dart';
import 'package:rook_app/model_picker.dart';
import 'package:rook_app/local_api.dart';
import 'package:rook_app/modules.dart';

import 'package:rook_app/memory_space.dart';

Future<void> checkInspector(String base, Directory workspace) async {
  final dir = await workspace.resolveSymbolicLinks();
  await File('$dir/guide.md').writeAsString('# Guide\n[code](driver.c)\n');
  await File('$dir/driver.c').writeAsString(
    '#include "driver.h"\nint launch_widget(void) { return 1; }\n',
  );
  await File('$dir/driver.h').writeAsString('int launch_widget(void);\n');
  Future<Json> graph(Json selection) async => await localRequest(
    base,
    'project/graph',
    post: {'workspace': dir, 'selection': selection},
  );
  final overview = await graph({});
  expect(overview['files'], greaterThanOrEqualTo(3));
  final links = (await graph({'node': 'driver.c'}))['items'] as List;
  expect(
    links.any(
      (e) => e['kind'] == 'in' && e['path'] == 'guide.md' && e['line'] == 2,
    ),
    isTrue,
  );
  expect(
    links.any(
      (e) => e['kind'] == 'out' && e['path'] == 'driver.h' && e['line'] == 1,
    ),
    isTrue,
  );
  expect(links.any((e) => e['kind'] == 'symbol' && e['line'] == 2), isTrue);
  expect((await graph({'query': 'launch_widget'}))['items'], isNotEmpty);
  await File('$dir/new.md').writeAsString('rareword743');
  expect(
    (await graph({
      'query': 'rareword743',
      'refresh': true,
    }))['items'].single['path'],
    'new.md',
  );
  await expectLater(graph({'node': '../outside'}), throwsException);
  for (var i = 0; i < 42; i++) {
    await File('$dir/page$i.md').writeAsString('# Section $i');
  }
  final page = await graph({'refresh': true});
  final rest = await graph({'offset': 40});
  expect(page['items'], hasLength(40));
  expect({
    for (final row in [...page['items'], ...rest['items']]) row['path'],
  }, hasLength(page['total']));
  await expectLater(graph({'query': 'x' * 257}), throwsException);
  final memory = ProjectMemory(base, dir);
  await memory.remember('fact in this workspace');
  expect((await memory.facts()).single['text'], 'fact in this workspace');
  final child = await Directory('$dir/child').create();
  expect(await ProjectMemory(base, child.path).facts(), isEmpty);
}

const objective = 'Save indigo once and check it';

class _RealHttp extends HttpOverrides {}

Future<void> checkMcp(
  Directory home,
  Directory workspace,
  String session,
  Json task,
) async {
  final cli = File('../target/debug/rook.exe').absolute;
  final child = await Process.start(
    cli.path,
    [
      '-C',
      workspace.absolute.path,
      'mcp',
      'serve',
      '--tasks',
      session,
      '--task-code',
    ],
    workingDirectory: workspace.path,
    environment: {
      'ROOK_HOME': home.absolute.path,
      'ROOK_CONFIG_DIR': home.absolute.path,
    },
  );
  final stdout = child.stdout
      .transform(utf8.decoder)
      .transform(const LineSplitter())
      .toList();
  final stderr = child.stderr.transform(utf8.decoder).join();
  try {
    void rpc(int id, String method, Json params) {
      child.stdin.writeln(
        jsonEncode({
          'jsonrpc': '2.0',
          'id': id,
          'method': method,
          'params': params,
        }),
      );
    }

    rpc(1, 'initialize', {});
    child.stdin.writeln(
      jsonEncode({'jsonrpc': '2.0', 'method': 'notifications/initialized'}),
    );
    rpc(2, 'tools/list', {});
    rpc(3, 'tools/call', {
      'name': 'task_progress',
      'arguments': {'open_only': true},
    });
    rpc(4, 'tools/call', {
      'name': 'task_code',
      'arguments': {
        'code':
            'emit(review_state()); emit(goal_event()); emit(step_kind(next_open())); emit(step(3)); emit(result_id(1)); emit(result_status(1));',
      },
    });
    await child.stdin.close();
    final rc = await child.exitCode.timeout(const Duration(seconds: 15));
    expect(rc, 0, reason: await stderr);
    final replies = {
      for (final line in await stdout)
        jsonDecode(line)['id']: jsonDecode(line)['result'],
    };
    expect(
      (replies[2]['tools'] as List).map((tool) => tool['name']),
      unorderedEquals(['task_progress', 'task_code']),
    );
    Json content(int id) {
      final response = replies[id];
      expect(response['isError'], false, reason: response.toString());
      final body = response['content'][0]['text'] as String;
      expect(body, isNot(contains(objective)));
      expect(body, isNot(contains('notes.txt')));
      return jsonDecode(body) as Json;
    }

    final view = content(3);
    expect(view['review_state'], 'none_recorded');
    expect(view['turn'], task['turn']);
    expect(view['revision'], task['revision']);
    expect(view['evidence'], task['evidence']);
    expect(view['next_step'], 1);
    expect(
      view['steps'],
      (task['steps'] as List).where((row) => row['done'] == false).toList(),
    );
    final code = content(4);
    expect(code['review_state'], 'none_recorded');
    expect(code['preview']['marks'], isEmpty);
    expect(code['lines'], [
      'none_recorded',
      task['evidence']['goal_event'].toString(),
      'requirement',
      'Check newline',
      task['evidence']['results'][0]['result_id'].toString(),
      'returned',
    ]);
  } finally {
    child.kill();
    await child.exitCode;
  }
}

Future<Map<String, Json>> restart() async {
  final exe = File('../target/debug/rookd.exe').absolute;
  final home = await Directory('../target').createTemp('rook-journal-');
  final workspace = await Directory('${home.path}/project').create();
  final saved = File('${workspace.path}/notes.txt');
  final address = File('${home.path}/rookd.addr');
  final provider = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
  final waiting = Completer<void>();
  final seen = <String>[];
  final actions = <(String, Json)>[
    (
      'plan',
      {
        'steps': [
          {'kind': 'requirement', 'step': 'Keep format'},
          {'step': 'Save indigo'},
          {'kind': 'assumption', 'step': 'Check newline'},
        ],
      },
    ),
    ('write_file', {'path': 'notes.txt', 'content': 'indigo\n'}),
    (
      'plan',
      {
        'revision': 1,
        'marks': [
          {'index': 2, 'done': true},
        ],
      },
    ),
  ];
  provider.listen((request) async {
    final body = jsonDecode(await utf8.decoder.bind(request).join());
    final i = seen.length;
    seen.add(body['messages'].last['role']);
    if (i >= actions.length) {
      if (!waiting.isCompleted) waiting.complete();
      return;
    }
    final (tool, args) = actions[i];
    final frame = {
      'choices': [
        {
          'index': 0,
          'delta': {
            'tool_calls': [
              {
                'index': 0,
                'id': 'a$i',
                'type': 'function',
                'function': {'name': tool, 'arguments': jsonEncode(args)},
              },
            ],
          },
          'finish_reason': 'tool_calls',
        },
      ],
    };
    request.response.headers.contentType = ContentType('text', 'event-stream');
    request.response.write('data: ${jsonEncode(frame)}\n\ndata: [DONE]\n\n');
    await request.response.close();
  });
  Process? process;
  final log = StringBuffer();
  Future<String> start() async {
    if (await address.exists()) await address.delete();
    final p = await Process.start(
      exe.path,
      ['--port', '0'],
      workingDirectory: workspace.path,
      environment: {
        'ROOK_HOME': home.absolute.path,
        'ROOK_CONFIG_DIR': home.absolute.path,
      },
    );
    process = p;
    p.stderr.transform(utf8.decoder).listen(log.write);
    p.stdout.transform(utf8.decoder).listen(log.write);
    for (int i = 0; i < 150; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 100));
      if (await address.exists()) {
        final addr = (await address.readAsString()).trim();
        if (RegExp(r'^http://127\.0\.0\.1:\d+$').hasMatch(addr)) return addr;
      }
    }
    throw StateError('daemon startup failed $log');
  }

  Future<void> stop() async {
    final p = process;
    if (p == null) return;
    p.kill();
    await p.exitCode.timeout(const Duration(seconds: 10));
    process = null;
  }

  try {
    await File('${home.path}/config.toml').writeAsString('''
[mcp_connections]
apps_enabled=true
[[mcp]]
name="fixture"
command="${Platform.isWindows ? 'python' : 'python3'}"
args=[${jsonEncode(File('../crates/rook-core/tests/fixtures/mcp_apps.py').absolute.path)},${jsonEncode('${home.absolute.path}/calls')},"controls"]
[agent]
model="local"
turn_checklist=true
[transcript]
page_entries=4
[models.local]
api="openai"
model="mock"
url="http://127.0.0.1:${provider.port}/v1"
proxy="direct"
''');
    final base = await start();
    await checkInspector(base, workspace);
    final socket = await WebSocket.connect(
      Uri.parse(base)
          .replace(
            scheme: 'ws',
            path: '/api/chat',
            queryParameters: {
              'live_snapshots': 'true',
              'workspace': workspace.absolute.path,
            },
          )
          .toString(),
      customClient: HttpClient()..findProxy = (_) => 'DIRECT',
    );
    String? sid;
    final events = <String>[];
    final closed = Completer<void>();
    socket.listen(
      (data) {
        final e = jsonDecode(data);
        events.add(e['type']);
        if (e['type'] == 'started') sid = e['session'];
        if (e['type'] == 'approval' && e['tool'] == 'write_file') {
          socket.add(
            jsonEncode({'type': 'approval', 'id': e['id'], 'decision': 'once'}),
          );
        }
        if (['failed', 'done', 'error', 'cancelled'].contains(e['type']) &&
            !closed.isCompleted) {
          closed.completeError(StateError('$e $seen'));
        }
      },
      onDone: () {
        if (!closed.isCompleted) closed.complete();
      },
      onError: (_) {
        if (!closed.isCompleted) closed.complete();
      },
    );
    socket.add(
      jsonEncode({
        'type': 'prompt',
        'session': null,
        'text': objective,
        'id': randomId(),
        'options': {},
      }),
    );
    await Future.any([waiting.future, closed.future]).timeout(
      const Duration(seconds: 24),
      onTimeout: () => throw StateError('$seen $events $log'),
    );
    expect(sid, isNotNull);
    expect(await saved.readAsString(), 'indigo\n');
    final path = 'sessions/$sid';
    final before = await localRequest(base, '$path/tasks');
    expect(before['revision'], 2);
    await stop();
    final next = await start();
    final task = await localRequest(next, '$path/tasks') as Json;
    expect(task['turn'], before['turn']);
    expect(task['steps'], before['steps']);
    expect(task['evidence'], before['evidence']);
    expect(task['status'], 'interrupted');
    await checkMcp(home, workspace, sid!, task);
    expect(seen.length, 4);
    final evidence = task['evidence'];
    final result = (evidence['results'] as List).single;
    expect(result['kind'], 'file_change');
    expect(result['failed'], false);
    final captured = {'tasks': task};
    for (final id in [evidence['goal_event'], result['result_id']]) {
      final route = 'history/$id?offset=0';
      captured[route] = await localRequest(next, '$path/$route') as Json;
    }
    final search = Uri(
      path: 'history/search',
      queryParameters: {'q': objective},
    ).toString();
    final matches = await localRequest(next, '$path/$search') as Json;
    captured[search] = matches;
    final hit = (matches['hits'] as List).cast<Json>().firstWhere(
      (h) => h['seq'] == evidence['goal_event'],
    );
    expect(hit['snippet'], contains(objective));
    expect(hit['offset'], 0);
    final chatId = sid!;
    final initial = await sessionChoice(next, chatId);
    final choice = <String, dynamic>{
      'id': randomId(),
      'expected_revision': initial['revision'],
      'model': 'local',
      'effort': 'medium',
    };
    final ack = await sessionChoice(next, chatId, choice: choice);
    expect(await sessionChoice(next, chatId, choice: choice), ack);
    final updated = await sessionChoice(next, chatId);
    expect(updated['pending'], true);
    expect(updated['selected_effort'], 'medium');
    expect(updated['selected'], 'local');
    await expectLater(
      sessionChoice(
        next,
        chatId,
        choice: {...choice, 'id': randomId(), 'effort': 'low'},
      ),
      throwsA(isA<Exception>()),
    );
    expect(await sessionChoice(next, chatId), updated);
    final rows = await localRequest(next, 'sessions?tree=true');
    final requests = <String>[];
    final history = ChatHistory((route) async {
      requests.add(route);
      return await localRequest(next, '$path/$route') as Json;
    });
    await history.older();
    expect(history.more, isTrue);
    expect(history.saved.where((line) => line.user), isEmpty);
    for (int i = 0; i < 20 && history.more; i++) {
      await history.older();
      expect(history.failure, isNull);
    }
    expect(history.more, isFalse);
    expect(requests.length, greaterThan(4));
    expect(requests.toSet().length, requests.length);
    final project = projectSessions(
      (rows['items'] as List).cast<Json>(),
      workspace.absolute.path,
    );
    expect(bookmarkedSession(project, sid), sid);
    expect(
      bookmarkedSession(projectSessions(project, home.absolute.path), sid),
      isNull,
    );
    expect(history.saved.where((line) => line.user).single.body, objective);
    final client = await WebSocket.connect(
      Uri.parse(next)
          .replace(
            scheme: 'ws',
            path: '/api/chat',
            queryParameters: {
              'live_snapshots': 'true',
              'workspace': workspace.absolute.path,
            },
          )
          .toString(),
      customClient: HttpClient()..findProxy = (_) => 'DIRECT',
    );
    try {
      client.add(jsonEncode({'type': 'attach', 'session': sid}));
      final attached = await client
          .map((e) => jsonDecode(e))
          .firstWhere((e) => e['type'] == 'attached')
          .timeout(const Duration(seconds: 5));
      expect(attached['session'], sid);
      expect(attached['running'], false);
      expect(seen.length, 4);
    } finally {
      await client.close();
    }
    Future<Json> send(Json body) => moduleRequest(next, chatId, body);
    final list = await send({'action': 'forms', 'offset': 0});
    final descriptor = (list['items'] as List).cast<Json>().singleWhere(
      (e) => e['server'] == 'fixture',
    );
    final form = await send({'action': 'bind_form', ...descriptor});
    expect(form.containsKey('html'), isFalse);
    expect(form['fields'], isNull);
    final controls = (form['controls'] as List).cast<Json>();
    expect(
      controls.singleWhere((f) => f['name'] == 'target').containsKey('default'),
      isFalse,
    );
    final args = formValues(controls, {
      'label': 'desktop',
      'target': 'local',
      'labels': '["a","b"]',
      'preview': 'false',
      'limit': '3',
    });
    await expectLater(
      send({
        'action': 'prepare',
        'tool': descriptor['tool'],
        'app': form['app'],
        'arguments': {...args, 'limit': 11},
      }),
      throwsException,
    );
    final pending = await send({
      'action': 'prepare',
      'tool': descriptor['tool'],
      'app': form['app'],
      'arguments': args,
    });
    final callLog = File('${home.path}/calls');
    expect(callLog.existsSync(), isFalse);
    final confirm = <String, dynamic>{
      'action': 'confirm',
      'app': form['app'],
      'nonce': pending['nonce'],
      'approved': true,
    };
    expect((await send(confirm))['isError'], false);
    await expectLater(send(confirm), throwsException);
    expect(jsonDecode(callLog.readAsLinesSync().single)['arguments'], args);
    expect(
      (await send({'action': 'close', 'app': form['app']}))['closed'],
      true,
    );
    return captured;
  } finally {
    await stop();
    await provider.close(force: true);
    await home.delete(recursive: true);
  }
}

void main() {
  testWidgets('Windows crash after durable write preserves journal and goal', (
    t,
  ) async {
    final pages = await t.runAsync(
      () => HttpOverrides.runWithHttpOverrides(restart, _RealHttp()),
    );
    if (pages == null) throw StateError('Missing restart snapshot');
    await t.pumpWidget(
      MaterialApp(
        home: Scaffold(body: TaskJournal(read: (route) async => pages[route])),
      ),
    );
    await t.pumpAndSettle();
    expect(find.text('Прервано'), findsOneWidget);
    expect(find.text(objective), findsOneWidget);
    expect(find.text('План · отмечено 1 из 3'), findsOneWidget);
    final result = find.textContaining('Изменение файла · получен ответ');
    await t.scrollUntilVisible(
      result,
      150,
      scrollable: find
          .descendant(
            of: find.byType(ListView),
            matching: find.byType(Scrollable),
          )
          .first,
    );
    await t.tap(result);
    await t.pumpAndSettle();
    expect(find.textContaining('недоступна.'), findsNothing);
    expect(find.textContaining('notes.txt'), findsOneWidget);
    await t.pumpWidget(
      MaterialApp(
        home: Scaffold(body: HistorySearch((route) async => pages[route])),
      ),
    );
    await t.pumpAndSettle();
    await t.enterText(find.byType(TextField), objective);
    await t.tap(find.byTooltip('Найти'));
    await t.pumpAndSettle();
    await t.tap(find.textContaining(objective).last);
    await t.pumpAndSettle();
    expect(
      find.descendant(
        of: find.byType(AlertDialog),
        matching: find.text(objective),
      ),
      findsOneWidget,
    );
  });
}
