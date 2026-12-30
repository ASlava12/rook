import 'dart:convert';
import 'package:file_selector/file_selector.dart';
import 'package:flutter/material.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'common.dart';
import 'local_api.dart';
import 'memory_space.dart';
import 'memory_exchange.dart';

typedef Inspection = ({String? path, String? draft});
typedef GraphRead = Future<Json> Function(Json selection);

class ProjectInspector extends StatelessWidget {
  const ProjectInspector(this.base, this.folder, {super.key, this.initial});
  final String base, folder;
  final String? initial;
  @override
  Widget build(BuildContext context) => Dialog(
    child: SizedBox(
      width: 860,
      height: 650,
      child: DefaultTabController(
        length: 2,
        child: Column(
          children: [
            Row(
              children: [
                const Expanded(
                  child: TabBar(
                    tabs: [
                      Tab(text: 'Граф проекта'),
                      Tab(text: 'Память'),
                    ],
                  ),
                ),
                IconButton(
                  tooltip: 'Закрыть',
                  onPressed: () => Navigator.pop(context),
                  icon: const Icon(Icons.close),
                ),
              ],
            ),
            Expanded(
              child: TabBarView(
                children: [
                  GraphBrowser(
                    initial: initial,
                    read: (selection) async => await localRequest(
                      base,
                      'project/graph',
                      post: {'workspace': folder, 'selection': selection},
                    ),
                  ),
                  MemoryBrowser(ProjectMemory(base, folder)),
                ],
              ),
            ),
          ],
        ),
      ),
    ),
  );
}

class GraphBrowser extends StatefulWidget {
  const GraphBrowser({super.key, required this.read, this.initial});
  final String? initial;
  final GraphRead read;
  @override
  State<GraphBrowser> createState() => _GraphBrowserState();
}

class _GraphBrowserState extends State<GraphBrowser>
    with AutomaticKeepAliveClientMixin {
  final query = TextEditingController();
  final history = <(String?, String, int)>[];
  String? node;
  String term = '';
  int offset = 0;
  late Future<Json> result;
  @override
  bool get wantKeepAlive => true;
  @override
  void initState() {
    super.initState();
    node = widget.initial;
    result = fetch();
  }

  @override
  void dispose() {
    query.dispose();
    super.dispose();
  }

  Future<Json> fetch({bool refresh = false}) => widget.read({
    'offset': offset,
    'refresh': refresh,
    if (node != null) 'node': node else 'query': term,
  });
  void go({
    String? file,
    String search = '',
    int start = 0,
    bool back = false,
    bool refresh = false,
  }) {
    if (back) {
      final previous = history.removeLast();
      node = previous.$1;
      term = previous.$2;
      offset = previous.$3;
    } else if (!refresh) {
      if ((node, term, offset) != (file, search, start)) {
        if (history.length == 80) history.removeAt(0);
        history.add((node, term, offset));
      }
      node = file;
      term = search;
      offset = start;
    }
    query.text = term;
    final next = fetch(refresh: refresh);
    setState(() {
      result = next;
    });
  }

  void open(String path) =>
      Navigator.pop<Inspection>(context, (path: path, draft: null));
  Widget row(Json item) {
    final path = item['path'] as String;
    final kind = item['kind'];
    final source = kind == 'out' ? node! : path;
    final target = kind == 'in' ? node : path;
    final line = item['line'];
    final text = item['text'] as String;
    final desc = switch (kind) {
      'in' => 'Ссылается сюда · $text · строка $line',
      'out' => 'Исходящая связь · $text · строка $line',
      'symbol' => 'Строка $line · $text',
      'hit' => 'Строка $line · $text',
      _ =>
        'Входящих ${item["incoming"]} · исходящих ${item["outgoing"]} · объявлений ${item["symbols"]}',
    };
    final citation = kind == 'in' || kind == 'out'
        ? '$source:$line → $target ($text)'
        : '$path${line == null ? "" : ":$line"}${text.isEmpty ? "" : " · $text"}';
    return ListTile(
      leading: Icon(switch (kind) {
        'in' => Icons.call_received,
        'out' => Icons.call_made,
        'symbol' => Icons.code,
        _ => Icons.description_outlined,
      }),
      title: Text(
        kind == 'symbol' ? text : path,
        maxLines: 1,
        overflow: TextOverflow.ellipsis,
      ),
      subtitle: Text(
        kind == 'symbol' ? 'Строка $line' : desc,
        maxLines: 2,
        overflow: TextOverflow.ellipsis,
      ),
      onTap: () => kind == 'symbol' ? open(path) : go(file: path),
      trailing: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          IconButton(
            tooltip: 'Открыть файл',
            onPressed: () => open(path),
            icon: const Icon(Icons.open_in_new),
          ),
          IconButton(
            tooltip: 'В черновик',
            onPressed: () => Navigator.pop<Inspection>(context, (
              path: null,
              draft: jsonEncode(citation),
            )),
            icon: const Icon(Icons.add_comment_outlined),
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    super.build(context);
    return Padding(
      padding: const EdgeInsets.all(12),
      child: Column(
        children: [
          Row(
            children: [
              IconButton(
                tooltip: 'Назад',
                onPressed: history.isEmpty ? null : () => go(back: true),
                icon: const Icon(Icons.arrow_back),
              ),
              IconButton(
                tooltip: 'Обзор',
                onPressed: () => go(),
                icon: const Icon(Icons.home_outlined),
              ),
              Expanded(
                child: TextField(
                  controller: query,
                  maxLength: 64,
                  onSubmitted: (v) => go(search: v.trim()),
                  decoration: const InputDecoration(
                    counterText: '',
                    hintText: 'Файл, символ или текст',
                  ),
                ),
              ),
              IconButton(
                tooltip: 'Искать',
                onPressed: () => go(search: query.text.trim()),
                icon: const Icon(Icons.search),
              ),
              IconButton(
                tooltip: 'Перестроить индекс',
                onPressed: () => go(refresh: true),
                icon: const Icon(Icons.refresh),
              ),
            ],
          ),
          if (node != null)
            TextButton.icon(
              onPressed: () => open(node!),
              icon: const Icon(Icons.description_outlined),
              label: Text(node!, maxLines: 1, overflow: TextOverflow.ellipsis),
            ),
          Expanded(
            child: FutureBuilder<Json>(
              future: result,
              builder: (c, s) {
                if (s.connectionState != ConnectionState.done) {
                  return const Center(child: CircularProgressIndicator());
                }
                if (s.hasError) {
                  return Center(
                    child: Text(
                      'Не удалось открыть граф. Проверьте версию службы и наличие файла в индексе. ${issue(s.error!)}',
                    ),
                  );
                }
                final data = s.requireData;
                final items = (data['items'] as List).cast<Json>();
                final total = data['total'] as int;
                return Column(
                  children: [
                    Row(
                      children: [
                        Expanded(
                          child: Text(
                            'Файлов ${data["files"]} · связей ${data["edges"]}${data["partial"] == true ? " · неполный индекс" : ""}',
                            style: const TextStyle(color: dim),
                          ),
                        ),
                        IconButton(
                          tooltip: 'Предыдущие',
                          onPressed: offset == 0
                              ? null
                              : () => go(
                                  file: node,
                                  search: term,
                                  start: offset - 40,
                                ),
                          icon: const Icon(Icons.chevron_left),
                        ),
                        Text('${offset + items.length} / $total'),
                        IconButton(
                          tooltip: 'Следующие',
                          onPressed: offset + items.length >= total
                              ? null
                              : () => go(
                                  file: node,
                                  search: term,
                                  start: offset + items.length,
                                ),
                          icon: const Icon(Icons.chevron_right),
                        ),
                      ],
                    ),
                    Expanded(
                      child: items.isEmpty
                          ? Center(
                              child: Text(
                                node == null
                                    ? 'Совпадений нет'
                                    : 'Нет известных связей или объявлений',
                              ),
                            )
                          : ListView.builder(
                              itemCount: items.length,
                              itemBuilder: (_, i) => row(items[i]),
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
}

class MemoryBrowser extends StatefulWidget {
  const MemoryBrowser(this.project, {super.key});
  final ProjectMemory project;
  @override
  State<MemoryBrowser> createState() => _MemoryBrowserState();
}

class _MemoryBrowserState extends State<MemoryBrowser>
    with AutomaticKeepAliveClientMixin {
  final prefs = SharedPreferencesAsync();
  final query = TextEditingController();
  MemorySpace? space;
  String? error;
  bool loading = true, configured = false;
  List<Json> facts = [];
  String get key => 'external.local.${spaceDigest(widget.project.workspace)}';
  @override
  bool get wantKeepAlive => true;
  @override
  void initState() {
    super.initState();
    load();
  }

  @override
  void dispose() {
    query.dispose();
    super.dispose();
  }

  bool localBound = false;
  Future<void> load() async {
    setState(() {
      loading = true;
      error = null;
      space = null;
      facts = [];
    });
    try {
      final root = widget.project.workspace;
      List<Json> rows = [];
      try {
        rows = await widget.project.facts();
      } catch (e) {
        if (mounted) setState(() => error = issue(e));
      }
      if (!mounted) return;
      setState(() => facts = rows);
      configured = true;
      final bound = await MemorySpace.configured(root);
      configured = bound != null;
      final local = await prefs.getString(key);
      localBound = local != null;
      final selected =
          bound ?? (local == null ? null : await MemorySpace.bind(root, local));
      final notes = await selected?.readNotes() ?? <Json>[];
      if (mounted) {
        setState(() {
          space = selected;
          facts = [...rows, ...notes];
        });
      }
    } catch (e) {
      if (mounted) setState(() => error = issue(e));
    } finally {
      if (mounted) setState(() => loading = false);
    }
  }

  Future<void> folder() async {
    try {
      final dir = await getDirectoryPath(
        confirmButtonText: 'Подключить локальную память',
      );
      if (dir == null || !mounted) return;
      await MemorySpace.bind(widget.project.workspace, dir);
      await prefs.setString(key, dir);
      if (mounted) await load();
    } catch (e) {
      if (mounted) notice(context, issue(e));
    }
  }

  Future<void> inspectNote(Json row) async {
    final target = space;
    final replica = target?.mode == 'peer' && row['replica_id'] is String;
    final owned = target != null && row['note_id'] is String;
    final text = row['text'] as String;
    final action = await showDialog<String>(
      context: context,
      builder: (c) => AlertDialog(
        title: Text(row['origin']),
        scrollable: true,
        content: SelectableText(text),
        actions: [
          if (replica)
            TextButton(
              onPressed: () => Navigator.pop(c, 'forget'),
              child: const Text('Удалить всю копию с этого ПК'),
            ),
          if (owned) ...[
            TextButton(
              onPressed: () => Navigator.pop(c, 'delete'),
              child: const Text('Удалить'),
            ),
            TextButton(
              onPressed: () => Navigator.pop(c, 'edit'),
              child: const Text('Изменить'),
            ),
          ],
          TextButton(
            onPressed: () => Navigator.pop(c),
            child: const Text('Закрыть'),
          ),
        ],
      ),
    );
    if (!mounted ||
        target == null ||
        action == null ||
        loading ||
        space != target) {
      return;
    }
    final info = target.mode == 'peer'
        ? 'Изменения попадут в следующий снимок. Уже переданные копии останутся на других ПК до принятия нового снимка.'
        : 'Изменение коснётся только этого локального пространства.';
    String? replacement;
    if (action == 'forget' && replica) {
      if (!await confirm(
        context,
        'Удалить всю копию с этого ПК?',
        '${row["origin"]}\nЗаписей в копии — ${row["replica_count"]}. Собственные заметки и данные других отправителей сохранятся. Права обмена не изменятся. Если обмен разрешён, может прийти новый снимок.',
        'Удалить копию',
      )) {
        return;
      }
    } else if (!owned) {
      return;
    } else if (action == 'delete') {
      if (!await confirm(
        context,
        'Удалить заметку из ${target.id}?',
        '$info\n\n$text',
        'Удалить',
      )) {
        return;
      }
    } else {
      replacement = await ask(
        context,
        'Изменить заметку · ${target.id}',
        'Текст заметки',
        initial: text,
        info: info,
        multiline: true,
      );
      if (replacement == null || replacement == text || replacement.isEmpty) {
        return;
      }
    }
    if (!mounted || loading || space != target) return;
    setState(() => loading = true);
    try {
      if (action == 'forget') {
        await target.forgetReplica(row);
      } else {
        await target.changeNote(row, replacement);
      }
    } catch (e) {
      if (mounted) notice(context, issue(e));
    } finally {
      if (mounted) await load();
    }
  }

  Future<void> save(MemorySpace? target) async {
    final text = await ask(
      context,
      target == null ? 'Память проекта' : 'Пространство ${target.id}',
      'Текст заметки',
      multiline: target != null,
      info: target == null
          ? 'Агент сможет учитывать факт в этом проекте и его подкаталогах.'
          : target.mode == 'peer'
          ? 'Эта заметка может попасть в общий снимок проекта.'
          : 'Заметка сохранится отдельно на диске.',
    );
    if (!mounted || text == null || text.isEmpty) return;
    setState(() => loading = true);
    try {
      if (target == null) {
        await widget.project.remember(text);
      } else {
        await target.remember(text);
      }
      if (mounted) await load();
    } catch (e) {
      if (mounted) {
        setState(() => loading = false);
        notice(context, issue(e));
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    super.build(context);
    final terms = query.text
        .toLowerCase()
        .split(RegExp(r'\s+'))
        .where((w) => w.isNotEmpty)
        .take(16);
    final visible =
        facts.where((r) {
          final haystack = '${r["text"]} ${r["tags"]}'.toLowerCase();
          return terms.every(haystack.contains);
        }).toList()..sort(
          (a, b) => (b['created_at'] as int? ?? 0).compareTo(
            a['created_at'] as int? ?? 0,
          ),
        );
    return Padding(
      padding: const EdgeInsets.all(14),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Expanded(
                child: TextField(
                  controller: query,
                  onChanged: (_) => setState(() {}),
                  decoration: const InputDecoration(
                    hintText: 'Найти заметку или тег',
                    prefixIcon: Icon(Icons.search),
                  ),
                ),
              ),
              IconButton(
                tooltip: 'Обновить память',
                onPressed: loading ? null : load,
                icon: const Icon(Icons.refresh),
              ),
            ],
          ),
          if (loading) const LinearProgressIndicator(),
          if (error != null)
            Text(
              error!,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(color: Colors.orangeAccent),
            ),
          if (space != null)
            Tooltip(
              message: space!.directory,
              child: Text(
                '${space!.id} · ${space!.mode == "peer" ? "общая память · копии на диске" : "локальная память"}',
                style: const TextStyle(color: mint),
              ),
            ),
          Wrap(
            children: [
              TextButton.icon(
                onPressed: loading ? null : () => save(null),
                icon: const Icon(Icons.add),
                label: const Text('Факт проекта'),
              ),
              if (space != null)
                TextButton.icon(
                  onPressed: loading ? null : () => save(space),
                  icon: const Icon(Icons.note_add_outlined),
                  label: Text('Записать в ${space!.id}'),
                ),
              if (space?.mode == 'peer' && configured)
                TextButton.icon(
                  icon: const Icon(Icons.sync_alt),
                  label: const Text('Обмен'),
                  onPressed: loading
                      ? null
                      : () async {
                          await showDialog<bool>(
                            context: context,
                            barrierDismissible: false,
                            builder: (_) =>
                                MemoryExchange(space!, widget.project),
                          );
                          if (mounted) await load();
                        },
                ),
              if (!configured && !loading)
                TextButton(
                  onPressed: () async {
                    if (await prefs.containsKey(key)) {
                      await prefs.remove(key);
                      if (mounted) await load();
                    } else {
                      await folder();
                    }
                  },
                  child: Text(
                    localBound
                        ? 'Сбросить локальную привязку'
                        : 'Подключить папку памяти',
                  ),
                ),
            ],
          ),
          Expanded(
            child: visible.isEmpty
                ? Center(child: Text(loading ? '' : 'Нет заметок'))
                : ListView.builder(
                    itemCount: visible.length,
                    itemBuilder: (_, i) {
                      final r = visible[i];
                      final text = r['text'] as String;
                      return ListTile(
                        title: Text(
                          text,
                          maxLines: 3,
                          overflow: TextOverflow.ellipsis,
                        ),
                        subtitle: Text(r['origin']),
                        onTap: () => inspectNote(r),
                        trailing: IconButton(
                          tooltip: 'В черновик',
                          icon: const Icon(Icons.add_comment_outlined),
                          onPressed: () async {
                            if (!await confirm(
                                  context,
                                  'Добавить в черновик?',
                                  'После отправки содержимое получит провайдер модели.\n\n$text',
                                  'Добавить',
                                ) ||
                                !context.mounted) {
                              return;
                            }
                            Navigator.pop<Inspection>(context, (
                              path: null,
                              draft: jsonEncode({
                                'source': r['origin'],
                                'note': text,
                              }),
                            ));
                          },
                        ),
                      );
                    },
                  ),
          ),
        ],
      ),
    );
  }
}
