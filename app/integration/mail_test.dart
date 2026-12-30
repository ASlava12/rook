import 'dart:convert';
import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/isolated_call.dart';

void main() {
  test(
    'isolated EML reader decodes Windows-1251 and refuses empty mail',
    () async {
      final exe = Platform.environment['ROOK_TEST_MAIL']!;
      final output = await IsolatedCall.mail().run([
        utf8.encode(
          'From: A <sender@example.org>\r\nContent-Type: text/plain; charset=windows-1251\r\nContent-Transfer-Encoding: base64\r\n\r\nz/Do4uXy\r\n',
        ),
      ], executable: exe);
      expect(jsonDecode(output)['text'], 'Привет');
      await expectLater(
        IsolatedCall.mail().run([], executable: exe),
        throwsFormatException,
      );
    },
  );
}
