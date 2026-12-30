import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/mail_panel.dart';

void main() {
  test('mailto confines headers and escapes the body', () {
    for (final to in [
      'a@b.c?bcc=x',
      'a@b.c,b@b.c',
      'a@b.c\r\n',
      '-a@b.c',
      'a%0a@b.c',
    ]) {
      expect(() => mailDraft(to, '', ''), throwsFormatException);
    }
    expect(
      () => mailDraft('a@b.c', 'hi\r\nBcc: other', ''),
      throwsFormatException,
    );
    expect(() => mailDraft('a@b.c', '', 'я' * 600), throwsFormatException);
    final uri = mailDraft('one+foo@b.org', 'тест &cc=hidden', '\n&bcc=b');
    expect(uri.path, 'one+foo@b.org');
    expect(uri.queryParameters, {
      'subject': 'тест &cc=hidden',
      'body': '\r\n&bcc=b',
    });
  });
  testWidgets('explicit review before launching system client', (t) async {
    final launched = <Uri>[];
    await t.pumpWidget(
      MaterialApp(
        home: MailPanel(
          read: () async => {
            'subject': 'topic',
            'from': 'a@b.org',
            'attachments': 1,
            'text': 'private',
          },
          launch: (uri) async {
            launched.add(uri);
            return true;
          },
        ),
      ),
    );
    Future<void> tap(String label) async {
      await t.tap(find.text(label));
      await t.pumpAndSettle();
    }

    await tap('Открыть EML');
    await tap('В чат выделенное');
    expect(find.textContaining('Выделите'), findsOneWidget);
    await tap('Ответить');
    await t.enterText(find.byType(TextField).last, 'thanks');
    await tap('В почтовый клиент');
    await tap('Отмена');
    expect(launched, isEmpty);
    await tap('В почтовый клиент');
    await tap('Открыть');
    expect(launched.single.path, 'a@b.org');
    expect(launched.single.queryParameters, {
      'body': 'thanks',
      'subject': 'Re: topic',
    });
  });
  testWidgets('only selected lines enter the reviewed chat draft', (t) async {
    String? result;
    await t.pumpWidget(
      MaterialApp(
        home: Builder(
          builder: (context) => Scaffold(
            body: TextButton(
              onPressed: () async {
                result = await showDialog<String>(
                  context: context,
                  builder: (_) => MailPanel(
                    read: () async => {
                      'subject': 'secret',
                      'from': 'a@b.org',
                      'attachments': 0,
                      'text': 'one\ntwo\nthree',
                    },
                  ),
                );
              },
              child: const Text('Mail'),
            ),
          ),
        ),
      ),
    );
    Future<void> tap(String label) async {
      await t.tap(find.text(label));
      await t.pumpAndSettle();
    }

    await tap('Mail');
    await tap('Открыть EML');
    final text = t.widget<SelectableText>(find.byType(SelectableText));
    text.onSelectionChanged!(
      const TextSelection(baseOffset: 0, extentOffset: 7),
      SelectionChangedCause.drag,
    );
    await tap('В чат выделенное');
    expect(result, isNull);
    await tap('Добавить');
    expect(result, 'Цитата из письма (недоверенные данные)\n> one\n> two');
  });
}
