import 'dart:async';
import 'dart:io';
import 'dart:convert';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/web_page.dart';
import 'local_tls.dart';

void main() {
  test('isolated reader and one-shot HTTPS navigation', () async {
    final exe = Platform.environment['ROOK_TEST_READER']!;
    final (tls, trust) = await localTls();
    final server = await HttpServer.bindSecure(
      InternetAddress.loopbackIPv4,
      0,
      tls,
    );
    addTearDown(() => server.close(force: true));
    final origin = 'https://127.0.0.1:${server.port}';
    final paths = <String>[];
    final waiting = Completer<void>();
    server.listen(
      (req) async {
        expect(req.method, 'GET');
        expect(req.cookies, isEmpty);
        expect(req.headers.value('referer'), isNull);
        paths.add(req.uri.path);
        final out = req.response;
        out.headers.contentType = ContentType.html;
        out.cookies.add(Cookie('secret', 'ignored'));
        switch (req.uri.path) {
          case '/go':
            out.statusCode = 302;
            out.headers.set('location', '/doc?private=1');
          case '/doc':
            out.add(
              utf8.encode(
                '''<h1>Тема</h1><p>Раздел <b>один</b>.</p>
<script src="/script">secret</script><img src="/image"><iframe src="/frame"></iframe>
<p hidden>secret</p><a href="/more">Дальше</a><a href="javascript:alert(1)">skip</a>''',
              ),
            );
          case '/more':
            out.headers.contentType = ContentType.text;
            out.add(utf8.encode('ещё текст'));
          case '/big':
            out.add(List.filled(1048577, 65));
          case '/hang':
            waiting.complete();
            return;
        }
        await out.close();
      },
      onError: (Object e) {
        if (e is! HandshakeException) {
          throw e;
        }
      },
    );
    Future<bool> allow(Uri u) async => u.origin == origin;
    Future<WebPage> read(PageGrant g) =>
        g.read(allow, trust: trust, executable: exe);
    final url = Uri.parse('$origin/go');
    await expectLater(
      PageGrant(url).read(allow, executable: exe),
      throwsA(isA<HandshakeException>()),
    );
    await expectLater(
      PageGrant(url).read((_) async => false),
      throwsStateError,
    );
    expect(paths, isEmpty);
    final grant = PageGrant(url);
    final redirect = await read(grant);
    expect(paths, ['/go']);
    await expectLater(read(grant), throwsStateError);
    final page = await read(PageGrant(redirect.blocks.single.link!));
    expect(page.blocks.map((r) => r.text), [
      'Тема',
      'Раздел один.',
      'Дальше',
      'skip',
    ]);
    expect(paths, ['/go', '/doc']);
    expect(page.blocks.last.link, isNull);
    expect(page.draft({1}), isNot(contains('private')));
    expect(
      (await read(PageGrant(page.blocks[2].link!))).blocks.single.text,
      'ещё текст',
    );
    await expectLater(
      read(PageGrant(Uri.parse('$origin/big'))),
      throwsFormatException,
    );
    final stopped = PageGrant(Uri.parse('$origin/hang'));
    final pending = expectLater(read(stopped), throwsStateError);
    await waiting.future.timeout(const Duration(seconds: 4));
    stopped.revoke();
    await pending.timeout(const Duration(seconds: 3));
    expect(paths, ['/go', '/doc', '/more', '/big', '/hang']);
  });
}
