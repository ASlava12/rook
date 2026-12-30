import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:flutter/material.dart';
import 'package:file_selector/file_selector.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:path/path.dart' as path;
import 'common.dart';
import 'package:flutter/services.dart';
import 'session_shelf.dart';
import 'history_search.dart';
import 'model_picker.dart';
import 'chat_history.dart';
import 'host.dart';
import 'journal.dart';
import 'local_api.dart';
import 'modules.dart';
import 'module_catalog.dart';
import 'web_panel.dart';
import 'team_panel.dart';
import 'telegram_panel.dart';
import 'automations.dart';
import 'mail_panel.dart';
import 'office_panel.dart';
import 'monitor_panel.dart';
import 'inventory_panel.dart';
import 'schema_panel.dart';
import 'wasm.dart';
import 'tools.dart';
import 'speech.dart';
import 'package:desktop_drop/desktop_drop.dart';
import 'project_files.dart';
import 'project_inspector.dart';
import 'project_tree.dart';

class Desktop extends StatefulWidget {
  const Desktop({
    super.key,
    this.daemon,
    this.read = localRequest,
    this.socket,
  });
  final Future<String> Function(String folder)? daemon;
  final Future<dynamic> Function(String, String) read;
  final Future<WebSocket> Function(Uri)? socket;
  @override
  State<Desktop> createState() => _DesktopState();
}

Future<String> _localDaemon(String folder) async {
  var st = await status();
  if (st == null) {
    await runCli(['-C', folder, 'daemon', 'start']);
    st = await status();
  }
  if (st == null) throw Exception('Не удалось запустить rookd');
  return st['base'];
}

class _ChatTab {
  _ChatTab(this.sid);
  String? sid;
  final pane = GlobalKey<_ChatPaneState>();
  final label = GlobalKey();
  bool get busy => pane.currentState?.busy == true;
  bool get waiting => pane.currentState?.pending.isNotEmpty == true;
  bool get unsaved =>
      pane.currentState?.draft.text.isNotEmpty == true ||
      pane.currentState?.opened == true;
}

class _DesktopState extends State<Desktop> {
  final prefs = SharedPreferencesAsync();
  late final shelf = SessionShelf(prefs);
  String? dir, base;
  List<Json> sessions = [];
  final titles = <String, String>{};
  final tabs = <_ChatTab>[];
  _ChatTab? active, left, right;
  double ratio = .5;
  bool loading = false;
  String error = '';
  final strip = ScrollController();
  String? get sid => active?.sid;
  bool get busy => tabs.any((t) => t.busy);
  bool get locked =>
      loading || tabs.any((t) => t.pane.currentState?.choosing == true);
  String title(_ChatTab t) =>
      t.sid == null ? 'Новый чат' : titles[t.sid] ?? t.sid!;
  @override
  void initState() {
    super.initState();
    restore();
  }

  @override
  void dispose() {
    strip.dispose();
    super.dispose();
  }

  Future<void> restore() async {
    try {
      await shelf.load();
    } catch (e) {
      if (mounted) notice(context, 'Настройки истории недоступны. ${issue(e)}');
    }
    if (!mounted) return;
    setState(() {});
    final saved = await prefs.getString('folder');
    if (saved == null || !Directory(saved).existsSync()) return;
    final bookmark = await prefs.getString('desktop.lastSession');
    if (mounted && dir == null) await connect(saved, bookmark, true);
  }

  // Serialize writes so that a late 'started' update cannot undo New chat.
  Future<void> saving = Future.value();
  void remember(String? session) {
    saving = saving
        .then((_) async {
          if (session == null) {
            await prefs.remove('desktop.lastSession');
          } else {
            await prefs.setString('desktop.lastSession', session);
          }
        })
        .catchError((Object error) {
          if (mounted) {
            notice(context, 'Не удалось запомнить чат. ${issue(error)}');
          }
        });
  }

  void reveal(_ChatTab tab) {
    WidgetsBinding.instance.addPostFrameCallback((_) {
      final c = tab.label.currentContext;
      if (c != null && mounted && active == tab) {
        Scrollable.ensureVisible(c, alignment: .5);
      }
    });
  }

  void selectTab(_ChatTab tab) {
    if (active == tab || !tabs.contains(tab)) return;
    setState(() {
      if (tab != left && tab != right) {
        if (active == right && right != null) {
          right = tab;
        } else {
          left = tab;
        }
      }
      active = tab;
    });
    remember(tab.sid);
    reveal(tab);
  }

  void changed(_ChatTab tab) {
    if (!mounted || !tabs.contains(tab)) return;
    final id = tab.pane.currentState?.sid;
    if (id != null && tab.sid != id) {
      tab.sid = id;
      if (active == tab) remember(id);
    }
    setState(() {});
  }

  void openSession(String? id) {
    if (locked) return;
    if (dir == null) {
      choose();
      return;
    }
    if (base == null) {
      connect(dir!, id);
      return;
    }
    if (id != null) {
      if (bookmarkedSession(sessions, id) == null) return;
      final tab = tabs.where((t) => t.sid == id).firstOrNull;
      if (tab != null) {
        selectTab(tab);
        return;
      }
    }
    final tab = _ChatTab(id);
    tabs.add(tab);
    selectTab(tab);
  }

  Future<void> close(_ChatTab tab) async {
    if (locked || !tabs.contains(tab)) return;
    if (tab.busy || tab.waiting) {
      notice(
        context,
        'Сначала завершите или остановите задачу на этой вкладке.',
      );
      return;
    }
    if (tab.unsaved &&
        !await confirm(
          context,
          'Закрыть вкладку «${title(tab)}»?',
          'Черновик и открытый терминал этой вкладки будут закрыты. История чата сохранится.',
          'Закрыть вкладку',
        )) {
      return;
    }
    if (!mounted || !tabs.contains(tab) || tab.busy || tab.waiting || locked) {
      return;
    }
    final index = tabs.indexOf(tab);
    setState(() {
      tabs.remove(tab);
      if (tabs.isEmpty) tabs.add(_ChatTab(null));
      if (left == tab || right == tab) {
        final other = left == tab ? right : left;
        left = other ?? tabs[index.clamp(0, tabs.length - 1)];
        right = null;
        active = left;
      }
    });
    remember(active!.sid);
    reveal(active!);
  }

  void split() {
    if (active == null || locked) return;
    setState(() {
      left = active;
      if (right != null) {
        right = null;
        return;
      }
      if (tabs.length == 1) tabs.add(_ChatTab(null));
      right = tabs[(tabs.indexOf(active!) + 1) % tabs.length];
      ratio = .5;
    });
  }

  void cycle(int step) {
    if (active != null) {
      selectTab(tabs[(tabs.indexOf(active!) + step) % tabs.length]);
    }
  }

  Future<void> choose() async {
    if (locked || busy) return;
    final folder = await getDirectoryPath();
    if (folder == null || !mounted || busy || locked) return;
    if (dir == folder && base != null) return;
    if (tabs.any((t) => t.unsaved) &&
        !await confirm(
          context,
          'Сменить проект?',
          'Открытые терминалы и черновики вкладок будут закрыты.',
          'Сменить проект',
        )) {
      return;
    }
    if (!mounted || busy || locked) return;
    await connect(folder);
  }

  Future<void> connect(
    String folder, [
    String? session,
    bool restoring = false,
  ]) async {
    if (locked || busy) return;
    setState(() {
      loading = true;
      error = '';
    });
    try {
      final origin = await (widget.daemon ?? _localDaemon)(folder);
      final result = await widget.read(origin, 'sessions?tree=true');
      final rows = projectSessions(
        (result['items'] as List).cast<Json>(),
        folder,
      );
      if (!mounted || busy) return;
      final id = bookmarkedSession(rows, session);
      final tab = _ChatTab(
        restoring && shelf.archived.contains(id) ? null : id,
      );
      setState(() {
        dir = folder;
        project = ProjectFiles(folder);
        showFiles = false;
        selectedFile = null;
        base = origin;
        reconnectGeneration++;
        listGeneration++;
        updateSessions(rows);
        tabs
          ..clear()
          ..add(tab);
        active = left = tab;
        right = null;
      });
      remember(tab.sid);
      await prefs.setString('folder', folder);
    } catch (e) {
      if (mounted) error = issue(e);
    } finally {
      if (mounted) setState(() => loading = false);
    }
  }

  void updateSessions(List<Json> rows) {
    sessions = rows;
    titles
      ..clear()
      ..addEntries(
        rows.map((row) => MapEntry(row['id'] as String, sessionTitle(row))),
      );
  }

  int reconnectGeneration = 0;
  Future<String> reconnect(String folder) async {
    final generation = ++reconnectGeneration;
    final origin = await (widget.daemon ?? _localDaemon)(folder);
    if (mounted &&
        generation == reconnectGeneration &&
        folder == dir &&
        base != origin) {
      setState(() => base = origin);
      await list();
    }
    return origin;
  }

  int listGeneration = 0;
  Future<void> list() async {
    final generation = ++listGeneration;
    final folder = dir!, origin = base!;
    try {
      final result = await widget.read(origin, 'sessions?tree=true');
      if (!mounted || generation != listGeneration) return;
      setState(
        () => updateSessions(
          projectSessions((result['items'] as List).cast<Json>(), folder),
        ),
      );
    } catch (e) {
      if (mounted && generation == listGeneration) notice(context, issue(e));
    }
  }

  Future<void> pickSession() async {
    if (locked || dir == null || ModalRoute.of(context)?.isCurrent != true) {
      return;
    }
    final id = await showDialog<String>(
      context: context,
      builder: (_) => SessionPicker(shelf, sessions),
    );
    if (mounted && id != null) openSession(id);
  }

  Widget rail() => Container(
    width: 243,
    color: panel,
    padding: const EdgeInsets.all(14),
    child: Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Row(
          children: [
            Expanded(
              child: Padding(
                padding: const EdgeInsets.symmetric(vertical: 10),
                child: FittedBox(
                  fit: BoxFit.scaleDown,
                  alignment: Alignment.centerLeft,
                  child: brand(),
                ),
              ),
            ),
            IconButton(
              tooltip: 'Модули · Ctrl+Shift+M',
              onPressed: project == null ? null : modules,
              icon: const Icon(Icons.extension_outlined),
            ),
            IconButton(
              tooltip: 'Граф и память · Ctrl+Shift+G',
              onPressed: project == null ? null : inspectProject,
              icon: const Icon(Icons.hub_outlined),
            ),
            IconButton(
              tooltip: showFiles
                  ? 'Чаты · Ctrl+Shift+E'
                  : 'Файлы · Ctrl+Shift+E',
              onPressed: project == null ? null : toggleFiles,
              icon: Icon(
                showFiles ? Icons.forum_outlined : Icons.account_tree_outlined,
              ),
            ),
          ],
        ),
        const SizedBox(height: 14),
        FilledButton.icon(
          onPressed: locked
              ? null
              : dir == null
              ? choose
              : () => openSession(null),
          icon: const Icon(Icons.add),
          label: const Text('Новый чат'),
        ),
        const SizedBox(height: 12),
        OutlinedButton.icon(
          onPressed: locked || dir == null ? null : pickSession,
          icon: const Icon(Icons.manage_search, size: 18),
          label: const Text('Все чаты  Ctrl+P'),
        ),
        const SizedBox(height: 12),
        Expanded(
          child: !showFiles
              ? SessionRail(
                  key: ValueKey(dir),
                  shelf: shelf,
                  rows: sessions,
                  current: sid,
                  open: locked ? null : openSession,
                  changed: () {
                    if (mounted) setState(() {});
                  },
                )
              : ProjectTree(
                  project!,
                  selectedFile,
                  viewFile,
                  key: ObjectKey(project),
                ),
        ),
        const Divider(),
        ListTile(
          leading: const Icon(Icons.phone_android),
          title: const Text('Телефоны'),
          onTap: busy || loading
              ? null
              : () async {
                  if (dir == null) {
                    await choose();
                    return;
                  }
                  await Navigator.push(
                    context,
                    MaterialPageRoute(builder: (_) => Host(dir!)),
                  );
                  if (mounted && base != null) await list();
                },
        ),
        ListTile(
          leading: const Icon(Icons.folder_open),
          title: Text(
            dir == null ? 'Открыть проект' : path.basename(dir!),
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
          ),
          onTap: busy || loading ? null : choose,
        ),
      ],
    ),
  );
  Widget tabButton(_ChatTab tab) {
    final selected = active == tab;
    return Container(
      key: tab.label,
      width: 182,
      margin: const EdgeInsets.only(right: 3),
      decoration: BoxDecoration(
        color: selected ? panel : Colors.transparent,
        border: Border(
          bottom: BorderSide(
            width: 2,
            color: selected
                ? mint
                : tab == left || tab == right
                ? dim
                : Colors.transparent,
          ),
        ),
      ),
      child: Row(
        children: [
          Expanded(
            child: TextButton(
              onPressed: () => selectTab(tab),
              child: Row(
                children: [
                  if (tab.waiting)
                    const Icon(
                      Icons.notification_important,
                      color: Colors.amber,
                      size: 16,
                    )
                  else if (tab.busy)
                    const Icon(Icons.more_horiz, color: mint, size: 16),
                  Expanded(
                    child: Tooltip(
                      message: title(tab),
                      child: Text(
                        title(tab),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(color: selected ? mint : dim),
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ),
          IconButton(
            onPressed: () => close(tab),
            tooltip: 'Закрыть вкладку',
            icon: const Icon(Icons.close, size: 16),
          ),
        ],
      ),
    );
  }

  bool showFiles = false;
  ProjectFiles? project;
  String? selectedFile;
  int dropGeneration = 0;
  void toggleFiles() {
    if (project != null) setState(() => showFiles = !showFiles);
  }

  Future<void> openDocument({String? projectPath}) async {
    final folder = project, tab = active, id = sid, revision = dropGeneration;
    if (folder == null || ModalRoute.of(context)?.isCurrent != true) return;
    try {
      final file = projectPath == null
          ? await OfficePanel.pick()
          : await folder.checked(projectPath);
      if (!mounted ||
          file == null ||
          folder != project ||
          revision != dropGeneration ||
          tab != active ||
          id != sid) {
        return;
      }
      final draft = await showDialog<String>(
        context: context,
        builder: (_) => OfficePanel(file),
      );
      if (mounted &&
          draft != null &&
          tab == active &&
          id == sid &&
          project == folder) {
        insertDraft(draft);
      }
    } catch (_) {
      if (mounted) notice(context, 'Не удалось открыть документ.');
    }
  }

  void viewFile(String? file) {
    dropGeneration++;
    if (file != null && officeFile(file)) {
      unawaited(openDocument(projectPath: file));
      return;
    }
    setState(() => selectedFile = file);
  }

  Future<void> dropped(DropDoneDetails details) async {
    final files = project;
    if (files == null || ModalRoute.of(context)?.isCurrent != true) return;
    if (details.files.length != 1) {
      notice(context, 'Перетащите один файл из открытого проекта.');
      return;
    }
    final revision = ++dropGeneration;
    try {
      final name = await files.checked(details.files.single.path);
      if (mounted && files == project && dropGeneration == revision) {
        viewFile(name);
      }
    } catch (e) {
      if (mounted && files == project && dropGeneration == revision) {
        notice(context, issue(e));
      }
    }
  }

  Future<void> modules() async {
    final origin = base, id = sid, tab = active;
    if (origin == null || ModalRoute.of(context)?.isCurrent != true) return;
    final chat = tab?.pane.currentState;
    final selected = await showDialog<DesktopModule>(
      context: context,
      builder: (_) => ModuleCatalog(
        hasSession: id != null,
        chatReady: chat != null && !chat.loading,
      ),
    );
    if (!mounted ||
        selected == null ||
        tab != active ||
        origin != base ||
        sid != id) {
      return;
    }
    final Widget panel;
    switch (selected) {
      case DesktopModule.office:
        await openDocument();
        return;
      case DesktopModule.graph:
        await inspectProject();
        return;
      case DesktopModule.files:
        setState(() => showFiles = true);
        return;
      case DesktopModule.terminal:
      case DesktopModule.dictate:
      case DesktopModule.journal:
        if (chat == null ||
            !chat.mounted ||
            chat.loading ||
            chat != active?.pane.currentState) {
          return;
        }
        if (selected == DesktopModule.journal) {
          if (chat.sid == id && id != null && chat.base != null) {
            chat.showJournal();
          }
        } else if (selected == DesktopModule.terminal) {
          if (selectedFile != null) viewFile(null);
          if (chat.shell) {
            chat.termFocus.requestFocus();
          } else {
            chat.toggleTerminal();
          }
        } else if (await confirm(
              context,
              'Начать диктовку?',
              'Микрофон запишет до двух минут речи. Whisper Base распознает запись локально и добавит текст в черновик.',
              'Включить микрофон',
            ) &&
            mounted &&
            chat.mounted &&
            active == tab &&
            chat == active?.pane.currentState &&
            sid == id &&
            origin == base) {
          await chat.speech();
        }
        return;
      case DesktopModule.automations:
        final folder = dir;
        if (folder == null) return;
        final session = await showDialog<String>(
          context: context,
          builder: (_) => AutomationPanel(folder, automationApi(origin)),
        );
        if (!mounted || origin != base || folder != dir || session == null) {
          return;
        }
        await list();
        if (!mounted || origin != base || folder != dir || tab != active) {
          return;
        }
        if (bookmarkedSession(sessions, session) == null) {
          notice(context, 'Сессия ещё не создана или уже удалена.');
          return;
        }
        openSession(session);
        return;
      case DesktopModule.telegram:
        await list();
        if (!mounted || origin != base || tab != active || sid != id) return;
        final ids = sessions.map((e) => e['id'] as String).toSet();
        final route = await showDialog<String>(
          context: context,
          builder: (_) =>
              TelegramPanel((req) => telegramRequest(origin, req), ids),
        );
        if (mounted &&
            origin == base &&
            tab == active &&
            sid == id &&
            route != null) {
          openSession(route);
        }
        return;
      case DesktopModule.mail:
        panel = const MailPanel();
      case DesktopModule.browser:
        panel = const WebPanel();
      case DesktopModule.speech:
        panel = const SpeechPanel();
      case DesktopModule.wasm:
        panel = WasmPanel(projectRoot: project?.root);
      case DesktopModule.mcp:
        panel = ModulePanel((body) => moduleRequest(origin, id!, body));
      case DesktopModule.monitor:
        panel = const MonitorPanel();
      case DesktopModule.inventory:
        panel = const InventoryPanel();
      case DesktopModule.schema:
        panel = const SchemaPanel();
    }
    if (!mounted) return;
    final draft = await showDialog<String>(
      context: context,
      builder: (_) => panel,
    );
    if (mounted &&
        draft != null &&
        origin == base &&
        tab == active &&
        id == sid) {
      insertDraft(draft);
    }
  }

  Future<void> inspectProject() async {
    final current = project;
    final origin = base;
    if (current == null ||
        origin == null ||
        ModalRoute.of(context)?.isCurrent != true) {
      return;
    }
    final result = await showDialog<Inspection>(
      context: context,
      builder: (_) => ProjectInspector(
        origin,
        current.root,
        initial: selectedFile == null
            ? null
            : path
                  .relative(selectedFile!, from: current.root)
                  .replaceAll('\\', '/'),
      ),
    );
    if (result == null || !mounted || current != project) return;
    if (result.draft != null) {
      insertDraft(result.draft!);
      return;
    }
    if (result.path != null) viewFile(path.join(current.root, result.path!));
  }

  void addPath(String name) => insertDraft(jsonEncode(name));
  void insertDraft(String name) {
    final draft = active?.pane.currentState?.draft;
    if (draft == null) return;
    final value = draft.text + (draft.text.isEmpty ? '' : '\n') + name;
    draft.value = TextEditingValue(
      text: value,
      selection: TextSelection.collapsed(offset: value.length),
    );
    viewFile(null);
  }

  Widget workspace(double width) {
    final file = selectedFile;
    final overlay = width < 780 && file != null;
    final previewWidth = file == null
        ? 0.0
        : overlay
        ? width
        : (width * .45).clamp(360.0, 720.0);
    return DropTarget(
      onDragDone: dropped,
      child: Stack(
        children: [
          Positioned.fill(
            right: overlay ? 0 : previewWidth,
            child: Offstage(
              offstage: overlay,
              child: ExcludeFocus(
                excluding: overlay,
                child: panes(overlay ? width : width - previewWidth),
              ),
            ),
          ),
          if (file != null)
            Positioned(
              top: 0,
              bottom: 0,
              right: 0,
              width: previewWidth,
              child: FilePanel(
                project!,
                file,
                addPath,
                () => viewFile(null),
                key: ValueKey(file),
              ),
            ),
        ],
      ),
    );
  }

  Widget panes(double width) {
    const minWidth = 390.0;
    const divider = 10.0;
    final canSplit = width >= 2 * minWidth + divider;
    final double available = width - divider;
    final double start = canSplit
        ? (available * ratio).clamp(minWidth, available - minWidth)
        : 0;
    final pair = right != null && canSplit;
    return Column(
      children: [
        Row(
          children: [
            Expanded(
              child: SingleChildScrollView(
                controller: strip,
                scrollDirection: Axis.horizontal,
                child: Row(children: tabs.map(tabButton).toList()),
              ),
            ),
            IconButton(
              tooltip: 'Новая вкладка · Ctrl+T',
              onPressed: locked ? null : () => openSession(null),
              icon: const Icon(Icons.add),
            ),
            IconButton(
              tooltip: right != null
                  ? 'Одна панель'
                  : canSplit
                  ? 'Разделить экран'
                  : 'Расширьте окно для двух панелей',
              onPressed: !locked && (canSplit || right != null) ? split : null,
              icon: Icon(
                right == null
                    ? Icons.vertical_split_outlined
                    : Icons.crop_square,
              ),
            ),
          ],
        ),
        Expanded(
          child: Stack(
            children: [
              for (final tab in tabs)
                Positioned(
                  key: ObjectKey(tab),
                  top: 0,
                  bottom: 0,
                  left: pair && tab == right ? start + divider : 0,
                  width: pair
                      ? (tab == right ? available - start : start)
                      : width,
                  child: Offstage(
                    offstage: pair
                        ? tab != left && tab != right
                        : tab != active,
                    child: ExcludeFocus(
                      excluding: pair
                          ? tab != left && tab != right
                          : tab != active,
                      child: Focus(
                        onFocusChange: (focused) {
                          if (focused) selectTab(tab);
                        },
                        canRequestFocus: false,
                        child: Listener(
                          behavior: HitTestBehavior.translucent,
                          onPointerDown: (_) => selectTab(tab),
                          child: _ChatPane(
                            key: tab.pane,
                            folder: dir!,
                            session: tab.sid,
                            origin: base!,
                            heading:
                                '${shelf.archived.contains(tab.sid) ? "Архив · " : ""}${title(tab)}',
                            changed: () => changed(tab),
                            refresh: list,
                            read: widget.read,
                            socket: widget.socket,
                            daemon: reconnect,
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
              if (pair)
                Positioned(
                  left: start,
                  width: divider,
                  top: 0,
                  bottom: 0,
                  child: MouseRegion(
                    cursor: SystemMouseCursors.resizeColumn,
                    child: GestureDetector(
                      onHorizontalDragUpdate: (event) => setState(
                        () =>
                            ratio = (ratio + event.delta.dx / available).clamp(
                              minWidth / available,
                              1 - minWidth / available,
                            ),
                      ),
                      onDoubleTap: () => setState(() => ratio = .5),
                      child: const ColoredBox(
                        color: panel,
                        child: Center(
                          child: Icon(
                            Icons.drag_indicator,
                            size: 10,
                            color: dim,
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
            ],
          ),
        ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) => CallbackShortcuts(
    bindings: {
      const SingleActivator(
        LogicalKeyboardKey.keyM,
        control: true,
        shift: true,
      ): modules,
      const SingleActivator(
        LogicalKeyboardKey.keyG,
        control: true,
        shift: true,
      ): inspectProject,
      const SingleActivator(
        LogicalKeyboardKey.keyE,
        control: true,
        shift: true,
      ): toggleFiles,
      const SingleActivator(LogicalKeyboardKey.backquote, control: true): () {
        if (selectedFile != null) viewFile(null);
        active?.pane.currentState?.toggleTerminal();
      },
      const SingleActivator(LogicalKeyboardKey.keyP, control: true):
          pickSession,
      const SingleActivator(LogicalKeyboardKey.keyF, control: true): () {
        active?.pane.currentState?.searchHistory();
      },
      const SingleActivator(LogicalKeyboardKey.keyT, control: true): () =>
          openSession(null),
      const SingleActivator(LogicalKeyboardKey.keyW, control: true): () {
        if (active != null) close(active!);
      },
      const SingleActivator(LogicalKeyboardKey.tab, control: true): () =>
          cycle(1),
      const SingleActivator(
        LogicalKeyboardKey.tab,
        control: true,
        shift: true,
      ): () =>
          cycle(-1),
    },
    child: Focus(
      autofocus: true,
      child: Scaffold(
        body: Row(
          children: [
            rail(),
            Expanded(
              child: Column(
                children: [
                  if (loading) const LinearProgressIndicator(),
                  if (error.isNotEmpty)
                    Text(
                      error,
                      style: const TextStyle(color: Colors.orangeAccent),
                    ),
                  Expanded(
                    child: dir == null
                        ? Center(
                            child: FilledButton.icon(
                              onPressed: loading ? null : choose,
                              icon: const Icon(Icons.folder_open),
                              label: const Text('Выбрать папку'),
                            ),
                          )
                        : LayoutBuilder(
                            builder: (_, constraints) =>
                                workspace(constraints.maxWidth),
                          ),
                  ),
                ],
              ),
            ),
          ],
        ),
      ),
    ),
  );
}

class _ChatPane extends StatefulWidget {
  const _ChatPane({
    super.key,
    required this.folder,
    required this.origin,
    required this.session,
    required this.heading,
    required this.changed,
    required this.refresh,
    required this.daemon,
    required this.read,
    required this.socket,
  });
  final String folder, origin, heading;
  final String? session;
  final VoidCallback changed;
  final Future<void> Function() refresh;
  final Future<String> Function(String) daemon;
  final Future<dynamic> Function(String, String) read;
  final Future<WebSocket> Function(Uri)? socket;
  @override
  State<_ChatPane> createState() => _ChatPaneState();
}

class _ChatPaneState extends State<_ChatPane> {
  final draft = TextEditingController(),
      scroll = ScrollController(keepScrollOffset: false);
  late final String dir = widget.folder;
  String? sid, turn, goal, base;
  final pending = <Json>[];
  String get heading => widget.heading;
  @override
  void initState() {
    super.initState();
    sid = widget.session;
    connect(dir, sid, initial: true);
  }

  @override
  void dispose() {
    ws?.close();
    draftFocus.dispose();
    termFocus.dispose();
    draft.dispose();
    scroll.dispose();
    super.dispose();
  }

  final messages = <ChatLine>[];
  ChatHistory? history;
  Json settings = {};
  Json? selection;
  int contextUsed = 0, contextSize = 0, choiceGeneration = 0;
  bool choosing = false;
  String? appliedEffort;
  Future<void> readChoice() async {
    final origin = base, id = sid;
    if (origin == null || id == null) return;
    final generation = ++choiceGeneration;
    try {
      final view = await sessionChoice(origin, id);
      if (mounted &&
          generation == choiceGeneration &&
          id == sid &&
          origin == base) {
        setState(() => selection = view);
      }
    } catch (_) {
      // Older daemons can still open history. Never write without a revision.
    }
  }

  Future<void> configureModel() async {
    final origin = base, id = sid, socket = ws;
    if (choosing || busy || loading || origin == null || socket == null) return;
    ++choiceGeneration;
    setState(() => choosing = true);
    widget.changed();
    try {
      final view = id == null ? null : await sessionChoice(origin, id);
      if (!mounted || ws != socket || sid != id || busy) return;
      final choice = await showDialog<Json>(
        context: context,
        builder: (_) => ModelPicker(settings, view),
      );
      if (!mounted || ws != socket || sid != id || busy || choice == null) {
        return;
      }
      if (id == null) {
        for (final name in ['model', 'effort']) {
          send({'type': 'setting', 'name': name, 'value': choice[name]});
        }
      } else {
        await sessionChoice(origin, id, choice: choice);
        if (mounted && ws == socket && sid == id) {
          setState(
            () => selection = {
              'selected': choice['model'],
              'selected_effort': choice['effort'],
              'pending': true,
            },
          );
          notice(context, 'Выбор сохранён для следующего запроса.');
        }
      }
    } catch (e) {
      if (mounted && ws == socket) {
        notice(
          context,
          'Выбор не подтверждён. Проверьте настройки чата. ${issue(e)}',
        );
        await readChoice();
      }
    } finally {
      if (mounted) {
        setState(() => choosing = false);
        widget.changed();
      }
    }
  }

  WebSocket? ws;
  String current = '', progress = '', error = '';
  bool busy = false, loading = false, shell = false, opened = false;
  final draftFocus = FocusNode(), termFocus = FocusNode();
  void toggleTerminal({bool close = false}) {
    setState(() {
      opened = !close;
      shell = !close && !shell;
    });
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) (shell ? termFocus : draftFocus).requestFocus();
    });
  }

  bool dictating = false;
  Future<void> speech() async {
    if (dictating) return;
    dictating = true;
    try {
      await dictate(context, draft);
    } finally {
      dictating = false;
      if (mounted) draftFocus.requestFocus();
    }
  }

  void showJournal() {
    final origin = base!;
    final id = sid!;
    showDialog<void>(
      context: context,
      builder: (_) => TaskJournal(
        session: id,
        recovery: (owner, review, after) => localRequest(
          origin,
          review == null
              ? 'sessions/$owner/recovery?family=true${after == null ? "" : "&after=$after"}'
              : 'sessions/$owner/recovery',
          post: review,
        ).timeout(const Duration(seconds: 15)),
        read: (route) async =>
            await widget.read(origin, 'sessions/$id/$route') as Json?,
      ),
    );
  }

  void searchHistory() {
    final origin = base, id = sid;
    if (loading ||
        origin == null ||
        id == null ||
        ModalRoute.of(context)?.isCurrent != true) {
      return;
    }
    showDialog<void>(
      context: context,
      builder: (_) => HistorySearch(
        (route) async =>
            await widget.read(origin, 'sessions/$id/$route') as Json,
      ),
    );
  }

  Future<void> connect(
    String folder,
    String? session, {
    bool initial = false,
  }) async {
    if (busy || loading || choosing) return;
    final prev = ws;
    ws = null;
    prev?.close();
    setState(() {
      settings = {};
      choiceGeneration++;
      selection = null;
      appliedEffort = null;
      contextUsed = contextSize = 0;
      loading = true;
      messages.clear();
      history = null;
      pending.clear();
      current = error = progress = '';
      turn = goal = null;
    });
    try {
      base = initial ? widget.origin : await widget.daemon(folder);
      if (!mounted) return;

      if (session != null) {
        final origin = base!;
        final id = session;
        final saved = ChatHistory(
          (route) async =>
              await widget.read(origin, 'sessions/$id/$route') as Json,
        );
        await saved.older();
        if (!mounted) return;
        // A retry without a cursor could pull new live replies into history.
        if (!saved.hasSnapshot) {
          throw Exception(saved.failure ?? 'Не удалось загрузить историю.');
        }
        history = saved;
      }
      final url = Uri.parse(base!).replace(
        scheme: 'ws',
        path: '/api/chat',
        queryParameters: {'live_snapshots': 'true', 'workspace': folder},
      );
      final socket =
          await (widget.socket?.call(url) ??
              WebSocket.connect(
                url.toString(),
                customClient: HttpClient()..findProxy = (_) => 'DIRECT',
              ));
      if (!mounted) {
        socket.close();
        return;
      }
      ws = socket;
      void lost() {
        if (mounted && ws == socket) {
          setState(() {
            ws = null;
            busy = false;
            pending.clear();
            error =
                'Связь прервана. Подключитесь снова, чтобы проверить состояние задачи.';
          });
          widget.changed();
        }
      }

      socket.listen(
        (data) {
          if (mounted && ws == socket) event(socket, jsonDecode(data));
        },
        onError: (_) => lost(),
        onDone: lost,
      );
      if (session != null) {
        send({'type': 'attach', 'session': session});
      }
      bottom();
    } catch (e) {
      error = issue(e);
    } finally {
      if (mounted) setState(() => loading = false);
    }
  }

  void send(Json event) => ws?.add(jsonEncode(event));
  Json? team;
  Future<void> chooseTeam() async {
    final origin = base, id = sid, socket = ws;
    if (origin == null || socket == null || choosing || busy || loading) {
      return;
    }
    setState(() => choosing = true);
    try {
      final data =
          await widget.read(
                origin,
                id == null ? 'team-roles' : 'sessions/$id/teams',
              )
              as Json;
      if (!mounted ||
          origin != base ||
          sid != id ||
          socket != ws ||
          busy ||
          ModalRoute.of(context)?.isCurrent != true) {
        return;
      }
      if (data['roles'] is! Json) {
        throw const FormatException();
      }
      final selection = await showDialog<Json>(
        context: context,
        builder: (_) => TeamPanel(data, team),
      );
      if (mounted &&
          origin == base &&
          sid == id &&
          ws == socket &&
          !busy &&
          selection != null) {
        setState(() => team = selection.isEmpty ? null : selection);
      }
    } catch (_) {
      if (mounted) {
        notice(
          context,
          'Не удалось загрузить команды. Проверьте версию rookd.',
        );
      }
    } finally {
      if (mounted) {
        setState(() => choosing = false);
      }
    }
  }

  void submit() {
    final text = draft.text.trim();
    if (text.isEmpty || busy || choosing || ws == null) return;
    send({
      'type': 'prompt',
      'session': sid,
      'text': text,
      'id': randomId(),
      'options': {if (team != null) 'team': team},
    });
    setState(() {
      messages.add(ChatLine(true, text));
      team = null;
      busy = true;
      turn = goal = null;
      error = progress = current = '';
      draft.clear();
    });
    widget.changed();
    bottom();
  }

  void bottom() => WidgetsBinding.instance.addPostFrameCallback((_) {
    if (scroll.hasClients) scroll.jumpTo(scroll.position.minScrollExtent);
  });
  Future<void> input(WebSocket socket, Json e) async {
    final frame = <String, dynamic>{'id': e['id']};
    if (e['type'] == 'approval') {
      frame['type'] = 'approval';
      frame['decision'] =
          await confirm(
            context,
            '$heading · ${e["tool"]}',
            e['action'].toString(),
            'Разрешить один раз',
          )
          ? 'once'
          : 'deny';
    } else {
      frame['type'] = 'answers';
      final answers = <List<String>>[];
      for (final q in e['questions']) {
        if (!mounted || ws != socket) return;
        final answer = await ask(
          context,
          '$heading · ${q["question"]}',
          'Ваш ответ',
          info: (q['choices'] as List).join('\n'),
          button: 'Ответить',
        );
        answers.add(answer == null ? [] : [answer]);
      }
      frame['answers'] = answers;
    }
    if (mounted && ws == socket && pending.contains(e)) {
      send(frame);
      setState(() => pending.remove(e));
      widget.changed();
    }
  }

  void event(WebSocket socket, Json e) {
    final follow = !scroll.hasClients || scroll.position.extentBefore < 90;
    switch (e['type']) {
      case 'settings':
        settings = e;
      case 'context':
        if (e['used'] is int &&
            e['size'] is int &&
            e['used'] >= 0 &&
            e['size'] > 0) {
          contextUsed = e['used'];
          contextSize = e['size'];
        }
      case 'model_request':
        appliedEffort = '${e["model"]} · ${e["effort"]}';
      case 'attached':
        if (e['session'] != sid) return;

        readChoice();
        busy = e['running'] == true;
      case 'snapshot':
        busy = e['running'] == true;
      case 'started':
        sid = e['session'];

        busy = true;
      case 'turn':
        turn = e['id'];
      case 'goal':
        goal = e['generation'];
      case 'step':
        progress = "Шаг ${e['at']} из ${e['of']}";
      case 'tool':
        progress = (e['name'] ?? e['tool'] ?? 'Инструмент').toString();
      case 'text':
        current += e['text'];
      case 'approval':
      case 'ask':
        if (!pending.any((entry) => entry['id'] == e['id'])) pending.add(e);
      case 'secret_request':
        error = 'Для ввода секрета откройте сессию в Rook TUI.';
      case 'done':
      case 'failed':
      case 'error':
      case 'cancelled':
        pending.clear();
        final reply = e['reply'] ?? current;
        if (reply.isNotEmpty) messages.add(ChatLine(false, reply as String));
        current = '';
        busy = false;
        progress = '';
        turn = goal = null;
        error =
            e['message'] ??
            (e['type'] == 'cancelled'
                ? 'Остановлено'
                : !['end_turn', 'stop', null].contains(e['stopped'])
                ? 'Остановка · ${e["stopped"]}'
                : '');
        readChoice();
        widget.refresh();
      default:
        return;
    }
    setState(() {});
    if (const {
      'started',
      'attached',
      'snapshot',
      'approval',
      'ask',
      'done',
      'failed',
      'error',
      'cancelled',
    }.contains(e['type'])) {
      widget.changed();
    }
    if (follow) bottom();
  }

  @override
  Widget build(BuildContext context) => Column(
    children: [
      Padding(
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
        child: Row(
          children: [
            Expanded(
              child: Text(
                heading,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(color: dim),
              ),
            ),
            if (sid != null && base != null)
              IconButton(
                tooltip: 'Поиск в истории · Ctrl+F',
                onPressed: loading ? null : searchHistory,
                icon: const Icon(Icons.search),
              ),
            if (sid != null && base != null)
              IconButton(
                onPressed: loading ? null : showJournal,
                tooltip: 'Журнал задачи',
                icon: const Icon(Icons.fact_check_outlined),
              ),
            IconButton(
              tooltip: 'Команда и роли',
              onPressed: busy || loading || choosing || ws == null
                  ? null
                  : chooseTeam,
              icon: Icon(
                Icons.groups_outlined,
                color: team == null ? dim : mint,
              ),
            ),
            if (sid != null && base != null)
              ContextUsage(
                contextUsed,
                contextSize,
                load: loading
                    ? null
                    : () async =>
                          await widget.read(
                                base!,
                                'sessions/$sid/context?workspace=${Uri.encodeQueryComponent(dir)}',
                              )
                              as Json,
              ),
            if (settings['models'] is List && settings['efforts'] is List)
              Flexible(
                child: TextButton(
                  onPressed: busy || loading || choosing || ws == null
                      ? null
                      : configureModel,
                  child: Tooltip(
                    message: appliedEffort == null
                        ? 'Модель и рассуждения'
                        : 'Последний запрос · $appliedEffort',
                    child: Text(
                      '${selection?["selected"] ?? settings["model"]} · ${selection?["selected_effort"] ?? settings["effort"]} ▾',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                ),
              ),
            IconButton(
              onPressed: toggleTerminal,
              tooltip: 'Терминал',
              icon: Icon(Icons.terminal, color: shell ? mint : dim),
            ),
            IconButton(
              onPressed: busy || loading || choosing
                  ? null
                  : () => connect(dir, sid),
              tooltip: 'Обновить',
              icon: const Icon(Icons.refresh),
            ),
          ],
        ),
      ),
      if (loading) const LinearProgressIndicator(),
      Expanded(
        child: Center(
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 920),
            child: Column(
              children: [
                Expanded(
                  child:
                      messages.isEmpty &&
                          !busy &&
                          history?.more != true &&
                          (history?.saved.isEmpty ?? true)
                      ? Center(
                          child: SingleChildScrollView(
                            child: Column(
                              children: [
                                const Icon(
                                  Icons.castle_outlined,
                                  color: mint,
                                  size: 48,
                                ),
                                const SizedBox(height: 16),
                                Text(
                                  'Чем помочь?',
                                  style: const TextStyle(
                                    fontWeight: FontWeight.w600,
                                    fontSize: 30,
                                  ),
                                ),
                                const SizedBox(height: 18),
                                Wrap(
                                  spacing: 8,
                                  children: [
                                    for (final s in [
                                      'Объясни структуру проекта',
                                      'Проверь изменения',
                                      'Найди пробелы в тестах',
                                    ])
                                      ActionChip(
                                        label: Text(s),
                                        onPressed: () => draft.text = s,
                                      ),
                                  ],
                                ),
                              ],
                            ),
                          ),
                        )
                      : ChatFeed(
                          history: history,
                          live: messages,
                          current: current,
                          scroll: scroll,
                        ),
                ),
                if (error.isNotEmpty)
                  ConstrainedBox(
                    constraints: const BoxConstraints(maxHeight: 95),
                    child: SingleChildScrollView(
                      child: SelectableText(
                        error,
                        style: const TextStyle(color: Colors.orangeAccent),
                      ),
                    ),
                  ),
                if (pending.isNotEmpty && ws != null)
                  FilledButton.icon(
                    onPressed: () => input(ws!, pending.first),
                    icon: const Icon(Icons.notification_important),
                    label: Text(
                      pending.first['type'] == 'approval'
                          ? 'Проверить действие'
                          : 'Ответить на вопрос',
                    ),
                  ),
                if (busy)
                  Text(
                    progress.isEmpty ? 'Rook работает…' : progress,
                    style: const TextStyle(color: mint),
                  ),
                if (team != null)
                  Row(
                    children: [
                      Expanded(
                        child: Text(
                          'Следующий запрос · ${team!["name"]} / ${team!["role"] ?? "координатор"}',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: const TextStyle(color: mint),
                        ),
                      ),
                      IconButton(
                        onPressed: choosing
                            ? null
                            : () => setState(() => team = null),
                        tooltip: 'Снять выбор команды',
                        icon: const Icon(Icons.close),
                      ),
                    ],
                  ),
                if (ws != null && !choosing)
                  Compose(
                    draft,
                    submit,
                    busy: busy,
                    stop: turn == null && goal == null
                        ? null
                        : () => send({
                            'type': 'stop',
                            'id': randomId(),
                            'session': sid,
                            'generation': goal,
                            if (goal == null) 'turn': turn,
                          }),
                    mic: speech,
                    focus: draftFocus,
                  ),
              ],
            ),
          ),
        ),
      ),
      if (opened)
        Offstage(
          offstage: !shell,
          child: SizedBox(
            height: MediaQuery.sizeOf(context).height * .37,
            child: ExcludeFocus(
              excluding: !shell,
              child: Console(
                dir,
                draft,
                key: ValueKey(dir),
                focus: termFocus,
                onEnd: () => toggleTerminal(close: true),
                onShare: () => draftFocus.requestFocus(),
                onHide: toggleTerminal,
              ),
            ),
          ),
        ),
    ],
  );
}
