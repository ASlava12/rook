import 'dart:convert';
import 'package:flutter/material.dart';
import 'common.dart';

Json formValues(List<Json>? fields, Map<String, String> values) {
  if (fields == null) {
    final obj = jsonDecode(values[''] ?? '{}');
    if (obj is! Json) throw const FormatException('Ожидается объект JSON');
    return obj;
  }
  final args = <String, dynamic>{};
  for (final f in fields) {
    final k = f['name'] as String;
    final raw =
        values[k] ??
        (f['kind'] == 'array' && f['required'] == true ? '[]' : '');
    if (raw.isEmpty && f['required'] != true) continue;
    final value = switch (f['kind']) {
      'array' => jsonDecode(raw),
      'string' => raw,
      'boolean' => bool.tryParse(raw),
      'integer' => int.tryParse(raw, radix: 10),
      'number' => num.tryParse(raw),
      _ => null,
    };
    if (value == null || value is num && !value.isFinite) {
      throw FormatException('Проверьте значение $k');
    }
    final choices = f['choices'] as List?;
    void check(num n, String lower, String upper) {
      if (f[lower] != null && n < f[lower] ||
          f[upper] != null && n > f[upper]) {
        throw FormatException('Значение поля $k вне допустимого диапазона.');
      }
    }

    if (value is num) {
      check(value, 'minimum', 'maximum');
    }
    if (value is String) {
      check(value.runes.length, 'minLength', 'maxLength');
      if (choices != null && !choices.contains(value)) {
        throw FormatException('Выберите значение $k');
      }
    }
    if (f['kind'] == 'array') {
      if (value is! List ||
          choices == null ||
          value.toSet().length != value.length ||
          !value.every(choices.contains)) {
        throw FormatException('Проверьте выбор $k');
      }
      check(value.length, 'minItems', 'maxItems');
    }
    args[k] = value;
  }
  return args;
}

class ModuleField extends StatelessWidget {
  const ModuleField(
    this.spec,
    this.value, {
    super.key,
    required this.busy,
    required this.changed,
  });
  final Json spec;
  final String value;
  final bool busy;
  final ValueChanged<String?> changed;
  @override
  Widget build(BuildContext context) {
    final name = spec['name'] as String;
    final label = spec['required'] == true ? '$name *' : name;
    final kind = spec['kind'];
    final choices = kind == 'boolean'
        ? const ['true', 'false']
        : (spec['choices'] as List?)?.cast<String>();
    final hints = [
      if (kind == 'integer') 'Целое число',
      if (kind == 'number') 'Число',
      if (kind == 'array') 'Количество',
      if (spec['minLength'] != null || spec['maxLength'] != null) 'Символов',
      for (final key in ['minimum', 'minLength', 'minItems'])
        if (spec[key] != null) 'от ${spec[key]}',
      for (final key in ['maximum', 'maxLength', 'maxItems'])
        if (spec[key] != null) 'до ${spec[key]}',
    ].join(' ');
    final decoration = InputDecoration(
      labelText: label,
      helperText: hints.isEmpty ? null : hints,
      helperMaxLines: 2,
    );
    if (choices != null && kind == 'array') {
      final selected = value.isEmpty
          ? <String>{}
          : (jsonDecode(value) as List).cast<String>().toSet();
      return InputDecorator(
        decoration: decoration.copyWith(
          floatingLabelBehavior: FloatingLabelBehavior.always,
        ),
        child: Wrap(
          spacing: 6,
          runSpacing: 4,
          children: [
            for (final option in choices)
              FilterChip(
                label: Text(option),
                selected: selected.contains(option),
                onSelected: busy
                    ? null
                    : (yes) {
                        if (yes) {
                          selected.add(option);
                        } else {
                          selected.remove(option);
                        }
                        changed(jsonEncode(selected.toList()));
                      },
              ),
            if (value.isNotEmpty && spec['required'] != true)
              TextButton(
                onPressed: busy ? null : () => changed(null),
                child: const Text('Пропустить поле'),
              ),
          ],
        ),
      );
    }
    if (choices != null) {
      return DropdownButtonFormField<String>(
        key: ValueKey(name),
        initialValue: value,
        isExpanded: true,
        decoration: decoration,
        items: [
          const DropdownMenuItem(value: '', child: Text('Не выбрано')),
          for (final option in choices)
            DropdownMenuItem(
              value: option,
              child: Text(option, overflow: TextOverflow.ellipsis),
            ),
        ],
        onChanged: busy ? null : changed,
      );
    }
    return TextFormField(
      key: ValueKey(name),
      enabled: !busy,
      initialValue: value,
      autocorrect: false,
      enableSuggestions: false,
      decoration: decoration,
      onChanged: changed,
    );
  }
}
