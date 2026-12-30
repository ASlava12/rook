import 'dart:convert';
import 'dart:math';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

typedef Json = Map<String, dynamic>;
const mint = Color(0xff76e1bc),
    dim = Color(0xff9caab5),
    panel = Color(0xff182128),
    bg = Color(0xff10171d);
String hex(Iterable<int> bytes) =>
    bytes.map((e) => e.toRadixString(16).padLeft(2, '0')).join();
String randomId([int n = 16]) {
  final rng = Random.secure();
  return hex(List.generate(n, (_) => rng.nextInt(256)));
}

String issue(Object e) => e is PlatformException
    ? e.message ?? 'Ошибка подключения'
    : e.toString().replaceFirst('Exception: ', '');
void notice(BuildContext c, String text) {
  if (!c.mounted) return;
  ScaffoldMessenger.of(c)
    ..hideCurrentSnackBar()
    ..showSnackBar(SnackBar(content: Text(text)));
}

Future<String?> ask(
  BuildContext context,
  String title,
  String label, {
  String initial = '',
  bool multiline = false,
  String button = 'Сохранить',
  String? info,
}) async {
  final field = TextEditingController(text: initial);
  return showDialog<String>(
    context: context,
    builder: (c) => AlertDialog(
      scrollable: true,
      title: Text(title),
      content: SizedBox(
        width: 430,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            if (info != null)
              Padding(
                padding: const EdgeInsets.only(bottom: 16),
                child: SelectableText(info),
              ),
            TextField(
              controller: field,
              autofocus: true,
              decoration: InputDecoration(labelText: label),
              minLines: multiline ? 3 : 1,
              maxLines: multiline ? 10 : 1,
              onSubmitted: multiline ? null : (v) => Navigator.pop(c, v.trim()),
            ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.pop(c),
          child: const Text('Отмена'),
        ),
        FilledButton(
          onPressed: () => Navigator.pop(c, field.text.trim()),
          child: Text(button),
        ),
      ],
    ),
  );
}

Future<bool> confirm(
  BuildContext context,
  String title,
  String message,
  String action,
) async =>
    await showDialog<bool>(
      context: context,
      builder: (c) => AlertDialog(
        title: Text(title),
        scrollable: true,
        content: Text(message),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(c, false),
            child: const Text('Отмена'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(c, true),
            child: Text(action),
          ),
        ],
      ),
    ) ??
    false;
Widget brand() => const Row(
  mainAxisSize: MainAxisSize.min,
  children: [
    Icon(Icons.castle_outlined, color: mint, size: 26),
    SizedBox(width: 10),
    Text(
      'Rook',
      style: TextStyle(
        fontSize: 22,
        fontWeight: FontWeight.w700,
        letterSpacing: -.6,
      ),
    ),
  ],
);

class Compose extends StatelessWidget {
  const Compose(
    this.field,
    this.submit, {
    super.key,
    this.busy = false,
    this.stop,
    this.mic,
    this.focus,
    this.hint = 'Задача для Rook…',
  });
  final TextEditingController field;
  final FocusNode? focus;
  final VoidCallback submit;
  final VoidCallback? stop, mic;
  final bool busy;
  final String hint;
  @override
  Widget build(BuildContext context) => Container(
    margin: const EdgeInsets.fromLTRB(14, 8, 14, 14),
    padding: const EdgeInsets.fromLTRB(16, 6, 8, 6),
    decoration: BoxDecoration(
      color: panel,
      borderRadius: BorderRadius.circular(22),
      border: Border.all(color: const Color(0xff38464f)),
    ),
    child: Row(
      children: [
        Expanded(
          child: CallbackShortcuts(
            bindings: {
              const SingleActivator(
                LogicalKeyboardKey.enter,
                control: true,
              ): () {
                if (!busy) submit();
              },
            },
            child: TextField(
              controller: field,
              focusNode: focus,
              minLines: 1,
              maxLines: 6,
              decoration: InputDecoration(
                hintText: hint,
                border: InputBorder.none,
              ),
            ),
          ),
        ),
        if (mic != null)
          IconButton(
            tooltip: 'Диктовка',
            onPressed: mic,
            icon: const Icon(Icons.mic_none),
          ),
        IconButton.filled(
          tooltip: busy ? 'Остановить' : 'Отправить',
          onPressed: busy ? stop : submit,
          icon: Icon(busy ? Icons.stop_rounded : Icons.arrow_upward_rounded),
        ),
      ],
    ),
  );
}

bool validRelay(String value) {
  final m = RegExp(
    r'^https://([A-Za-z0-9.-]{1,253})(?::([1-9][0-9]{0,4}))?$',
  ).firstMatch(value);
  if (m == null || int.parse(m[2] ?? '443') > 65535) return false;
  final host = m[1]!;
  final parts = host.split('.');
  if (parts.any(
    (v) => v.isEmpty || v.length > 63 || v.startsWith('-') || v.endsWith('-'),
  )) {
    return false;
  }
  if (RegExp(r'^(?:\d+|0[xX][a-fA-F0-9]+)$').hasMatch(parts.last)) {
    return parts.length == 4 &&
        parts.every(
          (v) => int.tryParse(v)?.toString() == v && int.parse(v) <= 255,
        );
  }
  return true;
}

bool validPeer(Object? peer) {
  if (peer is! String) return false;
  final parts = peer.split('@');
  return RegExp(r'^[a-f0-9]{64}$').hasMatch(parts.first) &&
      (parts.length == 1 || parts.length == 2 && validRelay(parts.last));
}

String? relayOf(String? peer) =>
    peer != null && peer.contains('@') ? peer.split('@').last : null;
String networkDisclosure(String? peer) {
  if (peer == null) return '';
  final relay = relayOf(peer);
  return relay == null
      ? '\nПоиск через Mainline и серверы n0 раскрывает сетевые метаданные.'
      : '\nСвой ретранслятор iroh — $relay. Без Mainline и серверов n0. Проверьте адрес на ПК.';
}

Json parseInvite(String raw) {
  if (raw.length > 1024) throw const FormatException('Слишком большой код');
  final v = jsonDecode(raw);
  if (v is! Json ||
      (v.containsKey('peer') && !validPeer(v['peer'])) ||
      v['v'] != (relayOf(v['peer']) == null ? 1 : 2) ||
      v['host'] is! String ||
      !validIP(v['host']) ||
      ![
        'port',
        'pairPort',
      ].every((k) => v[k] is int && v[k] > 0 && v[k] <= 65535) ||
      v['invite'] is! String ||
      !RegExp(r'^rook-pair:v1:[\w-]{43}:[\w-]{43}$').hasMatch(v['invite'])) {
    throw const FormatException('Ожидается QR-код Rook');
  }
  return v;
}

bool validIP(String host) {
  final parts = host.split('.');
  return parts.length == 4 &&
      parts.every(
        (s) => RegExp(r'^(0|[1-9]\d{0,2})$').hasMatch(s) && int.parse(s) < 256,
      ) &&
      int.parse(parts.first) > 0 &&
      int.parse(parts.first) < 224;
}
