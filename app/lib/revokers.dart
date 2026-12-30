import 'package:file_selector/file_selector.dart';
import 'package:flutter/material.dart';
import 'common.dart';

class Revokers extends StatefulWidget {
  const Revokers(this.request, {super.key, this.localPeer});
  final String? localPeer;
  final Future<Json> Function(List<String>) request;
  @override
  State<Revokers> createState() => _RevokersState();
}

class _RevokersState extends State<Revokers> {
  List<Json> peers = [];
  String message = '';
  bool busy = false;
  @override
  void initState() {
    super.initState();
    run();
  }

  Future<void> run([Future<void> Function()? task]) async {
    if (busy) return;
    setState(() {
      busy = true;
      message = '';
    });
    try {
      if (task != null) await task();
      peers = ((await widget.request(['revokers']))['peers'] as List)
          .cast<Json>();
    } catch (e) {
      message = issue(e);
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  Future<void> export() async {
    final path = await getSaveLocation(suggestedName: 'rook-pc.der');
    if (path == null || !mounted) return;
    final result = await widget.request([
      'identity',
      '--init',
      '--export-cert',
      path.path,
    ]);
    message =
        "Публичный сертификат сохранён. SHA-256 этого ПК\n${result['pin']}";
  }

  Future<void> add() async {
    final file = await openFile(
      acceptedTypeGroups: [
        const XTypeGroup(label: 'Сертификат Rook', extensions: ['der']),
      ],
    );
    if (file == null || !mounted) return;
    final pin = await ask(
      context,
      'Сверка второго ПК',
      'SHA-256 · 64 знака',
      info: 'Перенесите отпечаток с экрана второго ПК по независимому каналу.',
    ).then((s) => s?.toLowerCase());
    if (pin == null || !mounted) return;
    if (!RegExp(r'^[0-9a-f]{64}$').hasMatch(pin)) {
      throw const FormatException('Проверьте отпечаток SHA-256');
    }
    final address = await ask(
      context,
      'Адрес второго ПК',
      'IP:порт или iroh:…',
      info:
          'Для связи через интернет скопируйте полный P2P-адрес с экрана второго ПК, включая адрес своего ретранслятора. Для прямого TCP укажите, например, 192.168.1.20:9030.',
    );
    if (address == null || !mounted) return;
    final remote = address.startsWith('iroh:') ? address.substring(5) : null;
    if (remote != null && !validPeer(remote)) {
      throw const FormatException('Проверьте полный P2P-адрес второго ПК.');
    }
    if (!await confirm(
          context,
          'Доверить отзыв доступа?',
          '$address\n$pin\nЭтот ПК сможет отзывать доступ телефонов здесь и получать отпечатки телефонов при локальном отзыве. Для связи настройте оба ПК.${networkDisclosure(remote)}',
          'Доверить',
        ) ||
        !mounted) {
      return;
    }
    await widget.request([
      'trust-revoker',
      '--cert',
      file.path,
      '--pin',
      pin,
      '--address',
      address,
    ]);
    message = 'Настройте обратную связь на втором компьютере.';
  }

  Future<void> forget(Json p) async {
    if (!await confirm(
          context,
          'Отключить синхронизацию?',
          "${p['address']}\n${p['pin']}\nНеотправленные отзывы для этого ПК будут удалены. Удалите доверие также на втором ПК.",
          'Отключить',
        ) ||
        !mounted) {
      return;
    }
    await widget.request(['forget-revoker', p['pin']]);
  }

  Future<void> send() async {
    final destinations = peers
        .map((p) => p['address'] as String)
        .where((a) => a.startsWith('iroh:'))
        .map((a) => networkDisclosure(a.substring(5)))
        .toSet();
    if (destinations.isNotEmpty) {
      final accepted = await confirm(
        context,
        'Отправить отзывы по всем маршрутам?',
        'Ручная отправка использует все настроенные адреса, даже если локальный контроллер работает в другой сети.${destinations.join()}',
        'Отправить',
      );
      if (!accepted || !mounted) return;
    }
    final result = await widget.request(['sync-revocations']);
    message =
        "Доставлено ${result['delivered']} · ожидают ${result['pending']}";
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: const Text('Синхронизация отзывов'),
    content: SizedBox(
      width: 600,
      height: 420,
      child: ListView(
        children: [
          const Text(
            'На обоих ПК включите контроллер и обменяйтесь публичными сертификатами. Отзыв действует для телефона во всех проектах. Доступ к заданиям и чатам настраивается отдельно.',
          ),
          if (validPeer(widget.localPeer)) ...[
            const SizedBox(height: 12),
            const Text(
              'P2P-адрес этого ПК',
              style: TextStyle(fontWeight: FontWeight.w600),
            ),
            SelectableText('iroh:${widget.localPeer}'),
          ] else
            const Text(
              'Чтобы увидеть P2P-адрес, запустите контроллер с доступом через интернет из этого окна.',
              style: TextStyle(color: dim),
            ),
          const SizedBox(height: 12),
          Wrap(
            spacing: 8,
            children: [
              OutlinedButton(
                onPressed: busy ? null : () => run(export),
                child: const Text('Сохранить сертификат ПК'),
              ),
              OutlinedButton(
                onPressed: busy ? null : () => run(add),
                child: const Text('Добавить ПК'),
              ),
            ],
          ),
          if (busy && ModalRoute.of(context)?.isCurrent == true)
            const LinearProgressIndicator(),
          if (message.isNotEmpty)
            Padding(
              padding: const EdgeInsets.symmetric(vertical: 12),
              child: SelectableText(message),
            ),
          for (final p in peers)
            ListTile(
              contentPadding: EdgeInsets.zero,
              title: Text(p['address']),
              subtitle: SelectableText(
                [
                  p['pin'],
                  if ((p['address'] as String).startsWith('iroh:') &&
                      (!validPeer(widget.localPeer) ||
                          relayOf(widget.localPeer) != relayOf(p['address'])))
                    'Для автоотправки проверьте режим сети и адрес ретранслятора на обоих ПК.',
                  "Ожидают доставки · ${p['pending']}",
                  if (p['missed'] > 0)
                    "Пропущено · ${p['missed']}. Проверьте доступ на втором ПК вручную.",
                ].join('\n'),
              ),
              trailing: IconButton(
                tooltip: 'Отключить синхронизацию',
                icon: const Icon(Icons.link_off),
                onPressed: busy ? null : () => run(() => forget(p)),
              ),
            ),
        ],
      ),
    ),
    actions: [
      TextButton(
        onPressed: busy ? null : () => run(),
        child: const Text('Обновить'),
      ),
      TextButton(
        onPressed: busy || peers.isEmpty ? null : () => run(send),
        child: const Text('Отправить сейчас'),
      ),
      TextButton(
        onPressed: () => Navigator.pop(context),
        child: const Text('Закрыть'),
      ),
    ],
  );
}
