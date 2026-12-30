import 'dart:convert';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';

void main() {
  final id = 'c' * 64;
  final qr = <String, dynamic>{
    'v': 2,
    'host': '192.168.10.2',
    'port': 9030,
    'pairPort': 9031,
    'invite': 'rook-pair:v1:${'a' * 43}:${'b' * 43}',
    'peer': '$id@https://relay.example:8443',
  };
  test('Private QR binds endpoint to one relay', () {
    expect(parseInvite(jsonEncode(qr)), qr);
    expect(relayOf(qr['peer']), 'https://relay.example:8443');
    expect(
      networkDisclosure(qr['peer']),
      contains('https://relay.example:8443'),
    );
    expect(validPeer('$id@https://10.1.1.2'), isTrue);
    final public = {...qr, 'v': 1, 'peer': id};
    expect(parseInvite(jsonEncode(public)), public);
  });
  test('Private invitation cannot downgrade to public lookup', () {
    for (final bad in [
      {'v': 1},
      {'peer': id},
      {'peer': null},
      {'peer': '$id@'},
      {'peer': '$id@https://a@https://b'},
    ]) {
      expect(
        () => parseInvite(jsonEncode({...qr, ...bad})),
        throwsFormatException,
      );
    }
    expect(
      () => parseInvite(jsonEncode({...qr}..remove('peer'))),
      throwsFormatException,
    );
  });
  test('Reject unsafe or ambiguous relay authorities', () {
    for (final url in [
      'http://host',
      'https://host:0',
      'https://127.1',
      'https://010.001.001.001',
      'https://host:65536',
      'https://a.b/',
      'https://user@host',
      'https://host/path',
      'https://host?key=value',
      'https://host#tag',
      'https://host --internet',
      'https://-host',
      'https://a..b',
      'https://host:00443',
    ]) {
      expect(validRelay(url), isFalse, reason: url);
      expect(validPeer('$id@$url'), isFalse, reason: url);
    }
  });
}
