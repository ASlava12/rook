import 'dart:convert';
import 'package:flutter/material.dart';
import 'common.dart';
import 'journal.dart';

class HistorySearch extends StatefulWidget {
  const HistorySearch(this.read, {super.key});
  final JournalRead read;
  @override
  State<HistorySearch> createState() => _HistorySearchState();
}

class _HistorySearchState extends State<HistorySearch> {
  final query = TextEditingController();
  final hits = <Json>[];
  Json? next;
  int generation = 0, scanned = 0;
  bool busy = false, searched = false;
  String? failure;

  @override
  void dispose() {
    query.dispose();
    super.dispose();
  }

  void clear() {
    generation++;
    hits.clear();
    next = null;
    busy = searched = false;
    scanned = 0;
    failure = null;
  }

  Future<void> run({bool more = false}) async {
    if (busy) return;
    final text = query.text.trim();
    if (!more) clear();
    final token = ++generation;
    if (text.isEmpty || utf8.encode(text).length > 256) {
      setState(() => failure = 'Введите текст от 1 до 256 байт UTF-8.');
      return;
    }
    setState(() {
      busy = true;
      failure = null;
    });
    try {
      // Skip a bounded number of empty pages. The explicit continuation
      // cursor keeps one snapshot even when the current turn is still live.
      for (int i = 0; i < 4; i++) {
        final cursor = next;
        final params = {
          'q': text,
          if (cursor != null)
            for (final k in ['seq', 'offset', 'through'])
              k: cursor[k].toString(),
        };
        final page = await widget.read(
          Uri(path: 'history/search', queryParameters: params).toString(),
        );
        if (!mounted || token != generation) return;
        final rows = (page!['hits'] as List).cast<Json>().toList();
        final after = page['next'] as Json?;
        if (after != null) {
          final seq = after['seq'] as int,
              offset = after['offset'] as int,
              through = after['through'] as int;
          final oldSeq = cursor?['seq'] as int? ?? 0;
          final oldOffset = cursor?['offset'] as int? ?? 0;
          if (seq < oldSeq ||
              offset < 0 ||
              seq > through ||
              (seq == oldSeq && offset <= oldOffset) ||
              (cursor != null && through != cursor['through'])) {
            throw const FormatException('Некорректная позиция поиска.');
          }
        }
        for (final row in rows) {
          if (row['seq'] is! int ||
              row['offset'] is! int ||
              row['snippet'] is! String) {
            throw const FormatException('Некорректный результат поиска.');
          }
        }
        scanned += page['scanned_events'] as int;
        hits.addAll(rows);
        searched = true;
        next = after;
        if (rows.isNotEmpty || after == null) break;
      }
    } catch (e) {
      if (mounted && token == generation) failure = issue(e);
    } finally {
      if (mounted && token == generation) setState(() => busy = false);
    }
  }

  void open(Json hit) {
    showDialog<void>(
      context: context,
      builder: (c) => AlertDialog(
        title: Text('Запись #${hit["seq"]}'),
        content: SizedBox(
          width: 660,
          child: SingleChildScrollView(
            child: EventPage(
              read: widget.read,
              seq: hit['seq'],
              startOffset: hit['offset'],
            ),
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(c),
            child: const Text('Закрыть'),
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) => Dialog(
    child: SizedBox(
      width: 700,
      height: 540,
      child: Padding(
        padding: const EdgeInsets.all(18),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(
              children: [
                Expanded(
                  child: TextField(
                    controller: query,
                    autofocus: true,
                    onChanged: (_) => setState(clear),
                    onSubmitted: (_) => run(),
                    decoration: InputDecoration(
                      hintText: 'Поиск в истории чата',
                      suffixIcon: IconButton(
                        tooltip: 'Найти',
                        onPressed: busy ? null : () => run(),
                        icon: const Icon(Icons.search),
                      ),
                    ),
                  ),
                ),
                IconButton(
                  tooltip: 'Закрыть поиск',
                  onPressed: () => Navigator.pop(context),
                  icon: const Icon(Icons.close),
                ),
              ],
            ),
            const SizedBox(height: 12),
            if (busy) const LinearProgressIndicator(),
            if (failure != null)
              Text(
                failure!,
                style: const TextStyle(color: Colors.orangeAccent),
              ),
            Text(
              searched
                  ? 'Найдено записей: ${hits.length} · просмотрено: $scanned'
                  : 'Сообщения, вызовы инструментов и служебные записи',
              style: const TextStyle(color: dim, fontSize: 12),
            ),
            Expanded(
              child: hits.isEmpty && searched && next == null
                  ? const Center(child: Text('Ничего не найдено'))
                  : ListView.builder(
                      itemCount: hits.length,
                      itemBuilder: (_, i) {
                        final hit = hits[i];
                        return ListTile(
                          onTap: () => open(hit),
                          title: Text(
                            ['#${hit["seq"]}', hit['kind'], hit['label']]
                                .whereType<String>()
                                .where((s) => s.isNotEmpty)
                                .join(' · '),
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(color: mint, fontSize: 12),
                          ),
                          subtitle: Text(
                            hit['snippet'],
                            maxLines: 3,
                            overflow: TextOverflow.ellipsis,
                          ),
                        );
                      },
                    ),
            ),
            if (next != null)
              TextButton(
                onPressed: busy ? null : () => run(more: true),
                child: Text(
                  failure == null ? 'Продолжить поиск' : 'Повторить загрузку',
                ),
              ),
          ],
        ),
      ),
    ),
  );
}
