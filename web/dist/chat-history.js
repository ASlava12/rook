import { api, el, md } from './lib.js';
import { savedToolCard } from './tool-card.js';
import { checkSummary, disclosure } from './turn-summary.js';

const internal = new Set([
  'wrote',
  'rook:extension-ui:v1',
  'rook:model-aux:v1',
  'rook:model-attempt:v1',
  'rook:model-delegation:v1',
  'compaction usage',
  'branch summary usage',
]);

// Historical nodes never share the live answer's streaming writer.
export function historyRow(session, e) {
  const row = (kind, ...kids) => el('div', { class: kind }, ...kids);
  if (e.kind === 'user') return row('you', '› ' + e.body);
  if (e.kind === 'assistant') {
    const node = row('md', md(e.body));
    node.dataset.modelCharacters = String(e.body.length);
    return node;
  }
  if (e.kind === 'tool-call' || e.kind === 'tool-result') return row('tool', savedToolCard(session, e));
  if (e.kind !== 'note' || e.internal || (e.internal === undefined && internal.has(e.label))) return null;
  if (e.label === 'rook:agent-message:v1') {
    try {
      const message = JSON.parse(e.body);
      return row(
        'agent',
        el(
          'div',
          { class: 'peer-message' },
          el('strong', {}, 'Agent ' + String(message.from || 'peer').slice(0, 8)),
          el('p', {}, String(message.text || '')),
        ),
      );
    } catch {
      return row('agent', 'Saved agent message has a longer body. Open Session history to read it.');
    }
  }
  const label = typeof e.body === 'string' && checkSummary(e.body);
  const text = e.label + ': ' + e.body;
  if (label) return row('open', disclosure(label, text));
  if (e.label === 'turn-result' || e.label === 'turn-summary') return row('stat', disclosure(e.label, text));
  return row('stat', text);
}

// A live replay starts *after* the prompt. Walk backwards in bounded batches,
// skipping the already streamed suffix, even when it fills several pages.
export async function readConversation(session, owns, { before, replay = false } = {}) {
  const base = '/api/sessions/' + encodeURIComponent(session) + '/history';
  const items = [];
  let prompts = 0;
  for (let page = 0; page < 4; page++) {
    const data = await api(base + (before == null ? '' : '?before=' + before));
    if (!owns()) return null;
    let entries = data.items;
    if (replay) {
      const index = entries.findLastIndex((e) => e.kind === 'user');
      entries = entries.slice(0, index + 1);
      if (index !== -1) replay = false;
    }
    prompts += entries.filter((e) => e.kind === 'user').length;
    items.unshift(...entries);
    const cursor = data.previous;
    if (!Number.isSafeInteger(cursor) || cursor < 1 || (before != null && cursor >= before)) {
      before = null;
      break;
    }
    before = cursor;
    if (prompts >= 2) break;
  }
  return { items, before, replay };
}
