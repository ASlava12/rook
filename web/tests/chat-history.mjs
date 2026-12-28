import test from 'node:test';
import assert from 'node:assert/strict';
import { readConversation } from '../dist/chat-history.js';

const row = (seq, kind) => ({ seq, kind, body: String(seq) });
function mockPages(t, pages) {
  t.mock.method(globalThis, 'fetch', async (path) => {
    const cursor = new URL(path, 'http://localhost').searchParams.get('before') ?? 'latest';
    assert.ok(Object.hasOwn(pages, cursor), 'unexpected page ' + cursor);
    return Response.json(pages[cursor]);
  });
}

test('replay keeps earlier answers and the prompt, even behind a whole page of tool results', async (t) => {
  mockPages(t, {
    latest: { items: [row(7, 'tool-result'), row(8, 'assistant')], previous: 7 },
    7: { items: [row(5, 'user'), row(6, 'tool-call')], previous: 5 },
    5: { items: [row(3, 'user'), row(4, 'assistant')], previous: 3 },
    3: { items: [row(0, 'user'), row(1, 'assistant'), row(2, 'note')], previous: null },
  });
  const result = await readConversation('s', () => true, { replay: true });
  assert.deepEqual(
    result.items.map((e) => e.seq),
    [3, 4, 5],
  );
  const older = await readConversation('s', () => true, result);
  assert.deepEqual(
    older.items.map((e) => e.seq),
    [0, 1, 2],
  );
  assert.equal(older.before, null);
});

test('a session change during a page read discards the response', async (t) => {
  mockPages(t, { latest: { items: [row(3, 'assistant')], previous: 3 } });
  assert.equal(await readConversation('a', () => false), null);
});

test('long replay skips live-only pages in bounded batches and resumes at its cursor', async (t) => {
  const pages = { latest: { items: [row(6, 'assistant')], previous: 6 } };
  for (let i = 6; i >= 4; i--) pages[i] = { items: [row(i - 1, 'tool-call')], previous: i - 1 };
  pages[3] = { items: [row(0, 'user'), row(1, 'assistant'), row(2, 'user')], previous: null };
  mockPages(t, pages);
  const first = await readConversation('s', () => true, { replay: true });
  assert.deepEqual(first, { items: [], before: 3, replay: true });
  const older = await readConversation('s', () => true, first);
  assert.deepEqual(
    older.items.map((e) => e.seq),
    [0, 1, 2],
  );
});
