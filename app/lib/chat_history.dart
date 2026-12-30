import 'dart:io';
import 'speech.dart';
import 'package:flutter/material.dart';
import 'common.dart';
import 'journal.dart';

class ChatLine {
  const ChatLine(this.user, this.body, {this.truncatedAt});
  final bool user;
  final String body;
  final int? truncatedAt;
}

// One instance per connection. Never append a late page to another session.
class ChatHistory {
  ChatHistory(this.read);
  final Future<Json> Function(String) read;
  final saved = <ChatLine>[]; // newest first, like the reverse scroll view
  int? _before;
  bool more = true, loading = false;
  String? failure;
  bool get hasSnapshot => _before != null || !more;

  Future<void> older() async {
    if (loading || !more) return;
    loading = true;
    failure = null;
    try {
      // Do not scan an entire long tool run for one visible message.
      for (var i = 0; i < 4 && more; i++) {
        final before = _before;
        final page = await read(
          before == null ? 'history' : 'history?before=$before',
        );
        final previous = page['previous'] as int?;
        if (previous != null &&
            (previous <= 0 || (before != null && previous >= before))) {
          throw const FormatException(
            'Не удалось перейти к предыдущей странице.',
          );
        }
        final rows = (page['items'] as List).cast<Json>().reversed;
        final lines = <ChatLine>[];
        for (final e in rows) {
          if (e['internal'] != false ||
              !const {'user', 'assistant', 'reply'}.contains(e['kind'])) {
            continue;
          }
          final seq = e['seq'] as int;
          if (before != null && seq >= before) continue;
          lines.add(
            ChatLine(
              e['kind'] == 'user',
              e['body'] ?? '',
              truncatedAt: e['truncated'] == true ? seq : null,
            ),
          );
        }
        saved.addAll(lines);
        _before = previous;
        more = previous != null;
        if (lines.isNotEmpty) break;
      }
    } catch (e) {
      failure = issue(e);
    } finally {
      loading = false;
    }
  }
}

class ChatFeed extends StatefulWidget {
  const ChatFeed({
    super.key,
    required this.history,
    required this.live,
    required this.current,
    required this.scroll,
  });
  final ChatHistory? history;
  final List<ChatLine> live;
  final String current;
  final ScrollController scroll;
  @override
  State<ChatFeed> createState() => _ChatFeedState();
}

class _ChatFeedState extends State<ChatFeed> {
  Future<void> previous() async {
    final history = widget.history!;
    final request = history.older();
    setState(() {});
    await request;
    if (mounted && history == widget.history) setState(() {});
  }

  @override
  Widget build(BuildContext context) {
    final history = widget.history;
    final streaming = widget.current.isNotEmpty;
    final live = widget.live;
    return ListView.builder(
      reverse: true,
      controller: widget.scroll,
      padding: const EdgeInsets.all(18),
      itemCount:
          (streaming ? 1 : 0) +
          live.length +
          (history?.saved.length ?? 0) +
          (history?.more == true ? 1 : 0),
      itemBuilder: (_, index) {
        if (streaming && index == 0) {
          return bubble(ChatLine(false, widget.current), streaming: true);
        }
        final i = index - (streaming ? 1 : 0);
        if (i < live.length) return bubble(live[live.length - i - 1]);
        final pos = i - live.length;
        if (pos < history!.saved.length) return bubble(history.saved[pos]);
        return Column(
          children: [
            if (history.failure != null)
              Text(
                history.failure!,
                style: const TextStyle(color: Colors.orangeAccent),
              ),
            TextButton.icon(
              onPressed: history.loading ? null : previous,
              icon: const Icon(Icons.expand_less),
              label: Text(
                history.loading
                    ? 'Загрузка…'
                    : history.failure != null
                    ? 'Повторить загрузку'
                    : 'Показать более ранние сообщения',
              ),
            ),
          ],
        );
      },
    );
  }

  void full(ChatLine line) {
    final read = widget.history!.read;
    showDialog<void>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text(line.user ? 'Сообщение' : 'Ответ Rook'),
        content: SizedBox(
          width: 640,
          child: SingleChildScrollView(
            child: EventPage(
              read: read,
              seq: line.truncatedAt!,
              goal: line.user,
              chatOnly: true,
            ),
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context),
            child: const Text('Закрыть'),
          ),
        ],
      ),
    );
  }

  Widget bubble(ChatLine line, {bool streaming = false}) => Align(
    alignment: line.user ? Alignment.centerRight : Alignment.centerLeft,
    child: Container(
      margin: const EdgeInsets.symmetric(vertical: 9),
      padding: const EdgeInsets.all(16),
      decoration: BoxDecoration(
        color: line.user ? const Color(0xff20443e) : Colors.transparent,
        borderRadius: BorderRadius.circular(18),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (!line.user)
            Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                const Text(
                  'ROOK',
                  style: TextStyle(
                    color: mint,
                    letterSpacing: 2,
                    fontSize: 11,
                    fontWeight: FontWeight.bold,
                  ),
                ),
                if (Platform.isWindows &&
                    !streaming &&
                    line.truncatedAt == null &&
                    line.body.trim().isNotEmpty)
                  IconButton(
                    tooltip: 'Озвучить ответ',
                    visualDensity: VisualDensity.compact,
                    icon: const Icon(Icons.volume_up_outlined, size: 17),
                    onPressed: () => showDialog<void>(
                      context: context,
                      builder: (_) => SpeechPanel(text: line.body),
                    ),
                  ),
              ],
            ),
          SelectableText(
            line.body,
            style: const TextStyle(height: 1.55, fontSize: 15),
          ),
          if (line.truncatedAt != null)
            TextButton(
              onPressed: () => full(line),
              child: const Text("Открыть полностью"),
            ),
        ],
      ),
    ),
  );
}
