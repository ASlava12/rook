import 'dart:convert';
import 'dart:io';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:path/path.dart' as p;
import 'package:rook_app/common.dart';
import 'package:rook_app/memory_space.dart';
import 'package:rook_app/memory_exchange.dart';
import 'package:rook_app/project_inspector.dart';

void main() {
  test(
    'Forget one replica offline without allowing stale restoration',
    () async {
      final dir = await Directory.systemTemp.createTemp('rook-memory-forget');
      addTearDown(() => dir.delete(recursive: true));
      final project = await Directory(p.join(dir.path, 'project')).create();
      Future<MemorySpace> bind() =>
          MemorySpace.bind(project.path, dir.path, mode: 'peer');
      final space = await bind();
      final a = 'a' * 64, b = 'b' * 64;
      String snapshot(int? n, String text) => jsonEncode({
        'version': 1,
        'space': space.id,
        'sequence': ?n,
        'facts': [
          {'text': text, 'tags': []},
          {'text': 'extra-$text', 'tags': []},
        ],
      });
      await space.remember('own');
      await (await space.review(a, snapshot(4, 'old'))).apply();
      await (await space.review(b, snapshot(null, 'legacy'))).apply();
      Future<Json> find(String text) async =>
          (await space.readNotes()).singleWhere((r) => r['text'] == text);
      final old = await find('old');
      await (await space.review(a, snapshot(5, 'current'))).apply();
      await expectLater(space.forgetReplica(old), throwsFormatException);
      final pending = await space.review(a, snapshot(6, 'next'));
      final current = await find('current');
      expect(current['replica_count'], 2);
      await expectLater(
        space.forgetReplica(await find('own')),
        throwsFormatException,
      );
      await space.forgetReplica(current);
      await expectLater(pending.apply(), throwsFormatException);
      final restarted = await bind();
      expect(
        (await restarted.readNotes()).map((r) => r['text']),
        unorderedEquals(['own', 'legacy', 'extra-legacy']),
      );
      for (final n in [null, 4, 5]) {
        await expectLater(
          restarted.review(a, snapshot(n, 'current')),
          throwsFormatException,
        );
      }
      await restarted.forgetReplica(await find('legacy'));
      await expectLater(
        restarted.review(b, snapshot(null, 'legacy')),
        throwsFormatException,
      );
      await (await restarted.review(a, snapshot(6, 'next'))).apply();
      expect(
        (await restarted.readNotes()).map((r) => r['text']),
        unorderedEquals(['own', 'next', 'extra-next']),
      );
    },
  );

  test(
    'A numbered copy refuses rollback and conflicting equal versions',
    () async {
      final dir = await Directory.systemTemp.createTemp('rook-memory-order');
      addTearDown(() => dir.delete(recursive: true));
      final project = await Directory(p.join(dir.path, 'project')).create();
      final space = await MemorySpace.bind(
        project.path,
        dir.path,
        mode: 'peer',
      );
      final peer = 'b' * 64;
      String snapshot(Object? n, String text) => jsonEncode({
        'version': 1,
        'space': space.id,
        'sequence': ?n,
        'facts': [
          {'text': text, 'tags': []},
        ],
      });
      await expectLater(
        space.review(peer, snapshot(null, 'legacy'), automatic: true),
        throwsFormatException,
      );
      await (await space.review(peer, snapshot(null, 'legacy'))).apply();
      await (await space.review(
        peer,
        snapshot(4, 'new'),
        automatic: true,
      )).apply();
      for (final n in [null, 0, -1, 3, 4, 5.5, '5', 9007199254740992]) {
        await expectLater(
          space.review(peer, snapshot(n, 'other')),
          throwsFormatException,
        );
      }
      final duplicate = await space.review(peer, snapshot(4, 'new'));
      expect(duplicate.added, isEmpty);
      expect(duplicate.removed, isEmpty);
      expect((await space.readNotes()).single['text'], 'new');
    },
  );

  test(
    'Note edits survive reopen and refuse stale or foreign changes',
    () async {
      final dir = await Directory.systemTemp.createTemp('rook-memory-changes');
      addTearDown(() => dir.delete(recursive: true));
      final project = await Directory(p.join(dir.path, 'project')).create();
      Future<MemorySpace> bind() => MemorySpace.bind(project.path, dir.path);
      final one = await bind();
      await one.remember('original');
      final stale = (await one.readNotes()).single;
      final two = await bind();
      await two.changeNote(stale, 'edited');
      await expectLater(one.changeNote(stale, null), throwsFormatException);
      await expectLater(
        one.changeNote(stale, 'lost update'),
        throwsFormatException,
      );
      await one.remember('original');
      await one.remember('edited');
      final notes = await two.readNotes();
      expect(
        notes.map((n) => n['text']),
        unorderedEquals(['original', 'edited']),
      );
      final current = notes.firstWhere((n) => n['text'] == 'edited');
      await expectLater(
        one.changeNote(current, 'original'),
        throwsFormatException,
      );
      await expectLater(
        one.changeNote({...current, 'note_id': '../other'}, null),
        throwsFormatException,
      );
      await one.changeNote(current, null);
      expect((await two.readNotes()).single['text'], 'original');
      await expectLater(
        two.changeNote(current, 'revive'),
        throwsFormatException,
      );
      final previous = (await one.readNotes()).single;
      await one.changeNote(previous, null);
      await two.remember('original');
      await expectLater(one.changeNote(previous, null), throwsFormatException);
      expect((await one.readNotes()).single['text'], 'original');
    },
  );

  test(
    'local memory refuses transport and a peer validates a snapshot before writing',
    () async {
      final dir = await Directory.systemTemp.createTemp('rook-memory-policy');
      addTearDown(() => dir.delete(recursive: true));
      final project = await Directory(p.join(dir.path, 'project')).create();
      final local = await MemorySpace.bind(project.path, dir.path);
      final shared = await MemorySpace.bind(
        project.path,
        dir.path,
        id: 'work',
        mode: 'peer',
      );
      final peer = 'a' * 64;
      final data = {
        'space': 'work',
        'version': 1,
        'facts': [
          {'text': 'valid', 'tags': []},
        ],
      };
      expect(() => MemoryTransfer(local), throwsFormatException);
      await expectLater(
        local.review(peer, jsonEncode(data)),
        throwsFormatException,
      );
      await expectLater(
        local.snapshot(ProjectMemory('', project.path)),
        throwsFormatException,
      );
      await expectLater(
        shared.snapshot(ProjectMemory('', dir.path)),
        throwsFormatException,
      );
      for (final invalid in [
        {...data, 'space': 'personal'},
        {...data, 'version': 2},
        {
          ...data,
          'facts': [
            {
              'text': 'valid',
              'tags': [12],
            },
          ],
        },
        {
          ...data,
          'facts': [
            {'text': 'a' * 65537, 'tags': []},
          ],
        },
      ]) {
        await expectLater(
          shared.review(peer, jsonEncode(invalid)),
          throwsFormatException,
        );
      }
      await expectLater(
        shared.review('../path', jsonEncode(data)),
        throwsFormatException,
      );
      expect(await Directory(shared.directory).exists(), isFalse);
    },
  );

  test(
    'legacy bindings, deduplication, separate workspaces, replicas and mode changes',
    () async {
      final dir = await Directory.systemTemp.createTemp('rook-memory');
      addTearDown(() => dir.delete(recursive: true));
      Future<String> create(String name) async =>
          (await Directory(p.join(dir.path, name)).create()).path;
      final work = await create('work'),
          personal = await create('personal'),
          data = await create('data');
      final config = File(p.join(dir.path, 'spaces.json'));
      final settings = [
        {'id': 'office', 'mode': 'peer', 'workspace': work, 'directory': data},
        {
          'id': 'private',
          'mode': 'local',
          'workspace': personal,
          'directory': data,
        },
      ];
      Future<void> save() async {
        await config.writeAsString(jsonEncode({'spaces': settings}));
      }

      await save();
      final a = (await MemorySpace.configured(work, config: config.path))!;
      final b = (await MemorySpace.configured(personal, config: config.path))!;
      await a.remember('Рабочий документ');
      await a.remember('Рабочий документ');
      await b.remember('Private');
      expect((await a.readNotes()).single['text'], 'Рабочий документ');
      expect((await b.readNotes()).single['text'], 'Private');
      for (final space in [a, b]) {
        final copy = await Directory(
          p.join(space.directory, 'replicas'),
        ).create();
        await File(
          p.join(copy.path, '${spaceDigest("remote")}.json'),
        ).writeAsString(
          jsonEncode({
            'facts': [
              {
                'text': 'remote',
                'tags': ['x'],
              },
            ],
          }),
        );
      }
      expect((await b.readNotes()).single['text'], 'Private');
      expect((await a.readNotes()).map((e) => e['text']), contains('remote'));
      settings.first['mode'] = 'local';
      await save();
      final switched = (await MemorySpace.configured(
        work,
        config: config.path,
      ))!;
      expect(await switched.readNotes(), isEmpty);
      expect(switched.directory, isNot(a.directory));
      await expectLater(MemorySpace.bind(work, work), throwsFormatException);
      settings.last['workspace'] = work;
      await save();
      await expectLater(
        MemorySpace.configured(work, config: config.path),
        throwsFormatException,
      );
    },
  );
  test('never follows a linked notes folder', () async {
    final dir = await Directory.systemTemp.createTemp('rook-link');
    addTearDown(() => dir.delete(recursive: true));
    final root = await Directory(p.join(dir.path, 'work')).create();
    final space = await MemorySpace.bind(root.path, dir.path);
    await Directory(space.directory).create(recursive: true);
    final link = await Link(p.join(space.directory, 'notes')).create(root.path);
    addTearDown(() => link.delete());
    await expectLater(space.remember('forbidden'), throwsFormatException);
    await expectLater(space.readNotes(), throwsFormatException);
    expect(await root.list().toList(), isEmpty);
  });
  testWidgets('browse links, go back, search and insert only a citation', (
    t,
  ) async {
    final requests = <Json>[];
    Inspection? answer;
    Future<Json> read(Json req) async {
      requests.add(req);
      final node = req['node'];
      return {
        'files': 2,
        'edges': 1,
        'total': 1,
        'items': [
          if (node == null)
            {
              'path': 'guide.md',
              'kind': 'file',
              'incoming': 0,
              'outgoing': 1,
              'symbols': 0,
              'text': '',
            }
          else
            {'path': 'driver.c', 'kind': 'out', 'line': 3, 'text': 'link'},
        ],
      };
    }

    await t.pumpWidget(
      MaterialApp(
        home: Builder(
          builder: (c) => Scaffold(
            body: TextButton(
              onPressed: () async {
                answer = await showDialog<Inspection>(
                  context: c,
                  builder: (_) => Dialog(child: GraphBrowser(read: read)),
                );
              },
              child: const Text('browse'),
            ),
          ),
        ),
      ),
    );
    await t.tap(find.text('browse'));
    await t.pumpAndSettle();
    await t.enterText(find.byType(TextField), 'guide');
    await t.tap(find.byTooltip('Искать'));
    await t.pumpAndSettle();
    expect(requests.last['query'], 'guide');
    await t.tap(find.text('guide.md'));
    await t.pumpAndSettle();
    expect(requests.last['node'], 'guide.md');
    expect(find.text('driver.c'), findsOneWidget);
    await t.tap(find.byTooltip('Назад'));
    await t.pumpAndSettle();
    expect(requests.last['query'], 'guide');
    await t.tap(find.text('guide.md'));
    await t.pumpAndSettle();
    await t.tap(find.byTooltip('В черновик'));
    await t.pumpAndSettle();
    expect(jsonDecode(answer!.draft!), 'guide.md:3 → driver.c (link)');
    expect(answer!.path, isNull);
  });
}
