import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:path/path.dart' as p;
import 'package:rook_app/memory_peers.dart';

void main() {
  test('Withdrawal stays local and is invalidated on re-pairing', () async {
    final dir = await Directory.systemTemp.createTemp('rook-memory-notice');
    addTearDown(() => dir.delete(recursive: true));
    final env = {'ROOK_CONFIG_DIR': dir.path};
    final store = MemoryPeers('a' * 64, environment: env);
    final recipient = await store.trust('b' * 64, 'recipient');
    final target = await store.trust('c' * 64, 'target');
    await target.revoke(retainNotice: true);
    final reopened = MemoryPeers(store.local, environment: env);
    final retained = (await reopened.withdrawals()).single;
    expect((await reopened.list()).single.peer, recipient.peer);
    await expectLater(target.check(), throwsFormatException);
    await recipient.whileCurrent(() => retained.checkFor(recipient));
    final foreign = await MemoryPeers(
      'd' * 64,
      environment: env,
    ).trust(recipient.peer, 'different profile');
    await expectLater(retained.checkFor(foreign), throwsFormatException);
    final renewed = await reopened.trust(target.peer, 'new');
    expect(await store.withdrawals(), isEmpty);
    await renewed.revoke(retainNotice: true);
    await expectLater(retained.checkFor(recipient), throwsFormatException);
    await expectLater(retained.forget(), throwsFormatException);
    expect((await reopened.withdrawals()).single.name, 'new');
  });

  test('Accepting a notice requires both original grants', () async {
    final dir = await Directory.systemTemp.createTemp('rook-memory-accept');
    addTearDown(() => dir.delete(recursive: true));
    final store = MemoryPeers(
      'a' * 64,
      environment: {'ROOK_CONFIG_DIR': dir.path},
    );
    final source = await store.trust('b' * 64, 'source');
    final target = await store.trust('c' * 64, 'target');
    await expectLater(source.revoke(reportedBy: source), throwsFormatException);
    await expectLater(
      target.revoke(reportedBy: source, retainNotice: true),
      throwsFormatException,
    );
    await source.revoke();
    final restored = await store.trust(source.peer, 'new');
    await expectLater(target.revoke(reportedBy: source), throwsFormatException);
    await target.check();
    await target.revoke();
    final fresh = await store.trust(target.peer, 'new target');
    await expectLater(
      target.revoke(reportedBy: restored),
      throwsFormatException,
    );
    await fresh.check();
  });
  test(
    'trust is specific to local and remote identity and never revives a stale review',
    () async {
      final dir = await Directory.systemTemp.createTemp('rook-memory-trust');
      addTearDown(() => dir.delete(recursive: true));
      final env = {'ROOK_CONFIG_DIR': dir.path};
      final local = 'a' * 64, remote = 'b' * 64, another = 'c' * 64;
      final store = MemoryPeers(local, environment: env);
      final grant = await store.trust(remote, 'Work');
      final other = await store.trust(another, 'Home');
      await expectLater(store.trust(local, 'myself'), throwsFormatException);
      await expectLater(store.trust('../file', 'wrong'), throwsFormatException);
      final restored = await MemoryPeers(local, environment: env).list();
      expect(restored.map((g) => g.name), ['Home', 'Work']);
      final different = MemoryPeers(another, environment: env);
      expect(await different.list(), isEmpty);
      expect(grant.belongsTo(different), isFalse);
      await restored.last.revoke();
      await other.check();
      final fresh = await store.trust(remote, 'Work again');
      var applied = false;
      await expectLater(
        grant.whileCurrent(() async {
          applied = true;
        }),
        throwsFormatException,
      );
      await expectLater(grant.revoke(), throwsFormatException);
      expect(applied, isFalse);
      await fresh.check();
    },
  );
  test(
    'a substituted trust file cannot authorize a different peer or profile',
    () async {
      final dir = await Directory.systemTemp.createTemp(
        'rook-memory-substitute',
      );
      addTearDown(() => dir.delete(recursive: true));
      final env = {'ROOK_CONFIG_DIR': dir.path};
      final a = MemoryPeers('1' * 64, environment: env),
          b = MemoryPeers('2' * 64, environment: env);
      final pin = '3' * 64;
      await a.trust(pin, 'Home');
      final old = await b.trust(pin, 'Office');
      final file = File(p.join(a.folder.path, '$pin.json'));
      await file.copy(p.join(b.folder.path, '$pin.json'));
      await expectLater(old.check(), throwsFormatException);
      await expectLater(b.list(), throwsFormatException);
      await file.copy(p.join(a.folder.path, '${'4' * 64}.json'));
      await expectLater(a.list(), throwsFormatException);
    },
  );
}
