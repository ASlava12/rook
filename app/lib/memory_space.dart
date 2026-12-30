import 'dart:convert';
import 'dart:io';
import 'package:crypto/crypto.dart';
import 'package:path/path.dart' as p;
import 'common.dart';
import 'local_api.dart';

String spaceDigest(Object value) =>
    sha256.convert(utf8.encode(jsonEncode(value))).toString();
String _plain(String value) => value.replaceFirst(r'\\?\', '');
const _limit = 8 * 1024 * 1024;
const _invalid = FormatException(
  'Проверьте привязку пространства, права доступа и содержимое файлов.',
);
Future<Json> _read(String path, {int limit = _limit}) async {
  if (await FileSystemEntity.type(path, followLinks: false) !=
      FileSystemEntityType.file) {
    throw _invalid;
  }
  final stream = await File(path).open();
  try {
    final size = await stream.length();
    if (size > limit) throw _invalid;
    final bytes = await stream.read(size + 1);
    if (bytes.length != size) throw _invalid;
    return jsonDecode(utf8.decode(bytes)) as Json;
  } finally {
    await stream.close();
  }
}

class MemorySpace {
  MemorySpace._(this.id, this.mode, this.root, this.directory);
  final String id, mode, root, directory;
  static Future<MemorySpace?> configured(
    String workspace, {
    String? config,
  }) async {
    final file = config ?? Platform.environment['ROOK_SPACES'];
    if (file == null || file.isEmpty) return null;
    if (!p.isAbsolute(file)) throw _invalid;
    final root = _plain(await Directory(workspace).resolveSymbolicLinks());
    final settings = _plain(await File(file).resolveSymbolicLinks());
    if (p.isWithin(root, settings)) throw _invalid;
    final entries = (await _read(file))['spaces'];
    if (entries is! List || entries.length > 32) throw _invalid;
    final ids = <String>{};
    final roots = <String>[];
    MemorySpace? match;
    for (final item in entries) {
      final id = item['id'],
          mode = item['mode'],
          dir = item['directory'],
          project = item['workspace'];
      if (id is! String ||
          !RegExp(r'^[A-Za-z0-9_-]{1,48}$').hasMatch(id) ||
          !ids.add(id) ||
          !['local', 'peer'].contains(mode) ||
          dir is! String ||
          !p.isAbsolute(dir) ||
          project is! String ||
          !p.isAbsolute(project)) {
        throw _invalid;
      }
      if (!await Directory(project).exists()) continue;
      final canonical = _plain(await Directory(project).resolveSymbolicLinks());
      if (roots.any((other) => p.equals(canonical, other)) ||
          p.isWithin(canonical, settings)) {
        throw _invalid;
      }
      roots.add(canonical);
      if (!p.equals(root, canonical)) continue;
      if (match != null) throw _invalid;
      match = await bind(canonical, dir, id: id, mode: mode);
    }
    final selected = match?.directory;
    if (selected != null &&
        roots.any(
          (other) =>
              p.equals(other, selected) ||
              p.isWithin(other, selected) ||
              p.isWithin(selected, other),
        )) {
      throw _invalid;
    }
    return match;
  }

  static Future<MemorySpace> bind(
    String workspace,
    String folder, {
    String id = 'personal',
    String mode = 'local',
  }) async {
    if (!RegExp(r'^[A-Za-z0-9_-]{1,48}$').hasMatch(id) ||
        !['local', 'peer'].contains(mode) ||
        !p.isAbsolute(folder)) {
      throw _invalid;
    }
    final root = _plain(await Directory(workspace).resolveSymbolicLinks());
    final base = _plain(await Directory(folder).resolveSymbolicLinks());
    if (!await Directory(base).exists() ||
        p.equals(root, base) ||
        p.isWithin(root, base)) {
      throw _invalid;
    }
    final dir = p.join(base, id, spaceDigest([root, mode]));
    if (p.equals(root, dir) || p.isWithin(root, dir) || p.isWithin(dir, root)) {
      throw _invalid;
    }
    return MemorySpace._(id, mode, root, dir);
  }

  Future<Directory?> _folder(String kind, {bool create = false}) async {
    for (final name in [
      p.dirname(directory),
      directory,
      p.join(directory, kind),
    ]) {
      final d = Directory(name);
      if (await FileSystemEntity.type(name, followLinks: false) ==
          FileSystemEntityType.notFound) {
        if (!create) return null;
        await d.create();
      }
      if (await FileSystemEntity.type(name, followLinks: false) !=
              FileSystemEntityType.directory ||
          !p.equals(name, _plain(await d.resolveSymbolicLinks()))) {
        throw _invalid;
      }
    }
    return Directory(p.join(directory, kind));
  }

  Future<List<Json>> readNotes({bool ownedOnly = false}) async {
    final rows = <Json>[];
    var remaining = _limit;
    for (final kind in [
      'notes',
      if (mode == 'peer' && !ownedOnly) 'replicas',
    ]) {
      final dir = await _folder(kind);
      if (dir == null) continue;
      await for (final entry in dir.list(followLinks: false)) {
        if (!RegExp(r'^[0-9a-f]{64}\.json$').hasMatch(p.basename(entry.path))) {
          continue;
        }
        final data = await _read(entry.path, limit: remaining);
        remaining -= utf8.encode(jsonEncode(data)).length;
        if (remaining < 0) throw _invalid;
        final fileId = p.basenameWithoutExtension(entry.path);
        final revision = spaceDigest([directory, p.basename(entry.path), data]);
        for (final fact in kind == 'notes' ? [data] : (data['facts'] as List)) {
          rows.add({
            ..._fact(fact),
            if (kind == 'notes') ...{
              'note_id': p.basenameWithoutExtension(entry.path),
              'note_revision': revision,
            },
            if (kind == 'replicas') ...{
              'replica_id': fileId,
              'replica_revision': revision,
              'replica_count': (data['facts'] as List).length,
            },
            'origin': kind == 'notes'
                ? id
                : 'Копия · $id · ${p.basename(entry.path).substring(0, 8)}',
          });
        }
      }
    }
    return rows;
  }

  Future<void> remember(String text) async {
    final record = {
      'text': text,
      'revision': randomId(),
      'tags': <String>[],
      'created_at': DateTime.now().millisecondsSinceEpoch ~/ 1000,
      'pinned': false,
    };
    if (text.trim().isEmpty || utf8.encode(text).length > 65536) throw _invalid;
    final dir = (await _folder('notes', create: true))!;
    final path = p.join(dir.path, '${spaceDigest([text, <String>[]])}.json');
    await _write(dir, path, jsonEncode(record));
  }

  // The filename stays stable across edits so a replacement is a single
  // rename. The local revision never enters a peer snapshot.
  Future<void> changeNote(Json note, String? text) async {
    final key = note['note_id'], revision = note['note_revision'];
    if (key is! String ||
        !RegExp(r'^[0-9a-f]{64}$').hasMatch(key) ||
        revision is! String ||
        note['origin'] != id ||
        (text != null &&
            (text.trim().isEmpty || utf8.encode(text).length > 65536))) {
      throw _invalid;
    }
    final dir = await _folder('notes');
    if (dir == null) throw _invalid;
    await _write(dir, p.join(dir.path, '$key.json'), text, expected: revision);
  }

  void _requirePeer(String peer) {
    if (mode != 'peer' || !RegExp(r'^[a-f0-9]{64}$').hasMatch(peer)) {
      throw _invalid;
    }
  }

  Future<String> snapshot(ProjectMemory project) async {
    if (mode != 'peer' ||
        !p.equals(
          root,
          _plain(await Directory(project.workspace).resolveSymbolicLinks()),
        )) {
      throw _invalid;
    }
    await _folder('notes', create: true);
    return _locked(() async {
      final path = p.join(directory, '.snapshot-sequence.json');
      final type = await FileSystemEntity.type(path, followLinks: false);
      final previous = type == FileSystemEntityType.notFound
          ? 0
          : _sequence(await _read(path, limit: 128));
      if (previous == null || previous >= _maxSequence) throw _invalid;
      final next = previous + 1;
      final facts = <Json>[];
      for (final row in await project.facts().timeout(
        const Duration(seconds: 8),
      )) {
        final scope = row['scope'];
        if (scope?['kind'] == 'project' &&
            p.equals(_plain(scope['path']), root)) {
          facts.add(_fact(row));
        }
      }
      for (final row in await readNotes(ownedOnly: true)) {
        facts.add(_fact(row));
      }

      final raw = _snapshot(id, facts, next);
      await _replace(path, jsonEncode({'sequence': next}));
      return raw;
    });
  }

  // Remove only the reviewed copy. Keep a local watermark even after
  // re-pairing, so an in-flight or replayed snapshot cannot restore it.
  Future<void> forgetReplica(Json row) async {
    final key = row['replica_id'];
    if (mode != 'peer' ||
        key is! String ||
        !RegExp(r'^[0-9a-f]{64}$').hasMatch(key)) {
      throw _invalid;
    }
    await _locked(() async {
      final folder = await _folder('replicas');
      if (folder == null) throw _invalid;
      final path = p.join(folder.path, '$key.json');
      final data = await _read(path);
      if (spaceDigest([directory, p.basename(path), data]) !=
          row['replica_revision']) {
        throw const FormatException('Копия изменилась. Откройте её заново.');
      }
      await _replace(
        path,
        jsonEncode({
          'version': 1,
          'space': id,
          'sequence': ?_sequence(data),
          'forgotten': true,
          'facts': [],
        }),
      );
    });
  }

  Future<Json?> _readReplica(String peer) async {
    _requirePeer(peer);
    final folder = await _folder('replicas');
    if (folder == null) return null;
    final name = p.join(folder.path, '${spaceDigest(peer)}.json');
    if (await FileSystemEntity.type(name, followLinks: false) ==
        FileSystemEntityType.notFound) {
      return null;
    }
    return _read(name);
  }

  Future<ReplicaUpdate> review(
    String peer,
    String raw, {
    bool automatic = false,
  }) async {
    _requirePeer(peer);
    if (utf8.encode(raw).length > _limit) throw _invalid;
    final data = jsonDecode(raw);
    if (data is! Json ||
        data['version'] != 1 ||
        data['space'] != id ||
        data['facts'] is! List ||
        data['facts'].length > 16384) {
      throw _invalid;
    }
    final clean = (data['facts'] as List).map(_fact).toList();
    final previous = await _readReplica(peer);
    final revision = _sequence(data);
    final last = previous == null ? null : _sequence(previous);
    if (previous?['forgotten'] == true &&
        (revision == null || (last != null && revision <= last))) {
      throw const FormatException(
        'Копия удалена. Запросите новый нумерованный снимок.',
      );
    }
    if (automatic && revision == null) {
      throw const FormatException(
        'Для автоприёма обновите приложение отправителя.',
      );
    }
    if (last != null && (revision == null || revision < last)) {
      throw const FormatException(
        'Снимок старее сохранённой копии. Запросите новый снимок.',
      );
    }
    final old = (previous?['facts'] as List? ?? []).map(_fact).toList();
    if (last != null &&
        last == revision &&
        spaceDigest(old) != spaceDigest(clean)) {
      throw const FormatException(
        'Содержимое снимка изменилось без смены номера.',
      );
    }
    final before = old.map(spaceDigest).toSet();
    final after = clean.map(spaceDigest).toSet();
    return ReplicaUpdate._(
      this,
      peer,
      spaceDigest(previous ?? false),
      _snapshot(id, clean, revision),
      previous != null &&
          revision != null &&
          revision != last &&
          spaceDigest(old) == spaceDigest(clean),
      [
        for (final row in clean)
          if (!before.contains(spaceDigest(row))) row,
      ],
      [
        for (final row in old)
          if (!after.contains(spaceDigest(row))) row,
      ],
    );
  }

  Future<void> _write(
    Directory folder,
    String path,
    String? raw, {
    ReplicaUpdate? update,
    String? expected,
  }) async {
    return _locked(() async {
      if (update != null &&
          spaceDigest(await _readReplica(update.peer) ?? false) !=
              update._revision) {
        throw const FormatException(
          'Копия изменилась во время просмотра. Получите её заново.',
        );
      }
      if (expected != null) {
        final prior = await _read(path);
        if (spaceDigest([directory, p.basename(path), prior]) != expected) {
          throw const FormatException(
            'Заметка изменилась. Обновите список перед изменением.',
          );
        }
        if (raw == null) {
          await File(path).delete();
          return;
        }
        if (raw == prior['text']) return;
        raw = jsonEncode({...prior, 'text': raw, 'revision': randomId()});
      }
      final encoded = raw;
      if (encoded == null) throw _invalid;
      final newNote = update == null ? jsonDecode(encoded) as Json : null;
      var size = utf8.encode(encoded).length;
      final dataFile = RegExp(r'^[0-9a-f]{64}\.json$');
      for (final kind in ['notes', if (mode == 'peer') 'replicas']) {
        final dir = await _folder(kind);
        if (dir == null) continue;
        await for (final e in dir.list(followLinks: false)) {
          if (!dataFile.hasMatch(p.basename(e.path))) continue;
          if (e is! File) throw _invalid;
          if (p.equals(e.path, path)) {
            if (update != null || expected != null) continue;
            // A former version of this text may have kept this filename.
            path = p.join(folder.path, '${spaceDigest(randomId())}.json');
          }
          if (kind == 'notes' && newNote != null) {
            final prior = await _read(e.path);
            if (prior['text'] == newNote['text'] &&
                jsonEncode(prior['tags']) == jsonEncode(newNote['tags'])) {
              if (expected == null) return;
              throw const FormatException(
                'Такая заметка уже есть в этом пространстве.',
              );
            }
          }
          size += await e.length();
          if (size > _limit) throw _invalid;
        }
      }
      if (!p.equals(p.dirname(path), folder.path) || size > _limit) {
        throw _invalid;
      }
      await _replace(path, encoded);
    });
  }

  static Future<void> _replace(String path, String raw) async {
    final tmp = File('$path.${randomId()}.tmp');
    await tmp.create(exclusive: true);
    try {
      await tmp.writeAsString(raw, flush: true);
      await tmp.rename(path);
    } finally {
      if (await tmp.exists()) await tmp.delete();
    }
  }

  // File locks are process-wide on some platforms. Also exclude concurrent
  // editors in this isolate, even when they use separate MemorySpace objects.
  static final _writing = <String>{};
  Future<T> _locked<T>(Future<T> Function() body) async {
    if (!_writing.add(directory)) {
      throw const FormatException('Пространство занято. Повторите позже.');
    }
    try {
      final lock = File(p.join(directory, '.write.lock'));
      final type = await FileSystemEntity.type(lock.path, followLinks: false);
      if (type != FileSystemEntityType.notFound &&
          type != FileSystemEntityType.file) {
        throw _invalid;
      }
      final writer = await lock.open(mode: FileMode.append);
      try {
        await writer.lock(FileLock.exclusive);
        return await body();
      } finally {
        await writer.close();
      }
    } finally {
      _writing.remove(directory);
    }
  }
}

Json _fact(dynamic row) {
  if (row is! Json) throw _invalid;
  final text = row['text'], tags = row['tags'];
  if (text is! String ||
      text.trim().isEmpty ||
      text.length > 65536 ||
      tags is! List ||
      tags.length > 64 ||
      tags.any((tag) => tag is! String || tag.length > 256)) {
    throw _invalid;
  }
  return {
    'text': text,
    'tags': tags,
    'pinned': row['pinned'] == true,
    'created_at': row['created_at'] is int ? row['created_at'] : 0,
  };
}

const _maxSequence = 9007199254740991;
int? _sequence(Json data) {
  if (!data.containsKey('sequence')) return null;
  final value = data['sequence'];
  if (value is! int || value < 1 || value > _maxSequence) throw _invalid;
  return value;
}

String _snapshot(String id, List<Json> facts, int? sequence) {
  final raw = jsonEncode({
    'version': 1,
    'space': id,
    'sequence': ?sequence,
    'facts': facts,
  });
  if (facts.length > 16384 || utf8.encode(raw).length > _limit) throw _invalid;
  return raw;
}

class ReplicaUpdate {
  ReplicaUpdate._(
    this._space,
    this.peer,
    this._revision,
    this._raw,
    this.advanceOnly,
    this.added,
    this.removed,
  );
  final MemorySpace _space;
  final String peer, _revision, _raw;
  final bool advanceOnly;
  final List<Json> added, removed;
  Future<void> apply() async {
    final dir = (await _space._folder('replicas', create: true))!;
    await _space._write(
      dir,
      p.join(dir.path, '${spaceDigest(peer)}.json'),
      _raw,
      update: this,
    );
  }
}

class ProjectMemory {
  ProjectMemory(this.base, this.workspace);
  final String base, workspace;
  Future<List<Json>> facts() async {
    final data = await localRequest(
      base,
      Uri(path: 'memory', queryParameters: {'workspace': workspace}).toString(),
    );
    final root = _plain(await Directory(workspace).resolveSymbolicLinks());
    return [
      for (final fact in (data['items'] as List).cast<Json>())
        if (fact['scope']?['kind'] == 'project' &&
            p.equals(root, _plain(fact['scope']['path'])))
          {...fact, 'origin': 'Проект'},
    ];
  }

  Future<void> remember(String text) async {
    final result = await localRequest(
      base,
      'memory/add',
      post: {'workspace': workspace, 'exact_project': true, 'text': text},
    );
    if (![
      'new',
      'merged',
      'unchanged',
    ].contains(result['learned']?['learned'])) {
      throw const FormatException(
        'Запись уже относится к другой области памяти. Область не изменена.',
      );
    }
  }
}
