part of 'module_command.dart';

class ServiceRow {
  const ServiceRow(this.name, this.state, this.detail, this.attention);
  final String name, state, detail;
  final bool attention;
}

enum Inventory {
  docker('Docker', [
    '/usr/bin/docker',
    '--host',
    'unix:///var/run/docker.sock',
    'container',
    'ls',
    '--all',
    '--format',
    '{{.Names}}|{{.State}}|{{.Status}}',
  ]),
  systemd('systemd', [
    '/usr/bin/systemctl',
    '--system',
    '--no-pager',
    '--no-ask-password',
    '--plain',
    '--all',
    '--type=service',
    '--output=json',
    'list-units',
  ]);

  const Inventory(this.title, this.command);
  final String title;
  final List<String> command;

  List<ServiceRow> parse(String text) {
    const invalid = FormatException(
      'Неожиданный формат списка служб или контейнеров.',
    );
    final rows = <ServiceRow>[];
    final names = <String>{};
    void add(ServiceRow row) {
      if (rows.length >= 4096 || !names.add(row.name)) {
        throw invalid;
      }
      rows.add(row);
    }

    if (this == docker) {
      for (final line in const LineSplitter().convert(text)) {
        final parts = line.split('|');
        if (parts.length != 3 ||
            !RegExp(r'^[A-Za-z0-9][A-Za-z0-9_.-]{0,254}$').hasMatch(parts[0]) ||
            !const {
              'created',
              'running',
              'restarting',
              'paused',
              'removing',
              'exited',
              'dead',
            }.contains(parts[1])) {
          throw invalid;
        }
        final state = parts[1], status = parts[2];
        final exit = RegExp(
          r'^Exited \(([0-9]{1,3})\)',
        ).firstMatch(status)?.group(1);
        final health = status.endsWith('(unhealthy)')
            ? 'unhealthy'
            : status.endsWith('(healthy)')
            ? 'healthy'
            : status.endsWith('(health: starting)')
            ? 'starting'
            : '';
        final issue =
            health == 'unhealthy' ||
            state == 'dead' ||
            state == 'restarting' ||
            (state == 'exited' && exit != null && exit != '0');
        add(
          ServiceRow(
            parts[0],
            state,
            exit == null ? health : 'exit $exit',
            issue,
          ),
        );
      }
    } else {
      Object? data;
      try {
        data = jsonDecode(text);
      } catch (_) {
        throw invalid;
      }
      if (data is! List) {
        throw invalid;
      }
      for (final item in data) {
        if (item is! Map) {
          throw invalid;
        }
        final name = item['unit'],
            load = item['load'],
            active = item['active'],
            sub = item['sub'];
        bool token(dynamic value) =>
            value is String &&
            RegExp(r'^[a-z][a-z0-9-]{0,63}$').hasMatch(value);
        if (name is! String ||
            !RegExp(r'^[a-zA-Z0-9_@:.\\-]{1,247}\.service$').hasMatch(name) ||
            !token(load) ||
            !token(active) ||
            !token(sub)) {
          throw invalid;
        }
        final issue =
            active == 'failed' ||
            load == 'error' ||
            load == 'bad-setting' ||
            sub == 'auto-restart';
        add(
          ServiceRow(
            name,
            active,
            load == 'loaded' ? sub : '$load · $sub',
            issue,
          ),
        );
      }
    }
    rows.sort(
      (a, b) => a.attention == b.attention
          ? a.name.compareTo(b.name)
          : a.attention
          ? -1
          : 1,
    );
    return List.unmodifiable(rows);
  }
}

final class InventoryGrant extends CommandGrant<List<ServiceRow>> {
  InventoryGrant(this.service, this.distribution);
  final Inventory service;
  final String distribution;

  List<String> arguments() {
    if (!RegExp(r'^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$').hasMatch(distribution)) {
      throw const FormatException('Проверьте имя дистрибутива WSL.');
    }
    return [
      '--distribution',
      distribution,
      '--cd',
      '/',
      '--exec',
      '/usr/bin/timeout',
      '8s',
      '/usr/bin/env',
      '-i',
      'PATH=/usr/bin:/bin',
      'LC_ALL=C',
      'HOME=/nonexistent',
      ...service.command,
    ];
  }

  @override
  Future<List<ServiceRow>> read(Future<bool> Function(String) approve) async {
    final args = arguments();
    final win = Platform.environment['SystemRoot'];
    if (!Platform.isWindows || win == null || !p.isAbsolute(win)) {
      throw const FormatException('Нужны Windows и WSL.');
    }
    final exe = p.join(win, 'System32', 'wsl.exe');
    if (!File(exe).existsSync()) {
      throw const FormatException('WSL не установлен.');
    }
    return _run(
      executable: exe,
      args: args,
      approve: approve,
      limit: 512 * 1024,
      parse: service.parse,
      timeout: const Duration(seconds: 12),
      failed: service == Inventory.docker
          ? 'Проверьте имя WSL, Docker и доступ к локальному сокету.'
          : 'Проверьте имя WSL и поддержку systemctl с выводом JSON.',
    );
  }
}
