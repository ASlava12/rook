import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'common.dart';

String sessionTitle(Json row) {
  final title = (row['title'] as String?)?.trim();
  return title == null || title.isEmpty ? row['id'] : title;
}

// Local presentation only. Never copy titles, user text or paths into preferences.
class SessionShelf {
  SessionShelf(this.prefs);
  final SharedPreferencesAsync prefs;
  static const key = 'desktop.sessionShelf.v1';
  final pinned = <String>{}, archived = <String>{};
  bool ready = false;
  int revision = 0;
  Future<void> load() async {
    final entries = await prefs.getStringList(key) ?? [];
    for (final item in entries) {
      if (item.startsWith('p:')) pinned.add(item.substring(2));
      if (item.startsWith('a:')) archived.add(item.substring(2));
    }
    pinned.removeAll(archived);
    ready = true;
    revision++;
  }

  Future<void> update(String id, String action) async {
    if (!ready) throw StateError('Настройки истории недоступны');
    final p = {...pinned}..remove(id);
    final a = {...archived}..remove(id);
    if (action == 'pin') p.add(id);
    if (action == 'archive') a.add(id);
    await prefs.setStringList(key, [
      for (final i in p) 'p:$i',
      for (final i in a) 'a:$i',
    ]);
    revision++;
    pinned
      ..clear()
      ..addAll(p);
    archived
      ..clear()
      ..addAll(a);
  }

  List<Json> find(List<Json> rows, String query, {bool? archive}) {
    final words = query.trim().toLowerCase().split(RegExp(r'\s+'));
    final top = <Json>[], recent = <Json>[], old = <Json>[];
    for (final row in rows) {
      final id = row['id'] as String;
      final hidden = archived.contains(id);
      if (archive != null && hidden != archive) continue;
      if (query.isNotEmpty) {
        final label = [
          sessionTitle(row),
          id,
          row['model'],
          row['agent'],
          row['goal'],
        ].whereType<String>().join(' ').toLowerCase();
        if (!words.every(label.contains)) continue;
      }
      (hidden
              ? old
              : pinned.contains(id)
              ? top
              : recent)
          .add(row);
    }
    return [...top, ...recent, ...old];
  }
}

class SessionRail extends StatefulWidget {
  const SessionRail({
    super.key,
    required this.shelf,
    required this.rows,
    required this.current,
    required this.open,
    required this.changed,
  });
  final SessionShelf shelf;
  final List<Json> rows;
  final String? current;
  final ValueChanged<String>? open;
  final VoidCallback changed;
  @override
  State<SessionRail> createState() => _SessionRailState();
}

class _SessionRailState extends State<SessionRail> {
  bool archive = false, writing = false;
  String term = '';
  Object? previous;
  List<Json> filtered = [];
  final search = TextEditingController();
  @override
  void dispose() {
    search.dispose();
    super.dispose();
  }

  Future<void> edit(String id, String action) async {
    if (writing) return;
    setState(() => writing = true);
    try {
      await widget.shelf.update(id, action);
      if (mounted) widget.changed();
    } catch (e) {
      if (mounted) notice(context, 'Не удалось сохранить список. ${issue(e)}');
    } finally {
      if (mounted) setState(() => writing = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    // Streaming tokens rebuild Desktop frequently. Refilter only when the
    // session snapshot, local labels or the user's search changes.
    final signature = (
      widget.rows,
      widget.shelf,
      widget.shelf.revision,
      term,
      archive,
    );
    if (signature != previous) {
      filtered = widget.shelf.find(widget.rows, term, archive: archive);
      previous = signature;
    }
    final rows = filtered;
    return Column(
      children: [
        TextField(
          controller: search,
          onChanged: (v) => setState(() => term = v),
          onSubmitted: (_) {
            if (rows.isNotEmpty) widget.open?.call(rows.first['id']);
          },
          decoration: InputDecoration(
            isDense: true,
            hintText: 'Найти чат',
            prefixIcon: const Icon(Icons.search, size: 19),
            suffixIcon: term.isEmpty
                ? null
                : IconButton(
                    tooltip: 'Очистить',
                    icon: const Icon(Icons.clear, size: 18),
                    onPressed: () {
                      search.clear();
                      setState(() => term = '');
                    },
                  ),
          ),
        ),
        Row(
          children: [
            Expanded(
              child: Text(
                archive ? 'Архив · ${rows.length}' : 'Чаты · ${rows.length}',
                style: const TextStyle(color: dim),
                overflow: TextOverflow.ellipsis,
              ),
            ),
            IconButton(
              onPressed: () => setState(() => archive = !archive),
              tooltip: archive ? 'К чатам' : 'Открыть архив',
              icon: Icon(
                archive ? Icons.arrow_back : Icons.archive_outlined,
                size: 19,
              ),
            ),
          ],
        ),
        Expanded(
          child: rows.isEmpty
              ? Center(
                  child: Text(
                    term.isNotEmpty
                        ? 'Ничего не найдено'
                        : archive
                        ? 'Архив пуст'
                        : 'Пока нет чатов',
                    style: const TextStyle(color: dim),
                  ),
                )
              : ListView.builder(
                  key: ValueKey((archive, term)),
                  itemCount: rows.length,
                  itemBuilder: (_, i) {
                    final row = rows[i];
                    final id = row['id'] as String;
                    final pin = widget.shelf.pinned.contains(id);
                    return Material(
                      key: ValueKey(id),
                      color: id == widget.current ? bg : Colors.transparent,
                      borderRadius: BorderRadius.circular(9),
                      child: Row(
                        children: [
                          Expanded(
                            child: InkWell(
                              onTap: widget.open == null
                                  ? null
                                  : () => widget.open!(id),
                              child: Padding(
                                padding: const EdgeInsets.symmetric(
                                  vertical: 10,
                                  horizontal: 6,
                                ),
                                child: Row(
                                  children: [
                                    if (pin)
                                      const Padding(
                                        padding: EdgeInsets.only(right: 5),
                                        child: Icon(
                                          Icons.push_pin,
                                          size: 14,
                                          color: mint,
                                        ),
                                      ),
                                    Expanded(
                                      child: Tooltip(
                                        message: '${sessionTitle(row)}\n$id',
                                        child: Text(
                                          sessionTitle(row),
                                          maxLines: 1,
                                          overflow: TextOverflow.ellipsis,
                                          style: TextStyle(
                                            fontSize: 13,
                                            color: id == widget.current
                                                ? mint
                                                : null,
                                          ),
                                        ),
                                      ),
                                    ),
                                  ],
                                ),
                              ),
                            ),
                          ),
                          PopupMenuButton<String>(
                            tooltip: 'Действия с чатом',
                            enabled: widget.shelf.ready && !writing,
                            icon: const Icon(Icons.more_horiz, size: 18),
                            padding: EdgeInsets.zero,
                            constraints: const BoxConstraints(minWidth: 148),
                            onSelected: (action) => edit(id, action),
                            itemBuilder: (_) => [
                              if (!archive)
                                PopupMenuItem(
                                  value: pin ? 'clear' : 'pin',
                                  child: Text(pin ? 'Открепить' : 'Закрепить'),
                                ),
                              PopupMenuItem(
                                value: archive ? 'clear' : 'archive',
                                child: Text(
                                  archive ? 'Вернуть из архива' : 'В архив',
                                ),
                              ),
                            ],
                          ),
                        ],
                      ),
                    );
                  },
                ),
        ),
      ],
    );
  }
}

class SessionPicker extends StatefulWidget {
  const SessionPicker(this.shelf, this.rows, {super.key});
  final SessionShelf shelf;
  final List<Json> rows;
  @override
  State<SessionPicker> createState() => _SessionPickerState();
}

class _SessionPickerState extends State<SessionPicker> {
  final scroll = ScrollController();
  String term = '';
  int index = 0;
  @override
  void dispose() {
    scroll.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final rows = widget.shelf.find(widget.rows, term);
    final extent = MediaQuery.textScalerOf(context).scale(16) * 2.6 + 22;
    void move(int delta) {
      if (rows.isEmpty) return;
      setState(() => index = (index + delta).clamp(0, rows.length - 1));
      if (!scroll.hasClients) return;
      final top = index * extent;
      final bottom = top + extent - scroll.position.viewportDimension;
      if (top < scroll.offset) {
        scroll.jumpTo(top);
      } else if (bottom > scroll.offset) {
        scroll.jumpTo(bottom.clamp(0, scroll.position.maxScrollExtent));
      }
    }

    return Dialog(
      child: SizedBox(
        width: 560,
        height: 480,
        child: Padding(
          padding: const EdgeInsets.all(14),
          child: Column(
            children: [
              CallbackShortcuts(
                bindings: {
                  const SingleActivator(LogicalKeyboardKey.arrowDown): () =>
                      move(1),
                  const SingleActivator(LogicalKeyboardKey.arrowUp): () =>
                      move(-1),
                },
                child: TextField(
                  autofocus: true,
                  decoration: const InputDecoration(
                    prefixIcon: Icon(Icons.search),
                    hintText: 'Чат, цель, модель или ID',
                  ),
                  onChanged: (v) {
                    if (scroll.hasClients) scroll.jumpTo(0);
                    setState(() {
                      term = v;
                      index = 0;
                    });
                  },
                  onSubmitted: (_) {
                    if (rows.isNotEmpty) {
                      Navigator.pop(context, rows[index]['id']);
                    }
                  },
                ),
              ),
              const SizedBox(height: 8),
              Expanded(
                child: rows.isEmpty
                    ? const Center(child: Text('Ничего не найдено'))
                    : ListView.builder(
                        controller: scroll,
                        itemExtent: extent,
                        itemCount: rows.length,
                        itemBuilder: (_, i) {
                          final r = rows[i], id = r['id'] as String;
                          final archive = widget.shelf.archived.contains(id);
                          return Material(
                            color: index == i
                                ? mint.withValues(alpha: .14)
                                : Colors.transparent,
                            child: InkWell(
                              onTap: () => Navigator.pop(context, id),
                              child: Padding(
                                padding: const EdgeInsets.symmetric(
                                  horizontal: 10,
                                ),
                                child: Row(
                                  children: [
                                    Icon(
                                      archive
                                          ? Icons.archive_outlined
                                          : widget.shelf.pinned.contains(id)
                                          ? Icons.push_pin
                                          : Icons.chat_bubble_outline,
                                      size: 18,
                                      color: index == i ? mint : dim,
                                    ),
                                    const SizedBox(width: 12),
                                    Expanded(
                                      child: Column(
                                        mainAxisAlignment:
                                            MainAxisAlignment.center,
                                        crossAxisAlignment:
                                            CrossAxisAlignment.start,
                                        children: [
                                          Text(
                                            sessionTitle(r),
                                            maxLines: 1,
                                            overflow: TextOverflow.ellipsis,
                                          ),
                                          Text(
                                            [
                                              if (archive) 'Архив',
                                              r['model'],
                                              id,
                                            ].whereType<String>().join(' · '),
                                            maxLines: 1,
                                            overflow: TextOverflow.ellipsis,
                                            style: const TextStyle(
                                              fontSize: 12,
                                              color: dim,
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
                        },
                      ),
              ),
              const Align(
                alignment: Alignment.centerLeft,
                child: Text(
                  '↑ ↓  Выбор    Enter  Открыть    Esc  Закрыть',
                  style: TextStyle(color: dim, fontSize: 12),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}
