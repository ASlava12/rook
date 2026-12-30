import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/office_panel.dart';

void main() {
  test('real DOCX and XLSX archives through the Windows sandbox', () async {
    final dir = await (await Directory(
      '../target',
    ).absolute.create(recursive: true)).createTemp('rook-office-');
    addTearDown(() => dir.delete(recursive: true));
    final fixture = await Process.run('python', [
      'integration/office_fixture.py',
      dir.path,
    ]);
    expect(fixture.exitCode, 0, reason: fixture.stderr.toString());
    final exe = Platform.environment['ROOK_TEST_OFFICE']!;
    Future<List<Excerpt>> read(String name) =>
        OfficeRead().read('${dir.path}/$name', executable: exe);
    final word = await read('brief.docx');
    expect(word.map((e) => e.text), [
      'План проекта',
      'Запуск в пятницу',
      'Таблица & текст',
    ]);
    final inline = await read('inline.xlsx');
    expect(inline.map((e) => e.text), ['Город', 'Казань', '51']);
    expect(inline.last.sheet, 'Второй');
    expect(inline.last.location, 'XFD1000');
    final shared = await read('shared.xlsx');
    expect(shared.map((e) => e.text), ['Сумма', '17', '34', 'link']);
    expect(shared.where((e) => e.formula).single.location, 'B2');
    await File('${dir.path}/bad.docx').writeAsString('invalid');
    await expectLater(read('bad.docx'), throwsFormatException);
    final cancelled = OfficeRead()..revoke();
    await expectLater(
      cancelled.read('${dir.path}/brief.docx', executable: exe),
      throwsStateError,
    );
  });
}
