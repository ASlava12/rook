import test from 'node:test';
import assert from 'node:assert/strict';
import { cleanSelection, redact } from '../dist/terminal-context.js';

test('terminal attachment drops control sequences, preserving Unicode and line breaks', () => {
  assert.equal(cleanSelection('\x1b[31mОшибка\x1b[0m\r\n\x1b]0;title\x07└─ test\0'), 'Ошибка\n└─ test');
});

test('sensitive terminal selections can be redacted before attaching', () => {
  const text =
    'token=foobar\nAuthorization: Bearer abcdefghijkl\n-----BEGIN PRIVATE KEY-----\nsecret key\n-----END PRIVATE KEY-----\nnormal line';
  assert.equal(redact(text), '[redacted]\n[redacted]\n[redacted]\nnormal line');
  assert.equal(redact('npm test'), 'npm test');
});
