import 'dart:convert';
import 'package:flutter/foundation.dart';
import 'common.dart';

const _invalid = FormatException('Некорректное описание формы WASM.');

// Inspect section framing only. wasmi validates and runs the actual bytecode
// in the sandbox after approval. No executable or resource path in the form.
List<Json>? wasmFields(Uint8List bytes) {
  if (bytes.length > 512 * 1024 ||
      bytes.length < 8 ||
      !listEquals(bytes.sublist(0, 8), [0, 97, 115, 109, 1, 0, 0, 0])) {
    throw _invalid;
  }
  var pos = 8;
  int size(int end) {
    var value = 0;
    for (var shift = 0; shift < 35; shift += 7) {
      if (pos >= end) {
        throw _invalid;
      }
      final byte = bytes[pos++];
      value |= (byte & 127) << shift;
      if (byte < 128) {
        return value;
      }
    }
    throw _invalid;
  }

  List<Json>? fields;
  for (var count = 0; pos < bytes.length; count++) {
    if (count >= 4096) {
      throw _invalid;
    }
    final type = bytes[pos++];
    final length = size(bytes.length);
    final end = pos + length;
    if (end > bytes.length) {
      throw _invalid;
    }
    if (type == 0) {
      final n = size(end);
      if (pos + n > end) {
        throw _invalid;
      }
      if (n <= 64) {
        final name = utf8.decode(bytes.sublist(pos, pos + n));
        if (name.startsWith('rook.form.')) {
          pos += n;
          if (name != 'rook.form.v1' || fields != null || end - pos > 16384) {
            throw _invalid;
          }
          fields = _validate(jsonDecode(utf8.decode(bytes.sublist(pos, end))));
        }
      }
    }
    pos = end;
  }
  return fields;
}

List<Json> _validate(Object? data) {
  if (data is! List || data.isEmpty || data.length > 32) {
    throw _invalid;
  }
  final names = <String>{};
  final result = <Json>[];
  final option = RegExp(r'^[\p{L}\p{N} _.-]+$', unicode: true);
  var budget = 128;
  for (final f in data) {
    if (f is! Json) {
      throw _invalid;
    }
    final name = f['name'], kind = f['kind'];
    if (name is! String ||
        !RegExp(r'^[a-zA-Z][a-zA-Z0-9_.-]{0,47}$').hasMatch(name) ||
        !names.add(name) ||
        f.containsKey('required') && f['required'] is! bool) {
      throw _invalid;
    }
    final bounds = switch (kind) {
      'string' => ['minLength', 'maxLength'],
      'array' => ['minItems', 'maxItems'],
      'integer' || 'number' => ['minimum', 'maximum'],
      'boolean' => <String>[],
      _ => throw _invalid,
    };
    final allowed = {
      'name',
      'kind',
      'required',
      ...bounds,
      if (kind == 'string' || kind == 'array') 'choices',
    };
    if (!f.keys.every(allowed.contains)) {
      throw _invalid;
    }
    for (final key in bounds) {
      if (!f.containsKey(key)) continue;
      final limit = f[key];
      if (limit is! num ||
          !limit.isFinite ||
          limit < -9007199254740991 ||
          limit > 9007199254740991 ||
          kind != 'number' && limit is! int ||
          (kind == 'string' || kind == 'array') && limit < 0) {
        throw _invalid;
      }
    }
    if (bounds.isNotEmpty &&
        bounds.every(f.containsKey) &&
        f[bounds.first] > f[bounds.last]) {
      throw _invalid;
    }
    if (kind == 'array' || f.containsKey('choices')) {
      final list = f['choices'];
      if (list is! List ||
          list.isEmpty ||
          list.length > 32 ||
          list.length > budget ||
          list.toSet().length != list.length) {
        throw _invalid;
      }
      budget -= list.length;
      for (final item in list) {
        if (item is! String ||
            item.trim() != item ||
            utf8.encode(item).length > 96 ||
            !option.hasMatch(item)) {
          throw _invalid;
        }
      }
      if (kind == 'array' && (f['minItems'] ?? 0) > list.length) {
        throw _invalid;
      }
    }
    result.add(f);
  }
  return result;
}
