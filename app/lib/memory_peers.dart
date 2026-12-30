import 'dart:convert';
import 'dart:io';
import 'package:path/path.dart' as p;
import 'common.dart';

const revoked = FormatException(
  'Доверие отозвано или изменилось. Проверьте устройство заново.',
);
final _pin = RegExp(r'^[0-9a-f]{64}$');

/// The local public key is already unique to a space, storage path and network.
/// Keep the trust record in the operator profile, never alongside imported notes.
class MemoryPeers {
  MemoryPeers(this.local, {Map<String, String>? environment}) {
    final env = environment ?? Platform.environment;
    final root = env['ROOK_CONFIG_DIR'] ?? env['LOCALAPPDATA'];
    if (!_pin.hasMatch(local) || root == null || !p.isAbsolute(root)) {
      throw revoked;
    }
    folder = Directory(p.join(root, 'RookNetwork', 'trust-$local'));
  }
  final String local;
  late final Directory folder;
  Future<T> _locked<T>(Future<T> Function() action) async {
    await folder.create(recursive: true);
    if (await FileSystemEntity.type(folder.path, followLinks: false) !=
        FileSystemEntityType.directory) {
      throw revoked;
    }
    final lock = File(p.join(folder.path, 'changes.lock'));
    final type = await FileSystemEntity.type(lock.path, followLinks: false);
    if (type != FileSystemEntityType.notFound &&
        type != FileSystemEntityType.file) {
      throw revoked;
    }
    final handle = await lock.open(mode: FileMode.append);
    try {
      await handle.lock(FileLock.blockingExclusive);
      return await action();
    } finally {
      await handle.close();
    }
  }

  File _file(String peer) {
    if (!_pin.hasMatch(peer) || peer == local) throw revoked;
    return File(p.join(folder.path, '$peer.json'));
  }

  File _archive(String peer) => File('${_file(peer).path}.withdrawn');
  Future<MemoryGrant> _read(String peer, {bool archived = false}) async {
    final file = archived ? _archive(peer) : _file(peer);
    if (await FileSystemEntity.type(file.path, followLinks: false) !=
            FileSystemEntityType.file ||
        await file.length() > 2048) {
      throw revoked;
    }
    final record = jsonDecode(await file.readAsString());
    if (record is! Json ||
        record['local'] != local ||
        record['peer'] != peer ||
        record['name'] is! String ||
        record['revision'] is! String ||
        !_pin.hasMatch(record['revision'])) {
      throw revoked;
    }
    return MemoryGrant._(this, peer, record['name'], record['revision']);
  }

  Future<List<MemoryGrant>> list() => _locked(() async {
    final rows = <MemoryGrant>[];
    await for (final entry in folder.list(followLinks: false)) {
      final peer = p.basenameWithoutExtension(entry.path);
      if (p.extension(entry.path) == '.json' && _pin.hasMatch(peer)) {
        rows.add(await _read(peer));
      }
    }
    return rows..sort((a, b) => a.name.compareTo(b.name));
  });
  Future<List<MemoryWithdrawal>> withdrawals() => _locked(() async {
    final rows = <MemoryWithdrawal>[];
    await for (final entry in folder.list(followLinks: false)) {
      final match = RegExp(
        r'^([0-9a-f]{64})\.json\.withdrawn$',
      ).firstMatch(p.basename(entry.path));
      if (match == null) continue;
      final peer = match[1]!;
      if (await _file(peer).exists()) continue;
      rows.add(MemoryWithdrawal._(await _read(peer, archived: true)));
    }
    return rows..sort((a, b) => a.name.compareTo(b.name));
  });

  Future<MemoryGrant> trust(String peer, String label) => _locked(() async {
    final name = label.trim();
    if (name.isEmpty ||
        name.length > 60 ||
        name.contains(RegExp(r'[\x00-\x1f]'))) {
      throw const FormatException('Введите имя устройства до 60 символов.');
    }
    final file = _file(peer);
    if (await FileSystemEntity.type(file.path, followLinks: false) !=
        FileSystemEntityType.notFound) {
      return _read(peer);
    }
    final revision = randomId(32);
    final tmp = File(p.join(folder.path, '$revision.tmp'));
    await tmp.create(exclusive: true);
    try {
      await tmp.writeAsString(
        jsonEncode({
          'local': local,
          'peer': peer,
          'revision': revision,
          'name': name,
        }),
        flush: true,
      );
      final old = _archive(peer);
      if (await old.exists()) await old.delete();
      await tmp.rename(file.path);
    } finally {
      if (await tmp.exists()) await tmp.delete();
    }
    return MemoryGrant._(this, peer, name, revision);
  });
}

class MemoryGrant {
  MemoryGrant._(this._owner, this.peer, this.name, this._revision);
  final MemoryPeers _owner;
  final String name, peer, _revision;
  bool belongsTo(MemoryPeers peers) =>
      p.equals(peers.folder.path, _owner.folder.path);
  String get local => _owner.local;
  Future<T> whileCurrent<T>(Future<T> Function() action) =>
      _owner._locked(() async {
        await _ensureCurrent();
        return await action();
      });
  Future<void> check() => whileCurrent(() async {});
  Future<void> _ensureCurrent() async {
    if ((await _owner._read(peer))._revision != _revision) throw revoked;
  }

  Future<void> revoke({bool retainNotice = false, MemoryGrant? reportedBy}) =>
      whileCurrent(() async {
        if (reportedBy != null) {
          if (retainNotice ||
              !reportedBy.belongsTo(_owner) ||
              peer == reportedBy.peer) {
            throw revoked;
          }
          await reportedBy._ensureCurrent();
        }
        final file = _owner._file(peer);
        if (retainNotice) {
          await file.rename(_owner._archive(peer).path);
        } else {
          await file.delete();
        }
      });
}

/// Local evidence only. A withdrawn record must never authorize a connection.
class MemoryWithdrawal {
  MemoryWithdrawal._(this._prior);
  final MemoryGrant _prior;
  String get peer => _prior.peer;
  String get name => _prior.name;

  Future<void> _check() async {
    final owner = _prior._owner;
    if (await owner._file(peer).exists() ||
        (await owner._read(peer, archived: true))._revision !=
            _prior._revision) {
      throw revoked;
    }
  }

  Future<void> forget() => _prior._owner._locked(() async {
    await _check();
    await _prior._owner._archive(peer).delete();
  });

  // Called under the recipient's grant lock, immediately before handoff.
  Future<void> checkFor(MemoryGrant recipient) async {
    if (!recipient.belongsTo(_prior._owner) || recipient.peer == peer) {
      throw revoked;
    }
    await _check();
  }
}
