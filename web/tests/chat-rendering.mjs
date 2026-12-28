import test from 'node:test';
import assert from 'node:assert/strict';
import { MAX_MODEL_CHARACTERS } from '../dist/streamed-markdown.js';
import { drafts } from '../dist/drafts.js';

let stream, parseCount = 0, next = 0;
const frames = new Map(), visibility = new Map();
globalThis.requestAnimationFrame = cb => { const id = ++next; frames.set(id, cb); return id; };
globalThis.cancelAnimationFrame = id => frames.delete(id);
class Node {
  constructor(tag, text = '') {
    this.tag = tag; this.text = text; this.nodeType = tag === '#text' ? 3 : 1;
    this.children = []; this.dataset = {}; this.className = ''; this.listeners = {}; this.value = ''; this.parent = null;
  }
  append(...nodes) { for (const node of nodes) { node.remove(); node.parent = this; this.children.push(node); } }
  remove() { if (this.parent) this.parent.children.splice(this.parent.children.indexOf(this), 1); this.parent = null; }
  replaceChildren(...nodes) {
    if (this.className === 'md') parseCount++;
    for (const node of this.children) node.parent = null;
    this.children = []; this.text = ''; this.append(...nodes);
  }
  replaceWith(node) { const parent = this.parent; if (!parent) return; const at = parent.children.indexOf(this); this.remove(); node.parent = parent; parent.children.splice(at, 0, node); }
  setAttribute(name, value) { this[name] = value; }
  addEventListener(name, handler) { this.listeners[name] = handler; }
  get textContent() { return this.text + this.children.map(c => c.textContent).join(''); }
  set textContent(value) { this.replaceChildren(); this.text = value; }
  get isConnected() { return this === stream || !!this.parent?.isConnected; }
  get childElementCount() { return this.children.filter(c => c.nodeType === 1).length; }
  get firstChild() { return this.children[0]; }
  get lastElementChild() { return this.children.at(-1); }
  get nextSibling() { return this.parent?.children[this.parent.children.indexOf(this)+1]; }
  appendData(text) { this.text += text; }
  get firstElementChild() { return this.children.find(c => c.nodeType === 1); }
  all() { return this.children.flatMap(c => [c, ...c.all()]); }
  querySelectorAll(selector) {
    return this.all().filter(c => selector === 'input, button' ? ['input', 'button'].includes(c.tag) :
      selector === '[data-input-key]' ? !!c.dataset.inputKey :
        selector === '[data-receipt]' ? !!c.dataset.receipt :
        selector === '.approve, .ask-form' ? ['approve', 'ask-form'].includes(c.className) : false);
  }
}
stream = new Node('div');
globalThis.document = {
  querySelector: selector => selector === '#stream' ? stream : null,
  querySelectorAll: selector => stream?.querySelectorAll(selector === '#stream [data-input-key]' ? '[data-input-key]' : selector) || [],
  addEventListener: (name, cb) => visibility.set(name, cb),
  createElement: tag => new Node(tag), createTextNode: text => new Node('#text', text), createDocumentFragment: () => new Node('#fragment'),
};
globalThis.window = {};
globalThis.location = { protocol: 'http:', host: 'localhost' };
const storage = new Map();
globalThis.sessionStorage = { getItem: k => storage.get(k) ?? null, setItem: (k, v) => storage.set(k, v), removeItem: k => storage.delete(k) };
class Socket {
  constructor() { this.readyState = 1; this.sent = []; }
  addEventListener() {}
  send(value) { this.sent.push(JSON.parse(value)); }
  receive(value) { this.onmessage({ data: JSON.stringify(value) }); }
  close() { this.readyState = 3; this.onclose(); }
}
globalThis.WebSocket = Socket;
const { state, nav } = await import('../dist/lib.js');
const chat = await import('../dist/chat.js');
nav.go = () => {};
const snapshot = (session = 'fixture', questions = []) => ({ type: 'snapshot', session, running: true, approvals: [], questions });
function start() {
  const socket = chat.connect(); socket.receive(snapshot()); socket.receive({ type: 'turn', id: 'turn' });
  parseCount = 0; return socket;
}
const text = (socket, value) => socket.receive({ type: 'text', text: value });
const frame = () => { for (const cb of [...frames.values()]) cb(); };
const answers = () => stream.children.filter(n => n.className === 'md');
const finish = (socket, reply) => socket.receive({ type: 'done', reply, steps: 1, input_tokens: 0, output_tokens: 0, delegated: [] });

test('inactivity notices render as observations and notify once per episode across snapshots', () => {
  const notices = [];
  globalThis.Notification = class {
    static permission = 'granted';
    constructor(title, options) { notices.push({ title, options }); }
  };
  window.Notification = globalThis.Notification;
  document.hidden = true;
  const socket = start();
  const observed = { session: 'fixture', generation: 'first', stage: 'model', idle_secs: 301, threshold_secs: 300, last_progress_at: 1, notifications: 1, stalled: true, owner_live: true };
  socket.receive({ type: 'activity', state: observed });
  assert.match(stream.textContent, /no observed progress for 301s/);
  assert.equal(notices.length, 1);
  socket.receive(snapshot());
  socket.receive({ type: 'activity', state: observed });
  assert.equal(notices.length, 1, 'reattaching the same episode cannot notify twice');
  socket.receive({ type: 'activity', state: { ...observed, last_progress_at: 2, notifications: 2 } });
  assert.equal(notices.length, 2);
  socket.receive({ type: 'activity', state: { ...observed, owner_live: false, notifications: 3 } });
  assert.equal(notices.length, 2, 'saved or finished work does not trigger a live notification');
  socket.receive({ type: 'activity', state: { ...observed, generation: 'successor', last_progress_at: 2, notifications: 2 } });
  assert.equal(notices.length, 3, 'a successor owner has its own episodes even in the same timestamp');
  document.hidden = false;
});

test('scheduled retries show their deadline without reporting a model stall or notifying', () => {
  const notices = [];
  globalThis.Notification = class {
    static permission = 'granted';
    constructor(title) { notices.push(title); }
  };
  window.Notification = globalThis.Notification;
  document.hidden = true;
  const socket = start();
  socket.receive({ type: 'activity', state: {
    session: 'scheduled-case', generation: 'retry', stage: 'queued',
    retry_at: Math.floor(Date.now() / 1000) + 1800,
    idle_secs: 1801, threshold_secs: 1800, last_progress_at: 1,
    notifications: 0, stalled: false, owner_live: true
  } });
  assert.match(stream.textContent, /scheduled-case: waiting to retry at/);
  assert.doesNotMatch(stream.textContent, /scheduled-case: queued|scheduled-case: model/);
  assert.match(stream.textContent, /no observed progress for 1801s/);
  assert.equal(notices.length, 0, 'an expected retry wait is not a model inactivity notice');
  document.hidden = false;
});

test('provider backoff is visible in live chat without a false inactivity notification', () => {
  const notices = [];
  globalThis.Notification = class {
    static permission = 'granted';
    constructor(title) { notices.push(title); }
  };
  window.Notification = globalThis.Notification;
  document.hidden = true;
  const socket = start();
  socket.receive({ type: 'activity', state: {
    session: 'provider-case', generation: 'retry', stage: 'model',
    provider_wait: { until_ms: Date.now() + 45000, next_attempt: 2, status: 429 },
    idle_secs: 40, threshold_secs: 30, last_progress_at: 1,
    notifications: 0, stalled: false, owner_live: true
  } });
  assert.match(stream.textContent, /provider-case: provider retry in 45s after HTTP 429 \(attempt 2\)/);
  assert.match(stream.textContent, /no observed progress for 40s/);
  assert.equal(notices.length, 0);
  document.hidden = false;
});

test('Done before a pending frame preserves a complete split fence without a duplicate or source attribute', () => {
  const socket = start(), reply = 'Paragraph\n\n```sql\nSELECT "🦉";\n```\n\nFinal';
  for (const part of reply.split('')) text(socket, part);
  assert.equal(parseCount, 0); assert.equal(frames.size, 1);
  const pending = [...frames.values()][0]; finish(socket, reply); pending();
  assert.equal(parseCount, 1); assert.equal(answers().length, 1);
  assert.equal(answers()[0].all().find(n => n.tag === 'code').textContent, 'SELECT "🦉";');
  assert(answers()[0].textContent.includes('Final')); assert.equal(answers()[0].dataset.text, undefined);
  assert.equal(frames.size, 0);
});

test('an authoritative final reply replaces a partial current answer instead of duplicating it', () => {
  const socket = start(); text(socket, 'Incomplete'); frame(); finish(socket, 'Complete final');
  assert.equal(answers().length, 1); assert.equal(answers()[0].textContent, 'Complete final');
});

test('error failure cancellation and disconnect synchronously flush pending text', () => {
  for (const event of [{ type: 'error', message: 'bad' }, { type: 'failed', message: 'bad' }, { type: 'cancelled' }, null]) {
    const socket = start(); text(socket, 'visible partial'); const pending = [...frames.values()][0];
    if (event) socket.receive(event); else socket.close();
    assert.equal(answers()[0].textContent, 'visible partial'); assert.equal(parseCount, 1);
    pending(); assert.equal(parseCount, 1); assert.equal(frames.size, 0);
  }
});

test('Stop flushes its pending frame before sending the admitted turn control', () => {
  const socket = start(); socket.receive({ type: 'goal', generation: null });
  text(socket, 'partial before Stop'); chat.stop();
  assert.equal(answers()[0].textContent, 'partial before Stop'); assert.equal(parseCount, 1);
  const sent = socket.sent.at(-1); assert.equal(sent.type, 'stop'); assert.equal(sent.turn, 'turn');
  assert.equal(JSON.parse(storage.get('rook:pending-stop')).id, sent.id);
  socket.receive({ type: 'stop_applied', id: sent.id }); socket.receive({ type: 'cancelled' });
});

test('snapshot discards old frames while recovering the same private question and composer draft', () => {
  const socket = start(), question = { type: 'ask', id: 'same', questions: [{ question: 'Choose next', choices: [], multi: false }] };
  state.chat.draft = 'composer draft'; socket.receive(question);
  const form = stream.all().find(n => n.className === 'ask-form'), input = form.all().find(n => n.tag === 'input');
  input.value = 'private answer'; text(socket, 'old streamed branch'); const obsolete = [...frames.values()][0];
  socket.receive(snapshot('fixture', ['same'])); socket.receive(question);
  text(socket, 'new owned branch'); obsolete(); assert.equal(parseCount, 0);
  frame(); assert.equal(answers().length, 1); assert.equal(answers()[0].textContent, 'new owned branch');
  assert.equal(stream.all().find(n => n.className === 'ask-form'), form); assert.equal(input.value, 'private answer');
  assert.equal(state.chat.draft, 'composer draft');
  socket.receive({ type: 'cancelled' });
});

test('branch selection rejects a late old socket and callback without losing the current draft', () => {
  const old = start(); state.chat.draft = 'saved draft'; text(old, 'old branch');
  const obsolete = [...frames.values()][0]; chat.continueIn('new-branch');
  const fresh = chat.connect(); fresh.receive(snapshot('new-branch')); text(fresh, 'new branch');
  old.receive({ type: 'text', text: 'late old connection' }); obsolete();
  assert.equal(parseCount, 0); frame(); assert.equal(answers()[0].textContent, 'new branch');
  assert.equal(state.chat.draft, '', 'a different session has its own draft');
  assert.equal(drafts.get('fixture',state.chat.workspace), 'saved draft');
  assert.equal(state.chat.session, 'new-branch');
  fresh.receive({ type: 'cancelled' });
});

test('queued corrections flush model text on acceptance and keep one receipt with monotonic ownership', () => {
  const socket = start(), receipt = { session: 'fixture', reference: 'queued-correction', revision: 0, status: 'queued' };
  state.chat.draft = 'independent composer';
  socket.receive({ type: 'agent', text: 'queued next', receipt });
  text(socket, 'current answer');
  socket.receive({ type: 'interjected', text: 'accepted next', receipt: { ...receipt, revision: 1, status: 'accepted' } });
  assert.equal(answers()[0].textContent, 'current answer'); assert.equal(parseCount, 1);
  text(socket, 'after acceptance');
  socket.receive({ type: 'agent', text: 'stale queued', receipt });
  socket.receive({ type: 'agent', text: 'foreign receipt', receipt: { ...receipt, session: 'another-session', revision: 2 } });
  assert.equal(parseCount, 1, 'stale/foreign updates cannot flush a new owned model burst');
  const rows = stream.querySelectorAll('[data-receipt]'); assert.equal(rows.length, 1);
  assert.equal(rows[0].dataset.status, 'accepted'); assert.match(rows[0].textContent, /accepted next/);
  assert.doesNotMatch(rows[0].textContent, /stale|foreign/);
  assert.equal(state.chat.draft, 'independent composer');
  frame(); assert.equal(answers()[1].textContent, 'after acceptance'); socket.receive({ type: 'cancelled' });
});

test('follow-up flushes the previous turn and identity changes discard obsolete scheduled work', () => {
  const socket = start(); text(socket, 'previous turn'); socket.receive({ type: 'follow_up', id: 'next' });
  assert.equal(answers()[0].textContent, 'previous turn');
  socket.receive({ type: 'turn', id: 'next-turn' }); text(socket, 'obsolete pending'); const obsolete = [...frames.values()][0];
  socket.receive({ type: 'turn', id: 'last-turn' }); text(socket, 'last turn'); obsolete();
  assert.equal(parseCount, 1); socket.receive({ type: 'turn', id: 'last-turn' }); frame();
  assert.equal(answers().at(-1).textContent, 'last turn'); socket.receive({ type: 'cancelled' });
});

test('view replacement and visibility change cannot deliver text to an unrelated viewport', () => {
  const socket = start(); text(socket, 'old viewport'); const old = stream; stream = null; frame();
  stream = new Node('div'); text(socket, 'visible now'); visibility.get('visibilitychange')();
  assert.equal(old.children.find(n => n.className === 'md').textContent, '');
  assert.equal(answers()[0].textContent, 'visible now');
  socket.receive({ type: 'cancelled' });
});

test('recovered history renders every assistant synchronously', async () => {
  const socket = start(); socket.receive({ type: 'cancelled' });
  globalThis.fetch = async url => ({ ok: true, json: async () => url.endsWith('/history')
    ? { items: [{ kind: 'assistant', body: 'First saved answer' }, { kind: 'assistant', body: 'Second saved answer' }] }
    : {} });
  await chat.resume('saved'); assert.deepEqual(answers().map(n => n.textContent), ['First saved answer', 'Second saved answer']);
  assert.equal(frames.size, 0);
});

test('late successful and failed history loads cannot overwrite a newer view even for the same session', async () => {
  for (const fail of [false, true]) {
    const socket = start(); socket.receive({ type: 'cancelled' });
    let finishFetch, started;
    const pending = new Promise(resolve => { started = resolve; });
    globalThis.fetch = async url => {
      if (!url.endsWith('/history')) return { ok: true, json: async () => ({}) };
      started();
      await new Promise((resolve, reject) => { finishFetch = fail ? () => reject(new Error('obsolete failure')) : resolve; });
      return { ok: true, json: async () => ({ items: [{ kind: 'assistant', body: 'obsolete success' }] }) };
    };
    const old = chat.resume('same-session'); await pending;
    globalThis.fetch = async url => ({ ok: true, json: async () => url.endsWith('/history')
      ? { items: [{ kind: 'assistant', body: 'new saved view' }] } : {} });
    await chat.resume('same-session'); finishFetch(); await old;
    assert.deepEqual(answers().map(n => n.textContent), ['new saved view']);
    assert.doesNotMatch(stream.textContent, /obsolete/);
  }
});

test('large single replies actually reach the live cap and total retained model text retires old blocks', () => {
  const socket = start(); const tooLarge = 'x'.repeat(MAX_MODEL_CHARACTERS + 1024);
  assert(tooLarge.length > MAX_MODEL_CHARACTERS);
  text(socket, tooLarge); frame();
  assert.equal(Number(answers()[0].dataset.modelCharacters), MAX_MODEL_CHARACTERS);
  assert.match(answers()[0].textContent, /Displayed answer shortened.*fixture/);
  socket.receive({ type: 'reasoning', text: 'boundary' });
  for (let i = 0; i < 4; i++) { text(socket, tooLarge); socket.receive({ type: 'reasoning', text: 'boundary' }); }
  assert.equal(answers().length, 4, 'five capped answers must exceed the total 4 Mi-unit admission budget');
  assert.equal(answers().reduce((n, answer) => n + Number(answer.dataset.modelCharacters), 0), 4 * MAX_MODEL_CHARACTERS);
  socket.receive({ type: 'cancelled' });
});

test('an unpriced external executor remains visibly unfinished with its report and inspection question', () => {
  const socket = start();
  socket.receive({ type: 'done', reply: 'External child reported GENUINE_ACP.', steps: 1,
    input_tokens: 10, output_tokens: 5, delegated: ['external-child'],
    stopped: 'subrecipe_cost_unknown', open_questions: ['Inspect external-child and the actual workspace changes.'] });
  assert.match(stream.textContent, /External child reported GENUINE_ACP/);
  assert.match(stream.textContent, /unverified model usage or cost/);
  assert.match(stream.textContent, /Inspect external-child/);
  assert.doesNotMatch(stream.textContent, /subrecipe_cost_unknown/);
  assert.equal(socket.sent.filter(m => m.type === 'prompt').length, 0, 'a UI outcome cannot retry an external operation');
});

test('a long reasoning stream and a live refresh preserve earlier conversation and the latest prompt',()=>{
  const socket=start();
  socket.receive({type:'interjected',text:'first prompt'});
  finish(socket,'first reply');
  socket.receive({type:'interjected',text:'next prompt'});
  for(let i=0;i<2200;i++)socket.receive({type:'reasoning',text:'x'});
  assert.equal(stream.children.filter(node=>node.className==='think').length,1);
  assert.match(stream.textContent,/first prompt.*first reply.*next prompt/);
  socket.receive(snapshot());
  text(socket,'replayed answer');frame();
  assert.deepEqual(answers().map(n=>n.textContent),['first reply','replayed answer']);
  assert.equal(stream.children.filter(n=>n.className==='you').length,2);
  assert.doesNotMatch(stream.textContent,/xxx/);
  socket.receive(snapshot('different'));
  assert.doesNotMatch(stream.textContent,/first prompt|first reply|next prompt/);
  socket.receive({type:'cancelled'});
});
