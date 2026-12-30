import 'dart:ui' as ui;
import 'package:pdfrx/pdfrx.dart';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:path/path.dart' as p;
import 'package:rook_app/project_files.dart';
import 'package:rook_app/project_tree.dart';

class FakeProject extends ProjectFiles {
  FakeProject() : super('project');
  final calls = <String>[];
  @override
  Future<List<FileSystemEntity>> list(String path) async {
    calls.add(path);
    return path == root
        ? [Directory(p.join(root, 'docs'))]
        : [File(p.join(path, 'guide.md'))];
  }

  @override
  Future<ProjectPreview> preview(String path) async => ProjectPreview(
    PreviewKind.markdown,
    Uint8List.fromList(
      utf8.encode('# Guide\n\n![offline](https://example.invalid/a.png)'),
    ),
  );
  @override
  Future<ProjectPreview> diff(String path) async => ProjectPreview(
    PreviewKind.diff,
    Uint8List.fromList(utf8.encode('-old\n+new')),
  );
}

void main() {
  test(
    'tree rejects repository metadata, links and out of project files and limits reads',
    () async {
      final dir = await Directory.systemTemp.createTemp('rook-tree');
      addTearDown(() => dir.delete(recursive: true));
      final root = await Directory(p.join(dir.path, 'workspace')).create();
      final files = ProjectFiles(root.path);
      final outside = await File(
        p.join(dir.path, 'outside.txt'),
      ).writeAsString('not in project');
      final inner = await Directory(p.join(root.path, 'docs')).create();
      final git = await Directory(p.join(root.path, '.git')).create();
      final config = await File(
        p.join(git.path, 'config'),
      ).writeAsString('private');
      final text = await File(
        p.join(inner.path, 'manual.md'),
      ).writeAsString('намного больше ' * 30000);
      final binary = await File(
        p.join(root.path, 'binary'),
      ).writeAsBytes([1, 0, 2]);
      final external = await Directory(p.join(dir.path, 'other')).create();
      await outside.copy(p.join(external.path, 'outside.txt'));
      final link = await Link(
        p.join(root.path, 'linked'),
      ).create(external.path);
      addTearDown(() => link.delete());
      expect((await files.list(root.path)).map((e) => p.basename(e.path)), [
        'docs',
        'binary',
      ]);
      expect((await files.list(inner.path)).single.path, text.path);
      for (final path in [
        outside.path,
        config.path,
        binary.path,
        p.join(link.path, 'outside.txt'),
      ]) {
        await expectLater(files.preview(path), throwsFormatException);
      }
      final doc = await files.preview(text.path);
      expect(doc.kind, PreviewKind.markdown);
      expect(doc.truncated, isTrue);
      expect(doc.bytes, hasLength(ProjectFiles.textLimit));
    },
  );
  test(
    'real Git diff only includes selected file, including staged edits',
    () async {
      final dir = await Directory.systemTemp.createTemp('rook-diff');
      addTearDown(() => dir.delete(recursive: true));
      Future<void> git(List<String> args) async {
        final result = await Process.run(
          'git',
          args,
          workingDirectory: dir.path,
        );
        expect(result.exitCode, 0, reason: result.stderr.toString());
      }

      await git(['init', '-q']);
      final source = await File(
        p.join(dir.path, '-file [one].c'),
      ).writeAsString('before\n');
      final other = await File(
        p.join(dir.path, '-file o.c'),
      ).writeAsString('before\n');
      await git(['add', '.']);
      await git([
        '-c',
        'user.name=Rook Test',
        '-c',
        'user.email=test@example.invalid',
        '-c',
        'commit.gpgsign=false',
        'commit',
        '-qm',
        'base',
      ]);
      final project = ProjectFiles(dir.path);
      expect((await project.diff(source.path)).text, isEmpty);
      await source.writeAsString('after\n');
      await other.writeAsString('unrelated\n');
      await git(['add', '.']);
      final text = (await project.diff(source.path)).text;
      expect(text, contains('-before'));
      expect(text, contains('+after'));
      expect(text, isNot(contains('unrelated')));
    },
  );
  testWidgets('lazy tree, offline markdown, raw source, path and diff', (
    t,
  ) async {
    final files = FakeProject();
    String? opened, added;
    await t.pumpWidget(
      MaterialApp(
        home: Scaffold(body: ProjectTree(files, null, (path) => opened = path)),
      ),
    );
    await t.pumpAndSettle();
    expect(files.calls, [files.root]);
    await t.tap(find.text('docs'));
    await t.pumpAndSettle();
    await t.tap(find.text('guide.md'));
    expect(opened, p.join(files.root, 'docs', 'guide.md'));
    await t.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: FilePanel(files, opened!, (path) => added = path, () {}),
        ),
      ),
    );
    await t.pumpAndSettle();
    expect(find.text('offline'), findsOneWidget);
    expect(find.byType(Image), findsNothing);
    await t.tap(find.byTooltip('Исходный текст'));
    await t.pumpAndSettle();
    expect(find.text('# Guide'), findsOneWidget);
    await t.tap(find.text('Сравнить с HEAD'));
    await t.pumpAndSettle();
    expect(find.text('+new'), findsOneWidget);
    await t.tap(find.byTooltip('Добавить путь в черновик'));
    expect(added, p.join('docs', 'guide.md'));
  });
  test(
    'PDFium renders a page and Flutter decodes a PNG from the project',
    () async {
      final dir = await Directory.systemTemp.createTemp('rook-docs');
      addTearDown(() => dir.delete(recursive: true));
      final project = ProjectFiles(dir.path);
      final png = await File(p.join(dir.path, 'preview.png')).writeAsBytes(
        base64Decode(
          'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=',
        ),
      );
      final preview = await project.preview(png.path);
      expect(preview.kind, PreviewKind.image);
      final codec = await ui.instantiateImageCodec(preview.bytes);
      final frame = await codec.getNextFrame();
      expect(frame.image.width, 1);
      frame.image.dispose();
      codec.dispose();
      var pdf = '%PDF-1.4\n';
      final offsets = <int>[];
      for (final obj in [
        '<< /Type /Catalog /Pages 2 0 R >>',
        '<< /Type /Pages /Count 1 /Kids [3 0 R] >>',
        '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 80] /Resources << >> >>',
      ]) {
        offsets.add(pdf.length);
        pdf += '${offsets.length} 0 obj\n$obj\nendobj\n';
      }
      final xref = pdf.length;
      pdf += 'xref\n0 4\n0000000000 65535 f \n';
      for (final offset in offsets) {
        pdf += '${offset.toString().padLeft(10, '0')} 00000 n \n';
      }
      pdf += 'trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n$xref\n%%EOF\n';
      final sample = await File(
        p.join(dir.path, 'sample.pdf'),
      ).writeAsString(pdf);
      final data = await project.preview(sample.path);
      expect(data.kind, PreviewKind.pdf);
      Pdfrx.cacheDirectoryPath = dir.path;
      await pdfrxFlutterInitialize();
      final doc = await PdfDocument.openData(data.bytes);
      try {
        final image = await doc.pages.single.render();
        expect(image!.width, 64);
        expect(image.height, 80);
        image.dispose();
      } finally {
        await doc.dispose();
      }
    },
  );
}
