import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';
import 'package:crypto/crypto.dart';
import 'host.dart';

enum DatabaseKind {
  sqlite('SQLite', 0),
  postgres('PostgreSQL', 5432),
  mysql('MySQL', 3306);

  const DatabaseKind(this.label, this.port);
  final String label;
  final int port;
}

class ColumnInfo {
  const ColumnInfo(this.schema, this.table, this.column, this.type);
  final String schema, table, column, type;
  Map<String, String> get fields => {
    'schema': schema,
    'table': table,
    'column': column,
    'type': type,
  };
}

class SchemaGrant {
  SchemaGrant.sqlite(this.path)
    : kind = DatabaseKind.sqlite,
      host = '',
      database = '',
      user = '',
      port = 0,
      ca = null;
  SchemaGrant.server(
    this.kind,
    this.host,
    this.port,
    this.database,
    this.user, {
    this.ca,
  }) : path = '';
  final DatabaseKind kind;
  final String path, host, database, user;
  final String? ca;
  final int port;
  bool _used = false, _revoked = false;
  Process? _process;
  void revoke() {
    _revoked = true;
    _process?.kill();
  }

  void _check() {
    if (_revoked) {
      throw StateError('Revoked');
    }
  }

  String get review {
    final invalid = RegExp(
      r'[\x00-\x1f\u007f-\u009f\u202a-\u202e\u2066-\u2069]',
    );
    if (kind == DatabaseKind.sqlite) {
      if (path.isEmpty ||
          invalid.hasMatch(path) ||
          !File(path).isAbsolute ||
          path.startsWith(r'\\') ||
          path.startsWith('//')) {
        throw const FormatException('Выберите локальный файл SQLite.');
      }
      return 'SQLite\n$path\n\nИспользуйте закрытую копию без активной записи.';
    }
    if (!RegExp(r'^[a-zA-Z0-9.:-]{1,253}$').hasMatch(host) ||
        port < 1 ||
        port > 65535 ||
        [
          database,
          user,
        ].any((v) => v.isEmpty || v.length > 256 || invalid.hasMatch(v))) {
      throw const FormatException(
        'Проверьте сервер, порт, имя базы и пользователя.',
      );
    }
    final cert = ca;
    if (cert != null &&
        (!cert.trim().startsWith('-----BEGIN CERTIFICATE-----') ||
            cert.contains('PRIVATE KEY') ||
            utf8.encode(cert).length > 16384)) {
      throw const FormatException(
        'Выберите открытый сертификат CA в формате PEM.',
      );
    }
    return '${kind.label} · TLS\nСервер $host · порт $port\nБаза $database\nПользователь $user\n${cert == null ? "Системные сертификаты" : "SHA-256 файла CA\n${sha256.convert(utf8.encode(cert))}"}';
  }

  Future<List<ColumnInfo>> read({
    required Future<bool> Function(String) approve,
    Future<String?> Function(String)? password,
    String? executable,
  }) async {
    _check();
    if (_used) {
      throw StateError('Already used');
    }
    _used = true;
    try {
      final summary = review;
      if (!await approve(summary)) {
        throw StateError('Declined');
      }
      _check();
      final server = kind != DatabaseKind.sqlite;
      final secret = server ? await password?.call(summary) : '';
      _check();
      if (secret == null) {
        throw StateError('Cancelled');
      }
      final body = utf8.encode(
        jsonEncode(
          server
              ? {
                  'engine': 'server',
                  'driver': kind.name,
                  'host': host,
                  'port': port,
                  'database': database,
                  'user': user,
                  'ca': ca,
                  'password': secret,
                }
              : {'engine': 'sqlite', 'path': path},
        ),
      );
      if (body.length > 32768) {
        throw const FormatException('Слишком большой запрос.');
      }
      final rows = await _read(
        executable ?? bin('rook-schema'),
        body,
      ).timeout(const Duration(seconds: 13));
      _check();
      return rows;
    } finally {
      revoke();
    }
  }

  Future<List<ColumnInfo>> _read(String exe, List<int> body) async {
    final proc = await Process.start(
      exe,
      [],
      includeParentEnvironment: false,
      environment: {
        for (final key in ['SystemRoot', 'TEMP', 'TMP'])
          if (Platform.environment[key] case final String value) key: value,
      },
    );
    _process = proc;
    try {
      final output = proc.stdout.fold(
        BytesBuilder(copy: false),
        (a, b) => a..add(b),
      );
      final error = proc.stderr.transform(utf8.decoder).join();
      _check();
      proc.stdin.add(body);
      await proc.stdin.close();
      final rc = await proc.exitCode;
      final code = (await error).trim();
      final bytes = await output;
      _check();
      if (rc != 0) {
        throw FormatException(switch (code) {
          'file' => 'Файл SQLite недоступен.',
          'journal' =>
            'Обнаружен журнал SQLite. Сделайте согласованную резервную копию.',
          'connect' =>
            'Не удалось подключиться. Проверьте TLS, сертификат и учётные данные.',
          'query' => 'Не удалось прочитать каталог базы данных.',
          'timeout' => 'База не ответила за 10 секунд.',
          'limit' => 'Схема больше 2048 столбцов или 512 КиБ.',
          'identifiers' => 'Обнаружены неподдерживаемые имена в схеме.',
          _ => 'Проверьте параметры подключения.',
        });
      }
      try {
        final json = jsonDecode(utf8.decode(bytes.takeBytes())) as List;
        return json
            .map((row) => ColumnInfo(row[0], row[1], row[2], row[3]))
            .toList();
      } catch (_) {
        throw const FormatException('Ошибка чтения схемы.');
      }
    } finally {
      proc.kill();
      _process = null;
    }
  }
}
