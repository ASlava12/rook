import 'dart:convert';
import 'dart:typed_data';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/tools.dart';

void main() {
  test(
    'Only local protocol v1 offers with two valid port numbers and an IPv4 address',
    () {
      final v = <String, dynamic>{
        'v': 1,
        'host': '192.168.10.2',
        'port': 9030,
        'pairPort': 9031,
        'invite': 'rook-pair:v1:${'a' * 43}:${'b' * 43}',
      };
      expect(parseInvite(jsonEncode(v)), v);
      for (final bad in [
        {'host': '0.0.0.0'},
        {'host': '192.168.1.999'},
        {'host': 'host:22'},
        {'host': '010.1.2.3'},
        {'host': '224.0.0.1'},
        {'v': 2},
        {'pairPort': -1},
        {'port': 65536},
        {'invite': 'other'},
      ]) {
        expect(
          () => parseInvite(jsonEncode({...v, ...bad})),
          throwsFormatException,
        );
      }
    },
  );
  test('PCM header for Whisper', () {
    final b = ByteData.sublistView(wav(Uint8List(32000)));
    expect(b.getUint32(24, Endian.little), 16000);
    expect(b.getUint32(40, Endian.little), 32000);
    expect(b.getUint16(22, Endian.little), 1);
  });
  testWidgets('Send and stop are separate actions', (tester) async {
    final field = TextEditingController();
    addTearDown(field.dispose);
    int sent = 0, stopped = 0;
    Widget input(bool busy) => MaterialApp(
      home: Scaffold(
        body: Compose(field, () => sent++, busy: busy, stop: () => stopped++),
      ),
    );
    await tester.pumpWidget(input(false));
    await tester.tap(find.byType(IconButton));
    await tester.pumpWidget(input(true));
    await tester.tap(find.byType(IconButton));
    expect([sent, stopped], [1, 1]);
  });
}
