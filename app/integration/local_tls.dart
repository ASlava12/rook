import 'dart:io';
import 'package:flutter_test/flutter_test.dart';

Future<(SecurityContext, SecurityContext)> localTls() async {
  final dir = await (await Directory(
    '../target',
  ).absolute.create(recursive: true)).createTemp('rook-monitor-');
  addTearDown(() => dir.delete(recursive: true));
  final cert = '${dir.path}/cert.pem', key = '${dir.path}/key.pem';
  final openssl = Platform.isWindows
      ? '${Platform.environment['ProgramFiles']}/Git/usr/bin/openssl.exe'
      : 'openssl';
  final generated = await Process.run(openssl, [
    'req',
    '-x509',
    '-newkey',
    'rsa:2048',
    '-nodes',
    '-days',
    '1',
    '-subj',
    '/CN=localhost',
    '-addext',
    'subjectAltName=IP:127.0.0.1',
    '-keyout',
    key,
    '-out',
    cert,
  ]);
  expect(generated.exitCode, 0, reason: generated.stderr.toString());
  final context = SecurityContext()
    ..useCertificateChain(cert)
    ..usePrivateKey(key);
  final trust = SecurityContext()..setTrustedCertificates(cert);
  return (context, trust);
}
