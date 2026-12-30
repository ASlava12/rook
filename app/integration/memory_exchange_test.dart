import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:path/path.dart' as p;
import 'package:rook_app/common.dart';
import 'package:rook_app/memory_exchange.dart';
import 'package:rook_app/memory_space.dart';

class Fixture extends ProjectMemory {
  Fixture(String dir) : super('', dir);
  @override
  Future<List<Json>> facts() async => [
    {
      'scope': {'kind': 'project', 'path': workspace},
      'text': 'Факт проекта',
      'tags': ['a'],
      'source': 'never export provenance',
    },
    {
      'scope': {'kind': 'global'},
      'text': 'global secret',
      'tags': [],
    },
    {
      'scope': {'kind': 'project', 'path': p.dirname(workspace)},
      'text': 'ancestor secret',
      'tags': [],
    },
  ];
}

void main() {
  test(
    'Duplex updates isolated replicas, preserving concurrent edits and deletions',
    () async {
      final dir = await Directory.systemTemp.createTemp('rook-memory-');
      addTearDown(() => dir.delete(recursive: true));
      Future<Directory> folder(String name) async =>
          Directory(p.join(dir.absolute.path, name)).create();
      final a = await folder('a'), b = await folder('b');
      final store = await folder('store');
      final sender = await MemorySpace.bind(
        a.absolute.path,
        store.path,
        id: 'work',
        mode: 'peer',
      );
      final receiver = await MemorySpace.bind(
        b.absolute.path,
        store.path,
        id: 'work',
        mode: 'peer',
      );
      MemoryTransfer connect(MemorySpace space, String profile) =>
          MemoryTransfer(
            space,
            executable:
                Platform.environment['ROOK_TEST_BRIDGE'] ??
                File('bridge/target/release/rook-bridge.exe').absolute.path,
            environment: {
              'ROOK_CONFIG_DIR': p.join(dir.absolute.path, profile),
            },
          );
      final left = connect(sender, 'left'), right = connect(receiver, 'right');
      addTearDown(left.close);
      addTearDown(right.close);
      final udp = await RawDatagramSocket.bind(InternetAddress.loopbackIPv4, 0);
      final network = '--lan=127.0.0.1:${udp.port}';
      udp.close();
      final leftId = await left.identity(network),
          rightId = await right.identity(network);

      final leftGrant = await left.peers(leftId).trust(rightId, 'B');
      final rightGrant = await right.peers(rightId).trust(leftId, 'A');
      await sender.remember('Independent A');
      await receiver.remember('Independent B');
      final ready = Completer<void>();
      final fromB = <ReplicaUpdate>[], fromA = <ReplicaUpdate>[];
      final host = left.synchronize(
        leftGrant,
        network,
        duplex: DuplexRole.host,
        publish: Fixture(sender.root),
        interval: const Duration(milliseconds: 600),
        listening: () {
          if (!ready.isCompleted) ready.complete();
        },
        report: (_) {},
        validate: () async {},
        received: fromB.add,
      );
      await ready.future.timeout(const Duration(seconds: 8));
      final join = right.synchronize(
        rightGrant,
        network,
        duplex: DuplexRole.join,
        publish: Fixture(receiver.root),
        interval: const Duration(milliseconds: 1800),
        report: (_) {},
        validate: () async {},
        received: fromA.add,
      );
      Future<void> cycle(int n) async {
        for (
          var i = 0;
          i < 200 && (fromA.length < n || fromB.length < n);
          i++
        ) {
          await Future<void>.delayed(const Duration(milliseconds: 50));
        }
        expect(fromA.length, greaterThanOrEqualTo(n));
        expect(fromB.length, greaterThanOrEqualTo(n));
      }

      try {
        await cycle(1);
        expect(
          fromA.first.added.map((r) => r['text']),
          unorderedEquals(['Факт проекта', 'Independent A']),
        );
        expect(
          fromB.first.added.map((r) => r['text']),
          unorderedEquals(['Факт проекта', 'Independent B']),
        );
        final ownA = (await sender.readNotes(ownedOnly: true)).single;
        final ownB = (await receiver.readNotes(ownedOnly: true)).single;
        await Future.wait([
          sender.changeNote(ownA, 'New A'),
          receiver.changeNote(ownB, null),
        ]);
        await cycle(2);
        expect(fromA[1].removed.single['text'], 'Independent A');
        expect(fromA[1].added.single['text'], 'New A');
        expect(fromB[1].removed.single['text'], 'Independent B');
        expect(fromB[1].added, isEmpty);
        await cycle(3);
        for (final result in [fromA[2], fromB[2]]) {
          expect(result.added, isEmpty);
          expect(result.removed, isEmpty);
        }
      } finally {
        left.stopSync();
        right.stopSync();
        await Future.wait([host, join]);
      }
      expect((await sender.readNotes(ownedOnly: true)).single['text'], 'New A');
      expect(await receiver.readNotes(ownedOnly: true), isEmpty);
      for (final space in [sender, receiver]) {
        expect(
          (await space.readNotes()).map((r) => r['text']),
          unorderedEquals(['New A', 'Факт проекта']),
        );
      }
    },
    timeout: const Timeout(Duration(seconds: 55)),
  );
  test(
    'Two isolated Windows profiles transfer only owned facts and review replica changes offline',
    () async {
      final dir = await Directory.systemTemp.createTemp('rook-memory-');
      addTearDown(() => dir.delete(recursive: true));
      Future<Directory> folder(String name) async =>
          Directory(p.join(dir.absolute.path, name)).create();
      final a = await folder('a'), b = await folder('b');
      final store = await folder('store');
      final sender = await MemorySpace.bind(
        a.absolute.path,
        store.path,
        id: 'work',
        mode: 'peer',
      );
      final receiver = await MemorySpace.bind(
        b.absolute.path,
        store.path,
        id: 'work',
        mode: 'peer',
      );
      MemoryTransfer connect(MemorySpace space, String profile) =>
          MemoryTransfer(
            space,
            executable:
                Platform.environment['ROOK_TEST_BRIDGE'] ??
                File('bridge/target/release/rook-bridge.exe').absolute.path,
            environment: {
              'ROOK_CONFIG_DIR': p.join(dir.absolute.path, profile),
            },
          );
      final left = connect(sender, 'left'), right = connect(receiver, 'right');
      addTearDown(left.close);
      addTearDown(right.close);
      final udp = await RawDatagramSocket.bind(InternetAddress.loopbackIPv4, 0);
      final network = '--lan=127.0.0.1:${udp.port}';
      udp.close();
      final leftId = await left.identity(network),
          rightId = await right.identity(network);
      expect(leftId, isNot(rightId));
      expect(await left.identity('--internet'), isNot(leftId));
      const relayOnly = '--relay-only=https://127.0.0.1:4443';
      final strictId = await left.identity(relayOnly);
      expect(strictId, isNot(leftId));
      expect(
        strictId,
        isNot(await left.identity('--relay=https://127.0.0.1:4443')),
      );
      expect(
        strictId,
        isNot(await left.identity('--relay-only=https://127.0.0.1:4444')),
      );
      expect(await left.identity(network), leftId);
      await sender.remember('Личная запись проекта');
      await receiver.remember('Offline B');
      final raw = await sender.snapshot(Fixture(sender.root));
      expect(raw, isNot(contains('secret')));
      expect(raw, isNot(contains('provenance')));
      expect(raw, isNot(contains(sender.root)));
      final leftGrant = await left.peers(leftId).trust(rightId, 'B');
      final rightGrant = await right.peers(rightId).trust(leftId, 'A');
      await expectLater(
        left.exchange(leftGrant, relayOnly, snapshot: raw),
        throwsFormatException,
      );
      // Notify B that A revoked C without transferring facts. B retains
      // authority over its own relationship with C.
      final third = connect(sender, 'third');
      addTearDown(third.close);
      final thirdId = await third.identity(network);
      final ac = await left.peers(leftId).trust(thirdId, 'C on A');
      final bc = await right.peers(rightId).trust(thirdId, 'C on B');
      await ac.revoke(retainNotice: true);
      final archived = (await left.peers(leftId).withdrawals()).single;
      final noticeReady = Completer<void>();
      final sentNotice = left.sendWithdrawal(
        leftGrant,
        network,
        archived,
        ready: noticeReady.complete,
      );
      await noticeReady.future.timeout(const Duration(seconds: 8));
      final match = await right.receiveWithdrawal(rightGrant, network);
      await sentNotice;
      expect(match!.peer, thirdId);
      expect(match.name, 'C on B');
      await bc.check();
      expect((await receiver.readNotes()).single['text'], 'Offline B');
      await match.revoke(reportedBy: rightGrant);
      await expectLater(bc.check(), throwsFormatException);
      expect(await right.peers(rightId).withdrawals(), isEmpty);
      // A notice request cannot obtain a project snapshot by mistake.
      final wrongScope = Completer<void>();
      var released = false;
      final denied = expectLater(
        left.exchange(
          leftGrant,
          network,
          ready: wrongScope.complete,
          current: () async {
            released = true;
            return raw;
          },
        ),
        throwsFormatException,
      );
      await wrongScope.future.timeout(const Duration(seconds: 8));
      await Future.wait([
        denied,
        expectLater(
          right.receiveWithdrawal(rightGrant, network),
          throwsFormatException,
        ),
      ]);
      expect(released, isFalse);
      final stale = Completer<void>();
      final cancelled = expectLater(
        left.sendWithdrawal(
          leftGrant,
          network,
          archived,
          ready: stale.complete,
        ),
        throwsFormatException,
      );
      await stale.future.timeout(const Duration(seconds: 8));
      await archived.forget();
      await Future.wait([
        cancelled,
        expectLater(
          right.receiveWithdrawal(rightGrant, network),
          throwsFormatException,
        ),
      ]);
      expect(await left.peers(leftId).withdrawals(), isEmpty);
      final started = Completer<void>();
      final served = left.exchange(
        leftGrant,
        network,
        snapshot: raw,
        ready: () => started.complete(),
      );
      final pair = await Future.wait([
        served,
        () async {
          await started.future.timeout(const Duration(seconds: 8));
          return right.exchange(rightGrant, network);
        }(),
      ], eagerError: true);
      expect(pair.last, raw);
      final update = await receiver.review(leftId, pair.last);
      expect(update.added, hasLength(2));
      expect((await receiver.readNotes()).single['text'], 'Offline B');
      await rightGrant.whileCurrent(update.apply);
      expect((await receiver.readNotes()).length, 3);
      final outgoing = await receiver.snapshot(Fixture(receiver.root));
      expect(outgoing, isNot(contains('Личная запись проекта')));
      await sender.remember('Offline A');
      final newer = await receiver.review(
        leftId,
        await sender.snapshot(Fixture(sender.root)),
      );
      final empty = await receiver.review(
        leftId,
        jsonEncode({
          'version': 1,
          'space': 'work',
          'sequence': 100,
          'facts': [],
        }),
      );
      expect(newer.added.single['text'], 'Offline A');
      expect(empty.removed, hasLength(2));
      await receiver.remember('Offline B again');
      await rightGrant.whileCurrent(newer.apply);
      await expectLater(empty.apply(), throwsFormatException);
      expect(
        (await receiver.readNotes()).map((e) => e['text']),
        containsAll(['Offline A', 'Offline B', 'Offline B again']),
      );
      expect(await receiver.readNotes(ownedOnly: true), hasLength(2));
      Future<ReplicaUpdate> reconnect() async {
        final data = await sender.snapshot(Fixture(sender.root));
        expect(data, isNot(contains('note_id')));
        expect(data, isNot(contains('revision')));
        final ready = Completer<void>();
        final sent = left.exchange(
          leftGrant,
          network,
          snapshot: data,
          ready: ready.complete,
        );
        await ready.future.timeout(const Duration(seconds: 8));
        final received = await right.exchange(rightGrant, network);
        await sent;
        return receiver.review(leftId, received);
      }

      final replica = (await receiver.readNotes()).firstWhere(
        (e) => e['text'] == 'Offline A',
      );
      await expectLater(
        receiver.changeNote(replica, null),
        throwsFormatException,
      );
      final original = (await sender.readNotes()).firstWhere(
        (e) => e['text'] == 'Offline A',
      );
      await sender.changeNote(original, 'Corrected A');
      final edited = await reconnect();
      expect(edited.added.single['text'], 'Corrected A');
      expect(edited.removed.single['text'], 'Offline A');
      expect(
        (await receiver.readNotes()).map((e) => e['text']),
        contains('Offline A'),
      );
      await rightGrant.whileCurrent(edited.apply);
      final corrected = (await sender.readNotes()).firstWhere(
        (e) => e['text'] == 'Corrected A',
      );
      await sender.changeNote(corrected, null);
      final deleted = await reconnect();
      expect(deleted.added, isEmpty);
      expect(deleted.removed.single['text'], 'Corrected A');
      await rightGrant.whileCurrent(deleted.apply);
      final remaining = (await receiver.readNotes()).map((e) => e['text']);
      expect(remaining, containsAll(['Offline B', 'Offline B again']));
      expect(remaining, isNot(contains('Corrected A')));
      // Restarting the receiver or sender must not make an older snapshot
      // authoritative again, including an unnumbered legacy snapshot.
      final reopened = await MemorySpace.bind(
        b.absolute.path,
        store.path,
        id: 'work',
        mode: 'peer',
      );
      await expectLater(reopened.review(leftId, raw), throwsFormatException);
      await expectLater(
        reopened.review(
          leftId,
          jsonEncode({'version': 1, 'space': 'work', 'facts': []}),
        ),
        throwsFormatException,
      );

      final readySync = Completer<void>();
      final finished = Completer<void>();
      final changes = <String>[];
      await sender.remember('sync draft');
      final brokenReady = Completer<void>();
      final interrupted = Completer<void>();
      var attempts = 0;
      final broken = expectLater(
        left.exchange(
          leftGrant,
          network,
          snapshot: raw,
          ready: brokenReady.complete,
          validate: () async {
            if (++attempts == 2) {
              throw const FormatException(
                'test interruption before sending bytes',
              );
            }
          },
        ),
        throwsFormatException,
      );
      await brokenReady.future.timeout(const Duration(seconds: 8));
      final receiving = right.synchronize(
        rightGrant,
        network,
        validate: () async {},
        interval: const Duration(milliseconds: 1800),
        report: (msg) {
          if (msg.startsWith('Нет связи') && !interrupted.isCompleted) {
            interrupted.complete();
          }
        },
        received: (update) {
          changes.addAll(update.added.map((e) => '+${e["text"]}'));
          changes.addAll(update.removed.map((e) => '-${e["text"]}'));
          if (changes.isNotEmpty &&
              changes.last == '-sync final' &&
              !finished.isCompleted) {
            finished.complete();
          }
        },
      );
      await broken;
      await interrupted.future.timeout(const Duration(seconds: 8));
      expect(changes, isEmpty);
      var checksBeforePull = 0;
      final publishing = left.synchronize(
        leftGrant,
        network,
        publish: Fixture(sender.root),
        validate: () async {
          checksBeforePull++;
        },
        interval: const Duration(milliseconds: 200),
        listening: () {
          if (!readySync.isCompleted) readySync.complete();
        },
        report: (_) {},
      );
      await readySync.future.timeout(const Duration(seconds: 8));
      expect(checksBeforePull, greaterThanOrEqualTo(1));
      Future<void> waitFor(String text) async {
        for (var i = 0; i < 200 && !changes.contains(text); i++) {
          await Future<void>.delayed(const Duration(milliseconds: 50));
        }
        expect(changes, contains(text));
      }

      try {
        await waitFor('+sync draft');
        final draft = (await sender.readNotes()).firstWhere(
          (e) => e['text'] == 'sync draft',
        );
        await sender.changeNote(draft, 'sync final');
        await waitFor('+sync final');
        final last = (await sender.readNotes()).firstWhere(
          (e) => e['text'] == 'sync final',
        );
        await sender.changeNote(last, null);
        await finished.future.timeout(const Duration(seconds: 10));
        expect(changes, [
          '+sync draft',
          '+sync final',
          '-sync draft',
          '-sync final',
        ]);
        expect(
          (await receiver.readNotes(ownedOnly: true)).map((r) => r['text']),
          containsAll(['Offline B', 'Offline B again']),
        );
      } finally {
        left.stopSync();
        right.stopSync();
        await Future.wait([publishing, receiving]);
      }
      // End consent with an active listener and no receiver. The same
      // transport must remain usable for a later explicitly authorized run.
      var offers = 0;
      await left
          .synchronize(
            leftGrant,
            network,
            publish: Fixture(sender.root),
            duration: const Duration(seconds: 3),
            validate: () async {},
            report: (_) {},
            listening: () {
              offers++;
            },
          )
          .timeout(const Duration(seconds: 7));
      expect(offers, 1);
      // A stale review cannot be committed after revocation, even if the same
      // endpoint has since been authorized under a new generation.
      final pending = await receiver.review(
        leftId,
        jsonEncode({
          'version': 1,
          'space': 'work',
          'sequence': 100,
          'facts': [],
        }),
      );
      await rightGrant.revoke();
      final afterRevocation = await receiver.readNotes();
      expect(afterRevocation.length, 4);
      final copy = afterRevocation.firstWhere(
        (row) => row['replica_id'] == spaceDigest(leftId),
      );
      await receiver.forgetReplica(copy);
      final renewed = await right.peers(rightId).trust(leftId, 'A again');
      await expectLater(
        rightGrant.whileCurrent(pending.apply),
        throwsFormatException,
      );
      expect(
        (await receiver.readNotes()).map((row) => row['text']),
        unorderedEquals(['Offline B', 'Offline B again']),
      );
      await expectLater(
        renewed.whileCurrent(pending.apply),
        throwsFormatException,
      );
      await expectLater(receiver.review(leftId, raw), throwsFormatException);
      await expectLater(
        left.exchange(leftGrant, '--internet', snapshot: raw),
        throwsFormatException,
      );

      final waiting = Completer<void>();
      final aborted = expectLater(
        left.exchange(
          leftGrant,
          network,
          snapshot: raw,
          ready: waiting.complete,
        ),
        throwsFormatException,
      );
      await waiting.future.timeout(const Duration(seconds: 8));
      final otherWindow = connect(sender, 'left');
      addTearDown(otherWindow.close);
      await (await otherWindow.peers(leftId).list()).single.revoke();
      await aborted.timeout(const Duration(seconds: 6));
      expect(await left.peers(leftId).list(), isEmpty);

      // Revoke between the bridge's authenticated REQUEST and the snapshot write.
      final newLeft = await left.peers(leftId).trust(rightId, 'B again');
      final readyAgain = Completer<void>();
      var checks = 0;
      final rejected = expectLater(
        left.exchange(
          newLeft,
          network,
          snapshot: raw,
          ready: readyAgain.complete,
          validate: () async {
            if (++checks == 2) await newLeft.revoke();
          },
        ),
        throwsFormatException,
      );
      await readyAgain.future.timeout(const Duration(seconds: 8));
      await Future.wait([
        rejected,
        expectLater(right.exchange(renewed, network), throwsFormatException),
      ]).timeout(const Duration(seconds: 18));
      expect(checks, 2);

      // Re-trusting the same peer does not extend an existing consent.
      final active = await left.peers(leftId).trust(rightId, 'temporary');
      final open = Completer<void>();
      final stopped = expectLater(
        left.synchronize(
          active,
          network,
          publish: Fixture(sender.root),
          validate: () async {},
          report: (_) {},
          listening: open.complete,
        ),
        throwsFormatException,
      );
      await open.future.timeout(const Duration(seconds: 8));
      await (await otherWindow.peers(leftId).list()).single.revoke();
      final replacement = await otherWindow
          .peers(leftId)
          .trust(rightId, 'renewed');
      await stopped.timeout(const Duration(seconds: 6));
      await replacement.check();
      await replacement.revoke();
    },
    timeout: const Timeout(Duration(seconds: 70)),
  );
}
