import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';
import 'package:path/path.dart' as p;

enum PreviewKind { text, markdown, image, pdf, diff }

class ProjectPreview {
  ProjectPreview(this.kind, this.bytes, {this.truncated = false});
  final PreviewKind kind;
  final Uint8List bytes;
  final bool truncated;
  String get text => utf8.decode(bytes, allowMalformed: true);
}

class ProjectFiles {
  ProjectFiles(String root) : root = p.normalize(p.absolute(root));
  final String root;
  static const textLimit = 256 * 1024;
  static const diffLimit = 512 * 1024;
  static const mediaLimit = 32 * 1024 * 1024;
  static const excluded = {'.git', '.hg', '.svn'};

  Future<String> checked(String path, {bool directory = false}) async {
    final name = p.normalize(p.absolute(path));
    if (directory && p.equals(name, root)) return root;
    const denied = FormatException(
      'Выберите обычный файл или папку внутри проекта без ссылок.',
    );
    if (!p.isWithin(root, name)) throw denied;
    var current = root;
    for (final part in p.split(p.relative(name, from: root))) {
      if (excluded.contains(part.toLowerCase()) ||
          (Platform.isWindows && part.contains(':'))) {
        throw denied;
      }
      current = p.join(current, part);
      final type = await FileSystemEntity.type(current, followLinks: false);
      if (type !=
          (directory || !p.equals(current, name)
              ? FileSystemEntityType.directory
              : FileSystemEntityType.file)) {
        throw denied;
      }
    }
    final actualRoot = await Directory(root).resolveSymbolicLinks();
    final actual = await File(name).resolveSymbolicLinks();
    if (!p.isWithin(actualRoot, actual)) throw denied;
    return name;
  }

  Future<List<FileSystemEntity>> list(String path) async {
    final entries = <FileSystemEntity>[];
    final folder = await checked(path, directory: true);
    await for (final e in Directory(folder).list(followLinks: false)) {
      if ((e is File || e is Directory) &&
          !excluded.contains(p.basename(e.path).toLowerCase())) {
        entries.add(e);
      }
    }
    entries.sort(
      (a, b) => (a is Directory) == (b is Directory)
          ? a.path.toLowerCase().compareTo(b.path.toLowerCase())
          : a is Directory
          ? -1
          : 1,
    );
    return entries;
  }

  Future<ProjectPreview> preview(String path) async {
    final file = File(await checked(path));
    final ext = p.extension(file.path).toLowerCase();
    final kind = switch (ext) {
      '.png' ||
      '.jpg' ||
      '.jpeg' ||
      '.webp' ||
      '.gif' ||
      '.bmp' => PreviewKind.image,
      '.pdf' => PreviewKind.pdf,
      '.md' || '.markdown' => PreviewKind.markdown,
      '.diff' || '.patch' => PreviewKind.diff,
      _ => PreviewKind.text,
    };
    final media = kind == PreviewKind.image || kind == PreviewKind.pdf;
    final limit = media ? mediaLimit : textLimit;
    final handle = await file.open();
    try {
      final bytes = await handle.read(limit + 1);
      if (bytes.length > limit && media) {
        throw const FormatException('Размер превышает 32 МиБ.');
      }
      if (!media && bytes.contains(0)) {
        throw const FormatException(
          'Просмотр этого двоичного формата недоступен.',
        );
      }
      final cut = bytes.length > limit;
      return ProjectPreview(
        kind,
        cut ? Uint8List.sublistView(bytes, 0, limit) : bytes,
        truncated: cut,
      );
    } finally {
      await handle.close();
    }
  }

  Future<ProjectPreview> diff(String path) async {
    final name = p.relative(await checked(path), from: root);
    final proc = await Process.start(
      'git',
      [
        '--no-pager',
        '--literal-pathspecs',
        '-c',
        'core.fsmonitor=false',
        'diff',
        '--no-ext-diff',
        '--no-textconv',
        '--no-color',
        'HEAD',
        '--',
        name,
      ],
      workingDirectory: root,
      environment: {'GIT_TERMINAL_PROMPT': '0', 'GIT_OPTIONAL_LOCKS': '0'},
    );
    final data = BytesBuilder(copy: false);
    var timeout = false, cut = false;
    final timer = Timer(const Duration(seconds: 10), () {
      timeout = true;
      proc.kill();
    });
    try {
      unawaited(proc.stdin.close());
      final errors = proc.stderr.drain<void>();
      await for (final chunk in proc.stdout) {
        final remaining = diffLimit - data.length;
        if (chunk.length > remaining) {
          data.add(chunk.sublist(0, remaining));
          cut = true;
          proc.kill();
          break;
        }
        data.add(chunk);
      }
      final status = await proc.exitCode;
      await errors;
      if (timeout) throw const FormatException('Git не ответил за 10 секунд.');
      if (status != 0 && !cut) {
        throw const FormatException(
          'Сравнение недоступно. Проверьте репозиторий и наличие коммита HEAD.',
        );
      }
      return ProjectPreview(PreviewKind.diff, data.takeBytes(), truncated: cut);
    } finally {
      timer.cancel();
    }
  }
}
