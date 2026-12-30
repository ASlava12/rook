import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:path/path.dart' as p;

part 'module_git.dart';
part 'module_inventory.dart';

/// Only fixed desktop operations in this library can reach Process.start.
sealed class CommandGrant<T> {
  bool _used = false, _revoked = false;
  Process? _process;
  void revoke() {
    _revoked = true;
    _process?.kill();
  }

  void _check() {
    if (_revoked) throw StateError('Grant revoked');
  }

  Future<T> read(Future<bool> Function(String) approve);

  Future<T> _run({
    required String executable,
    required List<String> args,
    required Future<bool> Function(String) approve,
    required T Function(String) parse,
    required String failed,
    required int limit,
    Duration timeout = const Duration(seconds: 8),
    Map<String, String> environment = const {},
    void Function()? recheck,
  }) async {
    _check();
    if (_used) throw StateError('Grant already used');
    _used = true;
    try {
      final display = [executable, ...args].map(jsonEncode).join(' ');
      if (!await approve(display)) {
        throw StateError('Declined');
      }
      _check();
      recheck?.call();
      final data = await _read(
        executable,
        args,
        limit,
        environment,
        failed,
      ).timeout(timeout);
      _check();
      return parse(data);
    } finally {
      revoke();
    }
  }

  Future<String> _read(
    String executable,
    List<String> args,
    int limit,
    Map<String, String> environment,
    String failed,
  ) async {
    final proc = await Process.start(
      executable,
      args,
      workingDirectory: p.dirname(executable),
      includeParentEnvironment: false,
      environment: {
        for (final key in ['SystemRoot', 'TEMP', 'TMP'])
          if (Platform.environment[key] case final String value) key: value,
        ...environment,
      },
    );
    _process = proc;
    final errors = proc.stderr.drain<void>();
    try {
      _check();
      await proc.stdin.close();
      final data = BytesBuilder(copy: false);
      await for (final part in proc.stdout) {
        _check();
        if (data.length + part.length > limit) {
          throw FormatException('Размер ответа превысил ${limit ~/ 1024} КиБ.');
        }
        data.add(part);
      }
      final rc = await proc.exitCode;
      await errors;
      _check();
      if (rc != 0) {
        throw FormatException(failed);
      }
      try {
        return utf8.decode(data.takeBytes());
      } on FormatException {
        throw const FormatException('Ответ содержит недопустимый UTF-8.');
      }
    } finally {
      proc.kill();
      _process = null;
    }
  }
}
