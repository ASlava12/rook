import 'dart:convert';
import 'dart:io';
import 'package:path/path.dart' as path;
import 'common.dart';

// Never construct a history URL directly from a saved preference.
List<Json> projectSessions(List<Json> rows, String folder) => rows
    .where(
      (r) =>
          r['parent'] == null &&
          r['workspace'] is String &&
          path.equals(
            (r['workspace'] as String).replaceFirst(r'\\?\', ''),
            folder,
          ),
    )
    .toList();

String? bookmarkedSession(List<Json> project, String? id) {
  if (id == null || !RegExp(r'^[0-7][0-9A-HJKMNP-TV-Z]{25}$').hasMatch(id)) {
    return null;
  }
  return project.any((row) => row['id'] == id) ? id : null;
}

Future<dynamic> localRequest(
  String origin,
  String route, {
  Object? post,
  bool delete = false,
  bool showError = false,
}) async {
  if (delete && post != null) throw ArgumentError('DELETE with a body');
  final client = HttpClient()..findProxy = (_) => 'DIRECT';
  try {
    final req = await client.openUrl(
      delete
          ? 'DELETE'
          : post == null
          ? 'GET'
          : 'POST',
      Uri.parse('$origin/api/$route'),
    );
    req.followRedirects = false;
    if (delete) req.headers.set('X-Rook-Api', '1');
    if (post != null) {
      req.headers.contentType = ContentType.json;
      req.headers.set('X-Rook-Api', '1');
      req.add(utf8.encode(jsonEncode(post)));
    }
    final res = await req.close();
    if (res.statusCode != 200) {
      if (showError && res.statusCode == 400) {
        final bytes = <int>[];
        await for (final part in res) {
          if (bytes.length + part.length > 8192) break;
          bytes.addAll(part);
        }
        try {
          final value = jsonDecode(utf8.decode(bytes));
          if (value is Json && value['error'] is String) {
            throw Exception(value['error']);
          }
        } on FormatException {
          /* use HTTP status */
        }
      }
      throw Exception('HTTP ${res.statusCode}');
    }
    return jsonDecode(await utf8.decoder.bind(res).join());
  } finally {
    client.close();
  }
}
