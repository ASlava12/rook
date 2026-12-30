import 'dart:io';
import 'package:file_selector/file_selector.dart';
import 'package:flutter/material.dart';
import 'package:path/path.dart' as path;
import 'common.dart';

/// No shell, ssh_config, remote command or arbitrary switches.
final class SshTarget {
  SshTarget(this.host, this.user, this.port, {this.identity, this.knownHosts}) {
    final ip = InternetAddress.tryParse(host);
    if (host.isEmpty ||
        host.length > 253 ||
        host.contains('%') ||
        (ip == null &&
            !host
                .split('.')
                .every(
                  RegExp(
                    r'^[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?$',
                  ).hasMatch,
                ))) {
      throw const FormatException('Введите имя сервера или IP без порта.');
    }
    if (!RegExp(r'^[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}$').hasMatch(user)) {
      throw const FormatException('Проверьте имя пользователя SSH.');
    }
    if (port < 1 || port > 65535) {
      throw const FormatException('Допустимые порты от 1 до 65535.');
    }
    for (final file in [identity, knownHosts].whereType<String>()) {
      if (!RegExp(r'^[A-Za-z]:[\\/][^":%$\x00-\x1f]+$').hasMatch(file)) {
        throw const FormatException(
          'Выберите локальный файл без переменных в пути.',
        );
      }
    }
  }
  final String host, user;
  final int port;
  final String? identity, knownHosts;
  String get label =>
      host.contains(':') ? '$user@[$host]:$port' : '$user@$host:$port';
  List<String> arguments() {
    final options = [
      'StrictHostKeyChecking=yes',
      'UpdateHostKeys=no',
      'VerifyHostKeyDNS=no',
      'ForwardAgent=no',
      'ForwardX11=no',
      'ClearAllForwardings=yes',
      'PermitLocalCommand=no',
      'EscapeChar=none',
      'BatchMode=yes',
      'PreferredAuthentications=publickey',
      'ConnectTimeout=10',
      'ServerAliveInterval=20',
      'ServerAliveCountMax=3',
      if (identity != null) 'IdentitiesOnly=yes',
      if (knownHosts != null) ...[
        'GlobalKnownHostsFile=none',
        'UserKnownHostsFile="${knownHosts!.replaceAll('\\', '/')}"',
      ],
    ];
    return [
      '-F',
      'none',
      '-tt',
      for (final value in options) ...['-o', value],
      if (identity != null) ...['-i', identity!],
      '-p',
      port.toString(),
      '-l',
      user,
      host,
    ];
  }
}

class SshDialog extends StatefulWidget {
  const SshDialog({super.key});
  @override
  State<SshDialog> createState() => _SshDialogState();
}

class _SshDialogState extends State<SshDialog> {
  final host = TextEditingController(),
      user = TextEditingController(),
      port = TextEditingController(text: '22');
  String? identity, knownHosts, error;
  bool busy = false;
  @override
  void dispose() {
    host.dispose();
    user.dispose();
    port.dispose();
    super.dispose();
  }

  Future<void> pick(bool key) async {
    setState(() {
      busy = true;
      error = null;
    });
    try {
      final file = await openFile();
      if (!mounted || file == null) return;
      if (key) {
        identity = file.path;
      } else {
        knownHosts = file.path;
      }
    } catch (_) {
      error = 'Ошибка выбора файла.';
    } finally {
      if (mounted) {
        setState(() => busy = false);
      }
    }
  }

  Future<void> connect() async {
    if (busy) return;
    setState(() {
      busy = true;
      error = null;
    });
    try {
      final target = SshTarget(
        host.text.trim(),
        user.text.trim(),
        int.tryParse(port.text.trim(), radix: 10) ?? 0,
        identity: identity,
        knownHosts: knownHosts,
      );
      final ok = await confirm(
        context,
        'Подключиться по SSH?',
        'Сервер — ${target.label}\nКлюч — ${identity ?? 'OpenSSH или ssh-agent'}\nДоверенные серверы — ${knownHosts ?? 'стандартные known_hosts'}\n\nКоманды будут выполняться на сервере. Локальная оболочка останется открытой.',
        'Подключиться',
      );
      if (ok && mounted) {
        Navigator.pop(context, target);
      }
    } on FormatException catch (e) {
      error = e.message;
    } finally {
      if (mounted) {
        setState(() => busy = false);
      }
    }
  }

  Widget fileRow(bool key) {
    final file = key ? identity : knownHosts;
    final title = key ? 'Ключ пользователя' : 'Файл known_hosts';
    return Row(
      children: [
        Expanded(
          child: TextButton.icon(
            onPressed: busy ? null : () => pick(key),
            icon: Icon(key ? Icons.key : Icons.verified_user_outlined),
            label: Text(
              file == null ? title : '$title · ${path.basename(file)}',
              overflow: TextOverflow.ellipsis,
            ),
          ),
        ),
        if (file != null)
          IconButton(
            icon: const Icon(Icons.close),
            tooltip: 'Сбросить выбор',
            onPressed: busy
                ? null
                : () => setState(() {
                    if (key) {
                      identity = null;
                    } else {
                      knownHosts = null;
                    }
                  }),
          ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: const Text('Подключение SSH'),
    scrollable: true,
    content: SizedBox(
      width: 440,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Row(
            children: [
              Expanded(
                child: TextField(
                  autofocus: true,
                  controller: host,
                  enabled: !busy,
                  decoration: const InputDecoration(labelText: 'Сервер'),
                ),
              ),
              const SizedBox(width: 12),
              SizedBox(
                width: 88,
                child: TextField(
                  controller: port,
                  enabled: !busy,
                  decoration: const InputDecoration(labelText: 'Порт'),
                ),
              ),
            ],
          ),
          TextField(
            controller: user,
            enabled: !busy,
            decoration: const InputDecoration(labelText: 'Пользователь'),
          ),
          const SizedBox(height: 12),
          const Text(
            'Нужны проверенная запись known_hosts и ключ OpenSSH. Для ключа с паролем используйте ssh-agent. Подключение без ssh_config и проброса портов.',
          ),
          fileRow(true),
          fileRow(false),
          if (error != null)
            Text(
              error!,
              style: TextStyle(color: Theme.of(context).colorScheme.error),
            ),
        ],
      ),
    ),
    actions: [
      TextButton(
        onPressed: () => Navigator.pop(context),
        child: const Text('Отмена'),
      ),
      FilledButton(
        onPressed: busy ? null : connect,
        child: const Text('Проверить параметры'),
      ),
    ],
  );
}
