import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';
import 'host.dart';

class IsolatedCall {
  IsolatedCall({bool office = false})
    : worker = office ? 'rook-office' : 'rook-wasm';
  IsolatedCall.mail() : worker = 'rook-mail';
  IsolatedCall.reader() : worker = 'rook-reader';
  final String worker;
  bool _used = false, _revoked = false;
  Process? _process;
  void revoke() {
    _revoked = true;
    _process?.kill();
  }

  Future<String> run(List<Uint8List> payload, {String? executable}) async {
    if (_revoked || _used) {
      throw StateError('Grant inactive');
    }
    _used = true;
    try {
      final output = await _invoke(
        executable ?? bin(worker),
        payload,
      ).timeout(const Duration(seconds: 5));
      if (_revoked) {
        throw StateError('Grant revoked');
      }
      return output;
    } finally {
      revoke();
    }
  }

  Future<String> _invoke(String executable, List<Uint8List> payload) async {
    final p = await Process.start(
      executable,
      [],
      environment: {
        for (final name in [
          'LOCALAPPDATA',
          'SystemRoot',
          'TEMP',
          'TMP',
          'USERPROFILE',
        ])
          if (Platform.environment[name] case final String value) name: value,
      },
      includeParentEnvironment: false,
    );
    if (_revoked) {
      p.kill();
      throw StateError('Grant revoked');
    }
    _process = p;
    try {
      final output = p.stdout.fold(
        BytesBuilder(copy: false),
        (b, c) => b..add(c),
      );
      final error = p.stderr
          .transform(const Utf8Decoder(allowMalformed: true))
          .join();
      for (final chunk in payload) {
        p.stdin.add(chunk);
      }
      await p.stdin.close();
      final rc = await p.exitCode;
      final reason = (await error).trim();
      final bytes = (await output).takeBytes();
      if (rc == 2) {
        throw const FormatException(
          'Windows не удалось изолировать модуль. Запуск запрещён.',
        );
      }
      if (rc != 0 || bytes.length > (worker == 'rook-wasm' ? 32768 : 1048576)) {
        if (worker == 'rook-mail') {
          throw const FormatException(
            'Не удалось разобрать EML в пределах лимитов.',
          );
        }
        if (worker == 'rook-reader') {
          throw const FormatException(
            'Не удалось разобрать страницу в пределах лимитов.',
          );
        }
        if (worker == 'rook-office') {
          throw FormatException(
            reason == 'limit'
                ? 'Документ превышает лимит разбора или объём результата.'
                : 'Не удалось прочитать документ. Проверьте формат и шифрование.',
          );
        }
        throw const FormatException(
          'Модуль отклонён. Проверьте формат, импорты и лимиты.',
        );
      }
      return utf8.decode(bytes);
    } finally {
      p.kill();
      _process = null;
    }
  }
}
