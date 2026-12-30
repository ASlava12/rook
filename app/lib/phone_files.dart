import 'dart:convert';
import 'dart:typed_data';
import 'package:crypto/crypto.dart';
import 'package:flutter/services.dart' show MethodChannel, PlatformException;
import 'package:flutter/material.dart';
import 'common.dart';

const phoneFileMax = 8 * 1024 * 1024;
const _chunk = 4608 * 24;

class PhoneFile {
  PhoneFile(this.name, this.bytes) : hash = sha256.convert(bytes).toString() {
    if (bytes.isEmpty || bytes.length > phoneFileMax) {
      throw const FormatException('Выберите непустой файл до 8 МиБ.');
    }
  }
  final String name, hash;
  final Uint8List bytes;

  Future<String> send(
    String registration,
    Future<Json> Function(Json) call, {
    required bool Function() active,
    required void Function(int) progress,
    void Function(String)? route,
    void Function(int)? resumed,
  }) async {
    int? offset, interruptedEnd;
    int retries = 0, confirmed = 0;
    while (active()) {
      final start = offset ?? 0;
      final end = (start + _chunk - start % _chunk).clamp(0, bytes.length);
      final Json reply;
      try {
        reply = await call({
          'op': 'file',
          'sha256': hash,
          'size': bytes.length,
          'offset': start,
          'data': offset == null
              ? ''
              : base64Encode(Uint8List.sublistView(bytes, start, end)),
        });
      } on PlatformException catch (error) {
        if (!active()) break;
        if (error.code != 'file_interrupted' ||
            offset == null ||
            retries >= 2) {
          rethrow;
        }
        interruptedEnd = end;
        offset = null;
        await Future<void>.delayed(Duration(milliseconds: 400 * ++retries));
        continue;
      }
      if (!active()) break;
      final transport = reply['_transport'];
      if (transport is String) route?.call(transport);
      if (reply['error'] != null) {
        throw FormatException(switch (reply['error']) {
          'inbox_full' =>
            'На ПК заполнена папка phone-inbox. Перенесите готовые файлы из неё.',
          'checksum' => 'Контрольная сумма не совпала. Отправьте файл заново.',
          'denied' => 'На ПК отключён приём файлов.',
          _ => 'ПК не принял файл. Проверьте доступ и повторите.',
        });
      }
      final next = reply['offset'];
      if (interruptedEnd != null) {
        if (next is! int || next < confirmed || next > interruptedEnd) {
          throw const FormatException(
            'Позиция докачки на ПК изменилась. Проверьте файл.',
          );
        }
        interruptedEnd = null;
        resumed?.call(next);
      }
      if (reply['complete'] == true &&
          next == bytes.length &&
          reply['sha256'] == hash &&
          reply['folder'] == '$registration-$hash-${bytes.length}') {
        progress(bytes.length);
        return 'phone-inbox/${reply['folder']}/received.bin';
      }
      if (next is! int ||
          next < 0 ||
          next >= bytes.length ||
          reply['complete'] != false ||
          (offset != null && next != end)) {
        throw const FormatException(
          'ПК не подтвердил передачу. Запросите состояние заново.',
        );
      }
      confirmed = next;
      offset = next;
      progress(next);
    }
    throw const FormatException('Передача приостановлена.');
  }
}

class PhoneFiles extends StatefulWidget {
  const PhoneFiles(this.host, this.registration, this.call, {super.key});
  final String host, registration;
  final Future<Json> Function(Json) call;
  @override
  State<PhoneFiles> createState() => _PhoneFilesState();
}

class _PhoneFilesState extends State<PhoneFiles> with WidgetsBindingObserver {
  final routes = <String>[];
  int? resumedAt;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (busy && file != null && state != AppLifecycleState.resumed) {
      setState(() => paused = true);
    }
  }

  PhoneFile? file;
  int sent = 0;
  bool busy = false, paused = false;
  String status = '', path = '';

  Future<void> pick() async {
    setState(() {
      busy = true;
      // Do not leave a previous document ready to send after a cancelled
      // or rejected selection. A partial upload can be resumed by re-picking.
      file = null;
      sent = 0;
      path = '';
      status = '';
    });
    try {
      final access = await widget.call({'op': 'info'});
      if (!mounted) return;
      if (access['files'] != true) {
        throw const FormatException(
          'На ПК выберите этот телефон, включите «Принимать файлы с телефона» и запустите службу заново.',
        );
      }
      final selected = await const MethodChannel(
        'rook/controller',
      ).invokeMapMethod<String, dynamic>('pickInboxFile');
      if (selected == null || !mounted) return;
      final candidate = PhoneFile(
        selected['name'] as String,
        selected['bytes'] as Uint8List,
      );
      if (mounted) {
        setState(() {
          file = candidate;
        });
      }
    } catch (e) {
      if (mounted) setState(() => status = issue(e));
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  Future<void> send() async {
    final current = file!;
    setState(() {
      busy = true;
      paused = false;
      routes.clear();
      resumedAt = null;
      status = '';
    });
    try {
      final receipt = await current.send(
        widget.registration,
        widget.call,
        active: () => mounted && !paused,
        route: (route) {
          final name = switch (route) {
            'lan' => 'LAN',
            'direct' => 'Прямой P2P',
            'relay' => 'Ретранслятор',
            'p2p' => 'P2P',
            _ => '',
          };
          if (name.isNotEmpty && routes.lastOrNull != name) routes.add(name);
        },
        resumed: (offset) => resumedAt = offset,
        progress: (count) => setState(() => sent = count),
      );
      if (mounted) setState(() => path = receipt);
    } catch (e) {
      if (mounted) setState(() => status = issue(e));
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  @override
  Widget build(BuildContext context) => Scaffold(
    appBar: AppBar(title: const Text('Отправка на ПК')),
    body: SafeArea(
      child: ListView(
        padding: const EdgeInsets.all(20),
        children: [
          Text(widget.host, style: Theme.of(context).textTheme.titleLarge),
          const SizedBox(height: 12),
          const Text(
            'Выберите фото, документ или другой файл до 8 МиБ. На ПК сохранится копия вне проекта. Имя файла и путь не передаются. Модель не получит вложение автоматически.',
          ),
          const SizedBox(height: 16),
          OutlinedButton.icon(
            onPressed: busy ? null : pick,
            icon: const Icon(Icons.attach_file),
            label: const Text('Выбрать файл'),
          ),
          if (file != null) ...[
            const SizedBox(height: 16),
            Text(file!.name, style: Theme.of(context).textTheme.titleMedium),
            SelectableText('SHA-256\n${file!.hash}'),
            const SizedBox(height: 12),
            LinearProgressIndicator(value: sent / file!.bytes.length),
            Text('$sent из ${file!.bytes.length} байт'),
            if (routes.isNotEmpty) Text(routes.join(' → ')),
            if (resumedAt != null) Text('Докачка с отметки $resumedAt байт'),
            if (path.isNotEmpty) ...[
              const Text(
                'ПК подтвердил размер и SHA-256. Файл в профиле Rook',
                style: TextStyle(color: mint),
              ),
              SelectableText(path),
            ] else ...[
              if (busy)
                TextButton(
                  onPressed: paused
                      ? null
                      : () => setState(() => paused = true),
                  child: const Text('Приостановить'),
                )
              else
                FilledButton(
                  onPressed: send,
                  child: Text(
                    sent == 0 ? 'Отправить на ПК' : 'Продолжить передачу',
                  ),
                ),
              const Text(
                'При обрыве во время отправки Rook попробует продолжить дважды. Оставьте приложение открытым.',
              ),
            ],
          ],
          if (status.isNotEmpty)
            Text(status, style: const TextStyle(color: Colors.orangeAccent)),
        ],
      ),
    ),
  );
}
