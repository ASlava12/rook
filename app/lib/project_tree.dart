import 'dart:io';
import 'dart:math' as math;
import 'package:flutter/material.dart';
import 'package:flutter_markdown_plus/flutter_markdown_plus.dart';
import 'package:path/path.dart' as p;
import 'package:pdfrx/pdfrx.dart';
import 'common.dart';
import 'project_files.dart';

class ProjectTree extends StatefulWidget {
  const ProjectTree(this.project, this.selected, this.open, {super.key});
  final ProjectFiles project;
  final String? selected;
  final ValueChanged<String> open;
  @override
  State<ProjectTree> createState() => _ProjectTreeState();
}

class _ProjectTreeState extends State<ProjectTree> {
  final expanded = <String>{};
  final loaded = <String, List<FileSystemEntity>>{};
  final errors = <String, String>{};
  final loading = <String>{};
  int generation = 0;
  @override
  void initState() {
    super.initState();
    expand(widget.project.root);
  }

  Future<void> expand(String path) async {
    expanded.add(path);
    if (loaded.containsKey(path) || !loading.add(path)) {
      setState(() {});
      return;
    }
    final revision = generation;
    setState(() => errors.remove(path));
    try {
      final items = await widget.project.list(path);
      if (mounted && generation == revision) loaded[path] = items;
    } catch (e) {
      if (mounted && generation == revision) errors[path] = issue(e);
    }
    if (mounted && generation == revision) setState(() => loading.remove(path));
  }

  @override
  Widget build(BuildContext context) {
    final rows = <(String, int, bool, String?)>[];
    void visit(String path, int depth) {
      final entries = loaded[path];
      if (entries == null || entries.isEmpty) {
        rows.add((
          path,
          depth,
          false,
          errors[path] ?? (entries == null ? 'Загрузка…' : 'Пустая папка'),
        ));
        return;
      }
      for (final e in entries) {
        rows.add((e.path, depth, e is Directory, null));
        if (e is Directory && expanded.contains(e.path)) {
          visit(e.path, depth + 1);
        }
      }
    }

    visit(widget.project.root, 0);
    return Column(
      children: [
        Row(
          children: [
            const Expanded(child: Text('Файлы проекта')),
            IconButton(
              tooltip: 'Обновить дерево',
              icon: const Icon(Icons.refresh),
              onPressed: () {
                generation++;
                loaded.clear();
                errors.clear();
                loading.clear();
                expanded.clear();
                expand(widget.project.root);
              },
            ),
          ],
        ),
        Expanded(
          child: ListView.builder(
            itemCount: rows.length,
            itemExtent: 34,
            itemBuilder: (context, index) {
              final (path, depth, folder, status) = rows[index];
              final selected = path == widget.selected && status == null;
              return Material(
                color: selected
                    ? mint.withValues(alpha: .12)
                    : Colors.transparent,
                child: InkWell(
                  onTap: () {
                    if (status != null) {
                      if (errors.containsKey(path)) expand(path);
                      return;
                    }
                    if (!folder) {
                      widget.open(path);
                      return;
                    }
                    if (expanded.contains(path)) {
                      setState(() => expanded.remove(path));
                    } else {
                      expand(path);
                    }
                  },
                  child: Padding(
                    padding: EdgeInsets.only(left: math.min(depth, 7) * 12.0),
                    child: Row(
                      children: [
                        Icon(
                          status != null
                              ? Icons.info_outline
                              : folder
                              ? (expanded.contains(path)
                                    ? Icons.folder_open
                                    : Icons.folder)
                              : Icons.description_outlined,
                          color: selected ? mint : dim,
                          size: 16,
                        ),
                        const SizedBox(width: 6),
                        Expanded(
                          child: Tooltip(
                            message:
                                status ??
                                p.relative(path, from: widget.project.root),
                            child: Text(
                              status ?? p.basename(path),
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(
                                fontSize: 13,
                                color: selected ? mint : null,
                              ),
                            ),
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
              );
            },
          ),
        ),
      ],
    );
  }
}

class FilePanel extends StatefulWidget {
  const FilePanel(
    this.project,
    this.path,
    this.addPath,
    this.close, {
    super.key,
  });
  final ProjectFiles project;
  final String path;
  final ValueChanged<String> addPath;
  final VoidCallback close;
  @override
  State<FilePanel> createState() => _FilePanelState();
}

class _FilePanelState extends State<FilePanel> {
  bool diff = false, raw = false;
  late Future<ProjectPreview> content = widget.project.preview(widget.path);
  void reload() => setState(() {
    content = diff
        ? widget.project.diff(widget.path)
        : widget.project.preview(widget.path);
  });
  @override
  Widget build(BuildContext context) {
    final name = p.relative(widget.path, from: widget.project.root);
    return Material(
      color: panel,
      child: Column(
        children: [
          Row(
            children: [
              IconButton(
                tooltip: 'Закрыть просмотр',
                onPressed: widget.close,
                icon: const Icon(Icons.close),
              ),
              Expanded(
                child: Tooltip(
                  message: name,
                  child: Text(
                    name,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    textDirection: TextDirection.ltr,
                  ),
                ),
              ),
              IconButton(
                tooltip: 'Добавить путь в черновик',
                onPressed: () => widget.addPath(name),
                icon: const Icon(Icons.add_comment_outlined),
              ),
            ],
          ),
          Row(
            children: [
              TextButton.icon(
                onPressed: () {
                  diff = !diff;
                  reload();
                },
                label: Text(diff ? 'К файлу' : 'Сравнить с HEAD'),
                icon: Icon(
                  diff ? Icons.description_outlined : Icons.difference_outlined,
                ),
              ),
              if (!diff &&
                  const {
                    '.md',
                    '.markdown',
                  }.contains(p.extension(name).toLowerCase()))
                IconButton(
                  tooltip: raw ? 'Разметка' : 'Исходный текст',
                  onPressed: () => setState(() => raw = !raw),
                  icon: Icon(raw ? Icons.article_outlined : Icons.code),
                ),
              const Spacer(),
              IconButton(
                tooltip: 'Перечитать файл',
                onPressed: reload,
                icon: const Icon(Icons.refresh),
              ),
            ],
          ),
          Expanded(
            child: FutureBuilder<ProjectPreview>(
              future: content,
              builder: (context, snapshot) {
                if (snapshot.connectionState != ConnectionState.done) {
                  return const Center(child: CircularProgressIndicator());
                }
                if (snapshot.hasError) {
                  return Center(child: Text(issue(snapshot.error!)));
                }
                final file = snapshot.requireData;
                return Column(
                  children: [
                    if (file.truncated)
                      const Text(
                        'Отображено только начало файла',
                        style: TextStyle(color: Colors.orangeAccent),
                      ),
                    Expanded(
                      child: KeyedSubtree(
                        key: ObjectKey(file),
                        child: render(file),
                      ),
                    ),
                  ],
                );
              },
            ),
          ),
        ],
      ),
    );
  }

  Widget render(ProjectPreview file) {
    if (file.kind == PreviewKind.pdf) {
      return PdfViewer.data(
        file.bytes,
        sourceName: 'rook-${identityHashCode(file)}-${widget.path}',
      );
    }
    if (file.kind == PreviewKind.image) {
      return InteractiveViewer(
        maxScale: 12,
        child: Center(
          child: Image.memory(
            file.bytes,
            fit: BoxFit.contain,
            errorBuilder: (_, _, _) => const Text('Ошибка чтения изображения'),
          ),
        ),
      );
    }
    if (file.kind == PreviewKind.markdown && !raw) {
      return Markdown(
        data: file.text,
        selectable: true,
        imageBuilder: (_, _, alt) => Text(alt ?? 'Изображение'),
      );
    }
    final lines = file.text.split('\n');
    if (diff && file.bytes.isEmpty) {
      return const Center(
        child: Text(
          'Нет изменений относительно HEAD или файл не отслеживается.',
        ),
      );
    }
    return SelectionArea(
      child: ListView.builder(
        padding: const EdgeInsets.all(10),
        itemCount: lines.length,
        itemBuilder: (context, i) {
          final line = lines[i];
          final color = file.kind != PreviewKind.diff
              ? null
              : line.startsWith('+')
              ? mint
              : line.startsWith('-')
              ? Colors.redAccent
              : line.startsWith('@@')
              ? Colors.lightBlueAccent
              : null;
          return Text(
            line,
            style: TextStyle(
              fontFamily: 'monospace',
              fontSize: 13,
              color: color,
            ),
          );
        },
      ),
    );
  }
}
