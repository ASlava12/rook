import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'module_command.dart' show ServiceRow;
part 'module_kubernetes.dart';

class MonitorError implements Exception {
  const MonitorError(this.message);
  final String message;
}

enum MonitorService {
  prometheus('Prometheus', '/api/v1/query'),
  grafana('Grafana', '/api/health'),
  zabbix('Zabbix', '/api_jsonrpc.php');

  String get method => this == zabbix ? 'POST' : 'GET';
  static const problems = {
    'jsonrpc': '2.0',
    'method': 'problem.get',
    'params': {'countOutput': true, 'recent': false, 'source': 0, 'object': 0},
    'id': 1,
  };

  const MonitorService(this.label, this.path);
  final String label, path;
  static const expression = 'count_values("up_value", up)';

  Uri endpoint(String value) {
    var raw = value.trim();
    var prefix = '';
    if (this == zabbix && RegExp(r'^https://[^/]+/zabbix/?$').hasMatch(raw)) {
      prefix = '/zabbix';
      raw = raw.substring(0, raw.lastIndexOf(prefix));
    }
    final origin = _origin(raw);
    return origin.replace(
      path: prefix + path,
      queryParameters: this == prometheus ? const {'query': expression} : null,
    );
  }

  // Only fixed status strings and bounded counts may reach the UI or a draft.
  String summary(Object? payload) {
    const invalid = MonitorError('Сервис вернул неожиданные данные.');
    if (payload is! Map) {
      throw invalid;
    }
    if (this == zabbix) {
      if (payload['jsonrpc'] != '2.0' ||
          payload['id'] is! int ||
          payload['id'] != 1) {
        throw invalid;
      }
      if (payload.containsKey('error')) {
        throw const MonitorError(
          'Zabbix отклонил запрос. Проверьте токен и право на problem.get.',
        );
      }
      final count = payload['result'];
      if ((count is! String && count is! int) ||
          !RegExp(r'^(0|[1-9][0-9]{0,9})$').hasMatch(count.toString())) {
        throw invalid;
      }
      return 'Zabbix · открытые проблемы триггеров в области доступа — $count';
    }
    if (this == grafana) {
      final db = payload['database'];
      if (db == 'ok') {
        return 'Grafana · база данных доступна';
      }
      if (db == 'failing' || db == 'error') {
        return 'Grafana · ошибка базы данных';
      }
      throw invalid;
    }
    final data = payload['data'];
    if (payload['status'] != 'success' ||
        data is! Map ||
        data['resultType'] != 'vector' ||
        data['result'] is! List) {
      throw invalid;
    }
    if (payload['warnings'] != null &&
        !(payload['warnings'] is List &&
            (payload['warnings'] as List).isEmpty)) {
      throw const MonitorError(
        'Prometheus вернул предупреждения. Сводка может быть неполной.',
      );
    }
    final counts = <String, int>{};
    for (final row in data['result'] as List) {
      if (row is! Map || row['metric'] is! Map) {
        throw invalid;
      }
      final state = row['metric']['up_value'];
      final sample = row['value'];
      if ((state != '0' && state != '1') ||
          counts.containsKey(state) ||
          sample is! List ||
          sample.length != 2 ||
          sample.first is! num ||
          sample.last is! String ||
          !RegExp(r'^[1-9][0-9]{0,9}$').hasMatch(sample.last as String)) {
        throw invalid;
      }
      counts[state as String] = int.parse(sample.last as String);
    }
    if (counts.isEmpty) {
      return 'Prometheus · нет данных up';
    }
    return 'Prometheus · сбор метрик\nУспешно — ${counts['1'] ?? 0}\nС ошибкой — ${counts['0'] ?? 0}';
  }
}

Uri _origin(String raw) {
  const invalid = MonitorError(
    'Введите HTTPS-адрес сервера без пути, логина и параметров. HTTP доступен только на 127.0.0.1 и [::1].',
  );
  if (raw.length > 320 ||
      !RegExp(
        r'^https?://(?:[A-Za-z0-9.-]+|\[[0-9a-fA-F:]+\])(?::[0-9]{1,5})?/?$',
      ).hasMatch(raw)) {
    throw invalid;
  }
  final origin = Uri.tryParse(raw);
  if (origin == null ||
      origin.port < 1 ||
      origin.port > 65535 ||
      origin.host.isEmpty ||
      origin.host.contains('..')) {
    throw invalid;
  }
  if (origin.scheme != 'https' &&
      !const ['127.0.0.1', '::1'].contains(origin.host)) {
    throw invalid;
  }
  return origin;
}

/// One user-selected origin and one fixed request. No guest-provided headers or URL.
final class MonitorGrant extends NetworkGrant<String> {
  MonitorGrant(this.service, String origin) : super._(service.endpoint(origin));
  final MonitorService service;
  @override
  String get _method => service.method;
  @override
  bool get _requiresToken => service == MonitorService.zabbix;
  @override
  bool get _allowUnavailable => service == MonitorService.grafana;
  @override
  String _parse(Object? payload, int status) => status == 503
      ? 'Grafana · сервис недоступен (HTTP 503)'
      : service.summary(payload);
}

sealed class NetworkGrant<T> {
  NetworkGrant._(this.uri);
  String get _method => 'GET';
  bool get _requiresToken => true;
  bool get _allowUnavailable => false;
  String get _accept => 'application/json';
  T _parse(Object? payload, int status);

  final Uri uri;
  bool _used = false, _revoked = false;
  HttpClient? _client;
  void revoke() {
    _revoked = true;
    _client?.close(force: true);
    _client = null;
  }

  void _check() {
    if (_revoked) {
      throw StateError('Revoked');
    }
  }

  Future<T> read({
    required Future<bool> Function(Uri) approve,
    Future<String?> Function(Uri)? authorize,
    SecurityContext? trust,
  }) async {
    _check();
    if (_used) {
      throw StateError('Already used');
    }
    _used = true;
    try {
      if (_requiresToken && authorize == null) {
        throw const MonitorError('Для сервиса требуется Bearer-токен.');
      }
      if (authorize != null && uri.scheme != 'https') {
        throw const MonitorError('Для токена требуется HTTPS.');
      }
      if (!await approve(uri)) {
        throw StateError('Cancelled');
      }
      _check();
      String? token;
      if (authorize != null) {
        token = await authorize(uri);
        _check();
        if (token == null) {
          throw StateError('Cancelled');
        }
        if (token.length > 4096 ||
            !RegExp(r'^[a-zA-Z0-9._~+/-]+=*$').hasMatch(token)) {
          throw const MonitorError('Неверный формат Bearer-токена.');
        }
      }
      final result = await _fetch(
        token,
        trust,
      ).timeout(const Duration(seconds: 10));
      _check();
      return result;
    } catch (_) {
      _check();
      rethrow;
    } finally {
      revoke();
    }
  }

  Future<T> _fetch(String? token, SecurityContext? trust) async {
    final client = HttpClient(context: trust)
      ..findProxy = ((_) => 'DIRECT')
      ..autoUncompress = false
      ..connectionTimeout = const Duration(seconds: 6);
    _client = client;
    try {
      final req = await client.openUrl(_method, uri);
      _check();
      req.followRedirects = false;
      req.persistentConnection = false;
      req.headers.set(HttpHeaders.acceptHeader, _accept);
      req.headers.set(HttpHeaders.acceptEncodingHeader, 'identity');
      if (token != null) {
        req.headers.set(HttpHeaders.authorizationHeader, 'Bearer $token');
      }
      if (_method == 'POST') {
        req.headers.contentType = ContentType.json;
        req.add(utf8.encode(jsonEncode(MonitorService.problems)));
      }
      final response = await req.close();
      _check();
      if (response.isRedirect ||
          response.statusCode >= 300 && response.statusCode < 400) {
        throw const MonitorError(
          'Перенаправление запрещено. Укажите конечный адрес.',
        );
      }
      if (response.statusCode != 200 &&
          !(_allowUnavailable && response.statusCode == 503)) {
        throw MonitorError('Сервис ответил HTTP ${response.statusCode}.');
      }
      if (response.headers.contentType?.mimeType != 'application/json' ||
          response.contentLength > 65536) {
        throw const MonitorError('Ожидается JSON до 64 КиБ.');
      }
      final bytes = BytesBuilder(copy: false);
      await for (final part in response) {
        _check();
        if (bytes.length + part.length > 65536) {
          throw const MonitorError('Ответ больше 64 КиБ.');
        }
        bytes.add(part);
      }
      _check();
      if (response.statusCode == 503) {
        return _parse(null, 503);
      }
      Object? decoded;
      try {
        decoded = jsonDecode(utf8.decode(bytes.takeBytes()));
      } catch (_) {
        throw const MonitorError('Не удалось прочитать JSON.');
      }
      return _parse(decoded, response.statusCode);
    } on HandshakeException {
      throw const MonitorError(
        'Не удалось проверить TLS. Проверьте адрес и сертификат.',
      );
    } on HttpException {
      throw const MonitorError('Ошибка протокола HTTP.');
    } on SocketException {
      throw const MonitorError('Не удалось подключиться к сервису.');
    }
  }
}
