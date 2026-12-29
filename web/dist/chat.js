import {historyRow,readConversation} from './chat-history.js';
import {checkSummary,disclosure,turnDetails} from './turn-summary.js';
import {renderClips,terminalFiles,clearClips} from './terminal-context.js';
// The chat: one socket for the tab's lifetime, a session that can be resumed,
// a turn that can be stopped, and the agent's questions answered in place.
import { $, el, api, ago, md, state, nav, notify, askToNotify, jsonWithin } from './lib.js';
import { historyPanel } from './history.js';
import { activityPhase } from './activity.js';
import { savedToolCard } from './tool-card.js';
import { branchPanel } from './branches.js';
import { backgroundPanel } from './background.js';
import { mcpPanel } from './mcp.js';
import { queuePanel, takeRestored } from './queue.js';
import { pendingSubmission, submissionError, submitSteering } from './submission.js';
import { promptRetry } from './prompt-retry.js';
import { stopRetry } from './stop-retry.js';
import { admitDraftFiles, imageFile } from './draft-files.js';
import { extensionPanel, readExtension } from './extension-ui.js';
import { appsPanel } from './mcp-apps.js';
import { presetPanel } from './presets.js';
import { streamedMarkdown } from './streamed-markdown.js';
import { icon } from './icons.js';
import { drafts } from './drafts.js';
import { workbench } from './workbench.js';
import { followViewport } from './scroll-follow.js';
import { openRecovery, refreshRecovery } from './execution-recovery.js';
import { connectionRecovery } from './connection-recovery.js';

// Scrollback, not the record: the session holds every word of this and the
// sessions tab reads it back, so a tab left open for a day need not keep an
// afternoon of turns in the document to stay recoverable.
const MAX_SCROLLBACK_BLOCKS = 2000;
const MAX_SCROLLBACK_MODEL_CHARACTERS = 4 << 20;

let socket = null;
// Its full admitted text is parsed once per frame, with explicit ownership.
let current = null;
let historyLoad = 0;
let retainedInputs = new Map();
const retryPrompt = promptRetry();
const retryStop = stopRetry();
let goalGeneration = null;
let goalObserved = false;
let turnId = null;
let retainedDraftFiles = [];
let extensionDisplay = null;
let extensionLoad = 0;
let inspector = null;
let scrollFollow = null;
let viewGeneration = 0;
let draftTimer = null;
let recovery = null;

function connectionChanged({kind}) {
  state.chat.connection=kind;
  const notice=$('#chat-connection'),title=$('#connection-title'),description=$('#connection-description');
  if(notice){
    notice.hidden=kind==='ready';notice.dataset.kind=kind;
    title.textContent=kind==='project'?'Choose a project folder':kind==='connecting'?'Connecting to Rook…':'Connection to Rook lost';
    description.textContent=kind==='project'
      ?'The selected folder is unavailable. Choose an existing folder to start working.'
      :kind==='connecting'?'Restoring your connection. Your draft stays here.'
      :'Your draft is kept in this tab. Reconnecting automatically; keep rookd and the web server running.';
    if(retryPrompt.candidate()||retryStop.candidate())description.textContent+=' Saved requests are not resent automatically. Use the recovery controls below after reconnecting.';
    const choose=$('#connection-project');if(choose)choose.hidden=kind!=='project';
  }
  const button=$('#reconnect-chat');if(button){button.hidden=kind==='ready';button.disabled=kind==='connecting';}
  const submit=$('#send');if(submit)submit.disabled=kind==='project';
  chatChanged();
}

async function inspectConnection(signal) {
  const health=await api('/api/health',undefined,signal);
  const workspace=state.chat.workspace||health.workspace;
  if(workspace){
    const reply=await fetch(`/api/files?limit=1&workspace=${encodeURIComponent(workspace)}`,{signal,cache:'no-store'});
    await reply.body?.cancel();
    if([400,404,422,500].includes(reply.status))return {kind:'project'};
    if(!reply.ok)throw new Error('Workspace connection unavailable');
  }
  return {kind:'ready'};
}

function saveDraft() {
  clearTimeout(draftTimer);
  const persisted = drafts.save(state.chat.session,state.chat.workspace,state.chat.draft ?? '');
  const notice=$('#draft-notice');
  if(notice){notice.textContent=persisted?'':'Draft recovery unavailable for this text. Keep this tab open.';notice.hidden=persisted;}
}
function chatChanged() {
  const main=$('#chat-main');
  main?.setAttribute('data-empty',String(!state.chat.session&&!state.chat.busy));
  nav.chatChanged(); inspector?.update();
}
nav.disposeChat = () => {
  viewGeneration++;saveDraft();finishModel(false);
  recovery?.dispose();recovery=null;
  inspector?.dispose();inspector=null;scrollFollow?.dispose();scrollFollow=null;
  nav.inspect=()=>{};
};
globalThis.addEventListener?.('pagehide',saveDraft);

function extensionUi(ui) {
 if (ui?.session !== state.chat.session || !Number.isSafeInteger(ui.through) || ui.through < 0) return;
 if (extensionDisplay?.session === ui.session && extensionDisplay.through > ui.through) return;
 const panel = $('#extension-widget');
 try {
  const content = extensionPanel(ui.state);
  extensionDisplay = ui;
  if (panel) { panel.replaceChildren(content); panel.hidden = content.hidden; }
 } catch (error) {
  extensionDisplay = null;
  if (panel) { panel.replaceChildren(el('p', {class:'warn'}, `${error.message}; inspect Context`)); panel.hidden = false; }
 }
}

function resetExtensions() {
 extensionDisplay = null; extensionLoad++;
 const panel = $('#extension-widget'); if (panel) { panel.replaceChildren(); panel.hidden = true; }
}

async function restoreExtensions(session) {
 const load = ++extensionLoad;
 try {
  const event = await readExtension(session);
  if (load === extensionLoad && session === state.chat.session) extensionUi(event.extension_ui);
 } catch { /* Streaming state remains usable; the saved Context is available. */ }
}

const chatOut = () => $('#stream');

function block(kind, ...kids) {
  if (kind !== 'md') finishModel();
  const out = chatOut();
  if (!out) return null;
  const following=kind==='you'||(scrollFollow?.viewport===out?scrollFollow.before():true);
  const n = el('div', { class: kind }, ...kids);
  out.append(n);
  while (out.childElementCount > MAX_SCROLLBACK_BLOCKS) out.firstElementChild.remove();
  if(scrollFollow?.viewport===out)scrollFollow.after(following);else out.scrollTop=out.scrollHeight;
  return n;
}

// The marker owns its asynchronous reads. A later snapshot or navigation
// detaches it, so a late page cannot be inserted into another conversation.
function historyMarker(out,session,replay){
  const button=el('button',{class:'older-messages',type:'button'},'Loading conversation…');
  out.append(button);
  let cursor={replay};
  const owns=()=>button.isConnected&&chatOut()===out&&state.chat.session===session;
  async function load(initial){
    if(!owns()||button.disabled)return;
    button.disabled=true;
    try{
      const page=await readConversation(session,owns,cursor);
      if(!page||!owns())return;
      const nodes=page.items.map(e=>historyRow(session,e)).filter(Boolean);
      let bytes=0;
      for(const row of [...out.children,...nodes])bytes+=Number(row.dataset.modelCharacters||0);
      if(out.childElementCount+nodes.length>MAX_SCROLLBACK_BLOCKS||bytes>MAX_SCROLLBACK_MODEL_CHARACTERS){
        button.textContent='Earlier messages in Session history';
        button.onclick=()=>nav.go('sessions');
        return;
      }
      const following=initial&&scrollFollow?.before();
      const anchor=button.nextElementSibling;
      const y=anchor?.getBoundingClientRect().top;
      button.after(...nodes);
      cursor={before:page.before,replay:page.replay};
      if(cursor.before==null)button.remove();
      else button.textContent='Load earlier messages';
      if(following)scrollFollow.latest();
      else if(anchor)out.scrollTop+=anchor.getBoundingClientRect().top-y;
    }catch(error){
      if(owns()){button.textContent='Retry loading conversation';button.title=error.error||String(error);}
    }finally{button.disabled=false;}
  }
  button.onclick=()=>load(false);
  return load(true);
}

function reasoning(text){
  finishModel();
  const out=chatOut();
  if(!out||!text)return;
  // A reasoning delta may be only one token. Counting it as a message
  // used to evict the entire conversation during a single long response.
  const last=out.lastElementChild;
  const length=Number(last?.dataset.reasoningLength);
  if(last?.className==='think'&&length+text.length<=65536){
    const following=scrollFollow?.before();
    last.firstElementChild.lastElementChild.firstChild.appendData(text);
    last.dataset.reasoningLength=String(length+text.length);
    if(following)scrollFollow.latest();
    return;
  }
  const node=block('think',disclosure('Reasoning',text));
  if(node)node.dataset.reasoningLength=String(text.length);
}

function say(kind, text) {
  finishModel();
  return block(kind, text);
}

// Receipt metadata is kept on bounded scrollback nodes, not in a second history.
function receiptNotice(receipt, text) {
  if (receipt.session !== state.chat.session) return;
  const out = chatOut();
  if (!out) return;
  let row = [...out.querySelectorAll('[data-receipt]')].find(node => node.dataset.receipt === receipt.reference);
  if (row) {
    const revision = BigInt(row.dataset.revision);
    const incoming = BigInt(receipt.revision);
    if (incoming < revision || (incoming === revision && row.dataset.status !== 'queued')) return;
  } else row = say('stat', '');
  row.dataset.receipt = receipt.reference;
  row.dataset.revision = String(receipt.revision);
  row.dataset.status = receipt.status;
  row.textContent = `[${receipt.reference} · r${receipt.revision} · ${receipt.status}] ${text}`;
  finishModel();
}

function receiveQueueReceipt(session, entry, submittedText) {
  const input = $('#chat-input');
  if (submittedText !== undefined && session === state.chat.session &&
      (input?.value ?? state.chat.draft ?? '').trim() === submittedText) {
    if (input) input.value = '';
    state.chat.draft = '';
  }
  const r = entry.receipt;
  receiptNotice({ session, reference: entry.reference, revision: r.revision,
    status: r.applied_at !== null ? 'accepted' : r.withdrawn_at !== null ? 'withdrawn' : 'queued' }, r.text);
}

function finishModel(flush = true) {
  if (!flush) historyLoad++;
  if (flush) current?.writer.flush();
  current?.writer.discard();
  current = null;
}

document.addEventListener?.('visibilitychange', () => current?.writer.flush());

function modelSpace(node, length) {
  node.dataset.modelCharacters = String(length);
  const out = chatOut();
  let total = 0;
  for (const child of out.children) total += Number(child.dataset?.modelCharacters || 0);
  // Retire old rendered answers before building the next tree. Only numeric
  // admission metadata stays on nodes; completed source strings are released.
  while (total > MAX_SCROLLBACK_MODEL_CHARACTERS && out.firstElementChild !== node) {
    const oldest = out.firstElementChild;
    total -= Number(oldest.dataset?.modelCharacters || 0);
    oldest.remove();
  }
}

function saidByModel(text, replace = false) {
  if (current && !current.owns()) finishModel(false);
  if (!current) {
    const node = block('md', '');
    // A running turn keeps streaming while history is open on another tab.
    // Its durable events remain readable even when there is no chat viewport.
    if (!node) return;
    const connection = socket, session = state.chat.session, turn = turnId, out = chatOut();
    const owns = () => node.isConnected && chatOut() === out && socket === connection &&
      state.chat.session === session && turnId === turn;
    const writer = streamedMarkdown({ isCurrent: owns, render: (source, clipped) => {
      const following=scrollFollow?.viewport===out?scrollFollow.before():true;
      modelSpace(node, source.length);
      node.replaceChildren(md(source));
      if (clipped) node.append(el('p', { class: 'warn' },
        `Displayed answer shortened; inspect the saved response in Sessions (${session || 'current session'}).`));
      if(scrollFollow?.viewport===out)scrollFollow.after(following);else out.scrollTop=out.scrollHeight;
    } });
    current = { writer, owns };
  }
  if (replace) current.writer.replace(text); else current.writer.append(text);
}

function setTitle() {
  document.title = state.chat.waiting ? '? rook' : state.chat.busy ? '● rook' : 'rook';
  chatChanged();
}

/// The page is watching a turn — whether it asked for one or joined one.
///
/// The mirror of `done`, and by the same route: the controls are found by id,
/// because a turn can now be joined from the socket's own handler, which is
/// nowhere near the composer that made them.
function working() {
  state.chat.busy = true;
  setTitle();
  const send = $('#send'), stop = $('#stop');
  if (send) send.textContent = '…';
  if (stop) stop.hidden = false;
  renderPromptRetry();
  renderStopRetry();
}

let routeBlocked = null;
const blockedKey = 'rook:blocked-model-prompt';
try {
  const saved = retryPrompt.candidate();
  if (saved && sessionStorage.getItem(blockedKey) === saved.id) routeBlocked = saved;
} catch { /* Tab storage can be disabled. */ }
function setRouteBlocked(frame) {
  routeBlocked = frame;
  try {
    if (frame) sessionStorage.setItem(blockedKey, frame.id);
    else sessionStorage.removeItem(blockedKey);
  } catch { /* Keep recovery available in this window. */ }
}
let confirmingRoute = false;
function renderPromptRetry() {
  const retry = $('#retry-prompt');
  const pending = retryPrompt.candidate();
  if (retry) {
    const blocked = pending && routeBlocked === pending;
    retry.textContent = blocked ? 'Confirm model and retry' : 'Retry saved prompt';
    retry.title = blocked ? 'Review the model connection before resending' : 'Resend the exact previous prompt and caller ID after uncertain delivery';
    retry.disabled = confirmingRoute;
  }
  if ($('#discard-prompt')) $('#discard-prompt').disabled = confirmingRoute;
  if (routeBlocked && routeBlocked !== pending) setRouteBlocked(null);
  const visible = !!pending && !state.chat.busy;
  for (const id of ['#retry-prompt', '#discard-prompt']) {
    const button = $(id);
    if (button) button.hidden = !visible;
  }
}

function renderStopRetry() {
  const visible = !!retryStop.candidate() || !!retryStop.error();
  for (const id of ['#retry-stop', '#discard-stop']) {
    const button = $(id);
    if (button) button.hidden = !visible;
  }
}

// The one line a call in flight keeps, rewritten rather than repeated.
let callStatus = null;
const MAX_PENDING_CALLS = 128;
let pendingCalls = [];
function stillGoing(text) {
  if (callStatus && callStatus.isConnected) callStatus.textContent = text;
  else callStatus = say('stat', text);
}

function toolStarted(e) {
  finishModel(); callStatus = null;
  const summary = el('summary', {}, `· ${e.doing || e.name}`);
  const meta = el('p', { class: 'sub' }, 'Running; saved result is available in history after completion.');
  const card = el('details', { class: 'live-tool-card' }, summary, meta);
  const container = block('tool', card);
  if (!container) return;
  if (pendingCalls.length >= MAX_PENDING_CALLS) {
    const old = pendingCalls.shift();
    old.meta.textContent = 'Status no longer retained in this tab; inspect saved history.';
  }
  pendingCalls.push({ name: e.name, doing: e.doing, meta, card, container, session: state.chat.session, started: Date.now() });
}

function toolFinished(e) {
  callStatus = null;
  const at = pendingCalls.findIndex(call => call.name === e.name);
  if (at < 0) return;
  const [call] = pendingCalls.splice(at, 1);
  const observed = Math.max(0, Date.now() - call.started);
  call.meta.textContent = `${e.failed ? 'Failed' : 'Finished'} · observed ${observed} ms in this tab. Read the saved result in history; this status does not verify current files or tests.`;
  if (e.result_seq != null && call.session && call.container.isConnected) {
    const saved = savedToolCard(call.session, { seq: e.result_seq, kind: 'tool-result', label: e.name, doing: call.doing });
    saved.open = call.card.open;
    call.container.replaceChildren(call.meta, saved);
  }
  finishModel();
}

function clearPendingCalls() {
  for (const call of pendingCalls) call.meta.textContent = 'Turn ended before this tab saw a result; inspect saved history.';
  pendingCalls = [];
}

function done(keepInputs = false) {
  finishModel();
  clearPendingCalls();
  if (!keepInputs) retainedInputs.clear();
  state.chat.busy = false;
  state.chat.waiting = false;
  // Whatever the turn was waiting for goes with it. An `Allow once` button for
  // a turn that has ended is a control that does nothing, and nothing about it
  // says so — the terminal had the same fault, where it was worse, because an
  // approval there holds the keyboard.
  clearPrivateInputs();
  for (const open of document.querySelectorAll('.approve, .ask-form')) {
    if (keepInputs) {
      for (const control of open.querySelectorAll('input, button')) control.disabled = true;
    } else open.replaceWith(el('div', { class: 'stat' }, 'the turn ended, so what it was waiting for is gone'));
  }
  setTitle();
  const send = $('#send'), stop = $('#stop');
  if (send) send.textContent = 'Send';
  if (stop) stop.hidden = true;
  renderPromptRetry();
  renderStopRetry();
  void refreshRecovery();
}

export function connect() {
  if (socket && socket.readyState <= 1) return socket;
  state.chat.connected=false;
  connectionChanged({kind:'connecting'});
  socket = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/api/chat?live_snapshots=true${state.chat.workspace?`&workspace=${encodeURIComponent(state.chat.workspace)}`:''}`);
  const connection = socket;
  socket.onmessage = (event) => {
    if (socket !== connection) return;
    const e = JSON.parse(event.data);
    switch (e.type) {
      case 'inputs': {
        const active = new Set([
          ...e.approvals.map(id => `approval:${id}`),
          ...e.questions.map(id => `question:${id}`),
        ]);
        for (const node of document.querySelectorAll('#stream [data-input-key]')) {
          if (!active.has(node.dataset.inputKey)) {
            for (const field of node.querySelectorAll('input[type="password"]')) field.value = '';
            node.replaceWith(el('div', { class: 'stat' }, 'request resolved'));
          }
        }
        retainedInputs = new Map([...retainedInputs].filter(([key]) => active.has(key)));
        state.chat.waiting = active.size > 0;
        setTitle();
        break;
      }
      case 'snapshot': {
        clearPrivateInputs();
        finishModel(false);
        if (state.chat.session !== e.session) resetExtensions();
        goalGeneration = null;
        goalObserved = false;
        turnId = null;
        const active = new Set([
          ...e.approvals.map(id => `approval:${id}`),
          ...e.questions.map(id => `question:${id}`),
        ]);
        const out = chatOut();
        const visible = out ? [...out.querySelectorAll('[data-input-key]')] : [];
        const candidates = [...retainedInputs, ...visible.map(node => [node.dataset.inputKey, node])];
        retainedInputs = new Map(candidates.filter(([key]) => active.has(key)));
        const prompt=state.chat.session===e.session && out && [...out.children].findLast(row=>row.className==='you');
        state.chat.session = e.session;
        if(out){
          if(prompt){
            // Replace only this turn. Keep the submitted prompt and all
            // completed turns, even if the latest prompt is not yet durable.
            while(prompt.nextSibling)prompt.nextSibling.remove();
          }else{
            out.replaceChildren();
            if(scrollFollow?.viewport===out)void historyMarker(out,e.session,true);
          }
        }
        callStatus = null; pendingCalls = [];
        state.chat.spent = null; state.chat.context = null; state.chat.modelRequest = null;
        state.chat.waiting = false;
        if (e.running) working(); else done();
        say('stat', e.running ? '[joined a turn already running here]' : '[nothing is running in this session]');
        if (e.truncated) say('stat', '[live view refreshed; saved conversation is in history]');
        renderSettings(); renderPicker(); refreshModelSelection(e.session);
        break;
      }
      case 'started': finishModel(false); if (state.chat.session !== e.session) resetExtensions(); clearPendingCalls(); goalGeneration = null; goalObserved = false; turnId = null; retryPrompt.started(e.session); state.chat.adoptTerminal = !state.chat.session; state.chat.session = e.session; state.chat.spent = null; state.chat.context = null; state.chat.modelRequest = null; renderSettings(); renderPicker(); refreshModelSelection(e.session); break;
      // Joined a turn this page did not start. Said out loud either way: a
      // page that quietly starts streaming looks like it is answering
      // something you did not ask, and one that says nothing after asking
      // cannot be told from a daemon that did not hear.
      case 'attached':
        finishModel(false);
        if (state.chat.session !== e.session) resetExtensions();
        if (state.chat.session !== e.session) clearPendingCalls();
        goalGeneration = null;
        goalObserved = false;
        turnId = null;
        if (state.chat.session !== e.session) {
          state.chat.context = null; state.chat.modelRequest = null;
          state.chat.spent = null;
          renderSettings();
        }
        state.chat.session = e.session;
        refreshModelSelection(e.session);
        renderPicker();
        if (e.running) { say('stat', '[joined a turn already running here]'); working(); }
        break;
      case 'goal': goalGeneration = e.generation; goalObserved = true; break;
      case 'turn':
        if (turnId !== e.id) finishModel(false);
        turnId = e.id;
        if (e.prompt_id) retryPrompt.admitted(e.prompt_id, state.chat.session);
        break;
      case 'stop_applied':
        retryStop.settled(e.id);
        renderStopRetry();
        break;
      case 'follow_up':
        finishModel();
        turnId = null;
        say('stat', `Starting follow-up ${e.id}`); callStatus = null;
        state.chat.spent = null; state.chat.context = null; state.chat.modelRequest = null;
        working(); renderSettings(); break;
      case 'text': saidByModel(e.text); break;
      case 'reasoning': reasoning(e.text); break;
      case 'activity': {
        const a = e.state;
        const phase = activityPhase(a);
        const text = `${a.session}: ${phase}${a.operation ? ` · ${a.operation}` : ''}; no observed progress for ${a.idle_secs}s (notice after ${a.threshold_secs}s)`;
        if (phase==='finished'&&!a.stalled) block('stat',disclosure('Finished',text));
        else say(a.stalled ? 'err' : 'stat', text);
        const notice = `${a.session}:${a.generation}:${a.last_progress_at}:${a.notifications}`;
        if (a.stalled && a.owner_live && state.chat.activityNotice !== notice) {
          state.chat.activityNotice = notice;
          notify('rook: no recent progress', text);
        }
        break;
      }
      // A sub-agent working, which is not the model thinking.
      case 'agent':
        if (e.extension_ui) { extensionUi(e.extension_ui); break; }
        if (e.admission) { retryPrompt.saved(e.admission); renderPromptRetry(); }
        if (e.receipt) receiptNotice(e.receipt, e.text); else say('agent', e.text);
        break;
      // `doing` says which file, which command; a daemon older than the
      // field sends nothing and the name is what it always said.
      case 'tool': toolStarted(e); break;
      // A call taking a while, saying whether anything is happening in it. On
      // the same line each time, because it is a state and not a log: a call
      // that runs for ten minutes would otherwise leave a hundred and twenty
      // lines saying the same thing in different numbers.
      case 'tool_working': stillGoing(`  ${e.name}: ${e.said}`); break;
      case 'tool_done': toolFinished(e); break;
      case 'model_request': state.chat.modelRequest = e; renderSettings(); break;
      case 'settings': state.chat.settings = e; renderSettings(); refreshModelSelection(state.chat.session); break;
      case 'spent': state.chat.spent = e; renderSettings(); break;
      case 'context': state.chat.context = e; renderSettings(); break;
      case 'remembered': say('stat', `remembered: ${e.text}`); break;
      case 'forgot': say('stat', `forgot: ${e.text}`); break;
      case 'failed':
        if (retryPrompt.sending() && e.message?.includes('selected model route or credential source changed')) {
          setRouteBlocked(retryPrompt.candidate());
        }
        retryPrompt.disconnected(); say('err', e.message); done(); break;
      case 'error': say('err', e.message); break;
      case 'cancelled': retryPrompt.disconnected(); say('stat', '[stopped]'); done(); break;
      case 'interjected':
        if (e.receipt) receiptNotice(e.receipt, e.text);
        else { say('you', `› ${e.text}`); say('stat', '(the turn will see this at its next step)'); }
        break;
      case 'approval': askApproval(e); break;
      case 'ask': askUser(e); break;
      case 'secret_request': askSecret(e.prompt); break;
      // Which step of the budget it is on, where the button already says it
      // is busy: `…` says something is happening and not how much room is
      // left, and a turn at 190 of 200 is about to stop mid-task.
      case 'step': {
        const send = $('#send');
        if (send && state.chat.busy) send.textContent = `${e.at}/${e.of}`;
        break;
      }
      case 'done': {
        if (e.stopped === 'already_admitted') { retryPrompt.settled(); done(); break; }
        retryPrompt.completed(state.chat.session);
        if (typeof e.reply === 'string') saidByModel(e.reply, true);
        finishModel();
        // A turn that ran out of steps and one that finished read the same
        // without this, and they are not the same thing to whoever asked.
        if (e.stopped && e.stopped !== 'end_turn' && e.stopped !== 'stop') {
          say('stat', e.stopped === 'max_steps'
            ? 'stopped at the step limit — raise [agent] max_steps or narrow the task'
            : e.stopped === 'subrecipe_cost_unknown'
              ? 'stopped: a delegated task has unverified model usage or cost; inspect its saved session before continuing'
              : e.stopped === 'work_deferred'
                ? 'Checkpoint saved; waiting for automatic continuation. Pause or cancel prevents it; /continue resumes early.'
              : e.stopped === 'work_queued'
                ? 'Goal queued; waiting for an available executor.'
              : `the turn ended as "${e.stopped}" rather than finishing`);
        }
        // What it wrote, before what it cost: a turn that says it did the work
        // and one that did it read the same from the outside.
        block('stat',turnDetails(e));
        // Sorted by what they are: a decision is settled, an open question is
        // waiting for whoever reads this — and is worth a notification.
        for (const d of e.decisions || []) block('decided', el('span', { class: 'tag' }, 'decided'), ' ', d);
        for (const q of e.open_questions || []) {
          const label=checkSummary(q);
          if(label)block('open',disclosure(label,q));
          else block('open', el('span', { class: 'tag' }, 'open question'), ' ', q);
        }
        if ((e.open_questions || []).length) notify('rook: an open question', checkSummary(e.open_questions[0]) || e.open_questions[0]);
        done();
        break;
      }
      default: break;
    }
  };
  // A turn belongs to the daemon, so one may be running in this session that
  // this page has never seen — after a reload, or after the tab was closed and
  // opened again. Asking is how it finds out; before the turn outlived the
  // socket there was nothing to ask about.
  socket.addEventListener('open', () => {
    if(socket===connection){state.chat.connected=true;recovery?.opened();connectionChanged({kind:'ready'});}
    const reconnect = $('#reconnect-chat');
    if (socket === connection && reconnect) reconnect.hidden = true;
    if (socket === connection && state.chat.session) connection.send(JSON.stringify({ type: 'attach', session: state.chat.session }));
  }, { once: true });
  socket.onclose = () => {
    if (socket === connection) {
      clearPrivateInputs();
      state.chat.connected=false;
      retryPrompt.disconnected();
      done(true);
      connectionChanged({kind:'offline'});recovery?.closed();
      const reconnect = $('#reconnect-chat');
      if (reconnect) reconnect.hidden = false;
    }
  };
  return socket;
}

function showRecovery() {
  openRecovery((session,plan)=>{
    if (state.chat.session!==session || state.chat.busy || state.chat.connection==='project' ||
        retryPrompt.candidate() || retryStop.candidate() || pendingSubmission() || submissionError())
      throw Error('Resolve pending requests and reconnect before continuing.');
    if (!plan) return;
    const steps=plan.map(({op,action})=>'#'+Number(op.call_seq)+' '+action).join(', ');
    const text='Continue the original task after interruption. Recovery plan ('+steps+'). '+
      'Check current state first. Reuse verified results. For recheck, repeat only missing read-only work, using read_only=true for delegation. '+
      'Never replay previous writes or commands with uncertain effects. Ask before any possible duplicate side effect. Answer in the original language.';
    const message={type:'prompt',session,text,id:crypto.randomUUID(),options:{attachments:[]}};
    if (!retryPrompt.remember(message)) say('stat','Keep this tab open to retry recovery.');
    send(message);
    say('you','› '+text);
    working();
  }, async view=>{
    if (!await pickSessionModel(view.selected,false,null,view))
      throw Error(state.chat.modelPickNotice || 'Refresh and check the selected model.');
  });
}

function send(message) {
  const s = connect();
  const deliver = () => s.send(JSON.stringify(message));
  if (s.readyState === 1) deliver(); else s.addEventListener('open', deliver, { once: true });
}

export function stop() {
  if (!state.chat.busy) return;
  if (!goalObserved) {
    say('err', 'Wait for the current goal identity before stopping this turn');
    return;
  }
  if (goalGeneration === null) {
    if (!turnId) { say('err', 'Wait for the current turn identity before stopping it'); return; }
    try {
      const { frame, persisted } = retryStop.remember(state.chat.session, null, turnId);
      say('stat', `Stop ID ${frame.id} for ordinary turn ${turnId}${persisted ? '' : '; browser storage unavailable, keep this ID'}`);
      renderStopRetry();
      send(frame);
    } catch (error) { say('err', String(error)); }
    return;
  }
  try {
    const { frame, persisted } = retryStop.remember(state.chat.session, goalGeneration);
    const note = goalGeneration
      ? `Stop ID ${frame.id}; retry with rook task pause ${state.chat.session} --control-id ${frame.id} --generation ${goalGeneration}`
      : `Stop ID ${frame.id} for session ${state.chat.session}`;
    say('stat', persisted ? note : `${note}; browser storage unavailable, keep this ID`);
    renderStopRetry();
    send(frame);
  } catch (error) { say('err', String(error)); }
}

export async function retrySavedStop() {
  const saved = retryStop.candidate();
  if (!saved) { say('err', retryStop.error() || 'No saved Stop to retry'); return; }
  if (state.chat.session !== saved.session) {
    say('err', `Open session ${saved.session} before retrying its Stop`);
    return;
  }
  if (saved.turn) {
    try {
      send(retryStop.retry());
      say('stat', `Retried Stop ${saved.id} for ordinary turn ${saved.turn}; awaiting daemon acknowledgement`);
    } catch (error) { say('err', `Saved Stop ${saved.id} still needs inspection: ${error}`); }
    return;
  }
  const path = `/api/work/${encodeURIComponent(saved.session)}`;
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 30000);
  try {
    const current = await api(path, undefined, controller.signal);
    if (current.generation !== saved.generation) throw new Error('The saved Stop belongs to an earlier goal generation');
    const outcome = await api(`${path}/control`,
      { id: saved.id, generation: saved.generation, action: 'pause' }, controller.signal);
    if (outcome.id !== saved.id || outcome.generation !== saved.generation ||
        typeof outcome.already_applied !== 'boolean' || typeof outcome.run?.status !== 'string') {
      throw new Error('Stop control acknowledgement is incomplete');
    }
    retryStop.settled(saved.id);
    renderStopRetry();
    say('stat', outcome.already_applied
      ? `Stop ${saved.id} was already applied; current goal: ${outcome.run.status}`
      : `Stop ${saved.id} applied; current goal: ${outcome.run.status}`);
  } catch (error) { say('err', `Saved Stop ${saved.id} still needs inspection: ${error?.error || error?.message || error}`); }
  finally { clearTimeout(timeout); }
}

function waitingOn(what) {
  state.chat.waiting = true;
  setTitle();
  notify(`rook needs you: ${what}`, 'the turn is waiting for an answer');
}
function answered() {
  state.chat.waiting = false;
  setTitle();
}

// A recovered request with the same id is the same form. Keep partially typed
// answers and selected choices while replacing the surrounding live transcript.
function inputShape(value) {
  return jsonWithin(value, 65536) ? JSON.stringify(value) : null;
}

function reuseInput(kind, id, shape) {
  const key = `${kind}:${id}`, out = chatOut();
  if (!out) return false;
  const existing = [...out.querySelectorAll('[data-input-key]')]
    .find(node => node.dataset.inputKey === key);
  const kept = existing || retainedInputs.get(key);
  if (!kept) return false;
  if (shape === null || (shape && kept.dataset.inputShape !== shape)) {
    kept.replaceWith(el('div', { class: 'stat' }, 'request changed; previous draft discarded'));
    retainedInputs.delete(key);
    return false;
  }
  retainedInputs.delete(key);
  if (!existing) out.append(kept);
  for (const control of kept.querySelectorAll('input, button')) control.disabled = false;
  state.chat.waiting = true;
  setTitle();
  return true;
}

function askApproval(request) {
  finishModel();
  const shape = inputShape(request);
  if (reuseInput('approval', request.id, shape)) return;
  waitingOn(`${request.tool} wants to ${request.action}`);
  const decide = (decision) => {
    send({ type: 'approval', id: request.id, decision });
    box.replaceWith(el('div', { class: 'stat' }, `approval: ${decision}`));
    answered();
  };
  // The family is named on the button rather than called "this kind": what it
  // allows is the difference between answering once and answering all
  // afternoon, and nobody presses a button for a category with no visible edge.
  const kinds = (request.kind || []).map((k) => `\`${k}\``).join(', ');
  const box = block('approve',
    el('span', {}, `${request.tool} wants to ${request.action}`),
    ...(request.preview ? [el('pre', { class: 'preview' }, request.preview)] : []),
    el('button', { onclick: () => decide('once') }, 'Allow once'),
    el('button', { onclick: () => decide('for_run') }, 'Always this one'),
    ...(kinds ? [el('button', { onclick: () => decide('kind_for_run') }, `Every ${kinds}`)] : []),
    el('button', { onclick: () => decide('deny') }, 'Deny'));
  if (box) { box.dataset.inputKey = `approval:${request.id}`; box.dataset.inputShape = shape || ''; }
}

// One form for every question in the call: the agent asked them together
// because they are independent, and a chain of dialogs would undo that.
// This form is never a composer draft or ordinary Answers message. Discard
// private edits on reconnect/turn end instead of retaining them with questions.
function clearPrivateInputs() {
  for (const form of document.querySelectorAll('.private-input-form')) {
    for (const field of form.querySelectorAll('input')) field.value = '';
    retainedInputs.delete(form.dataset.inputKey);
    form.replaceWith(el('div', { class: 'stat' }, 'private input closed'));
  }
}

function askSecret(prompt) {
  finishModel();
  if (reuseInput('question', prompt.id, inputShape(prompt))) return;
  waitingOn(`private value for ${prompt.name}`);
  const password = el('input', { type: 'password', autocomplete: 'off', maxlength: '8192',
    'aria-label': `Private value for ${prompt.name}` });
  const status = el('div', { class: 'stat' });
  let submitting = false;
  const submit = async (choice) => {
    if (submitting) return;
    const value = password.value;
    if (choice === 'saved' && (!value || new TextEncoder().encode(value).length > 8192)) {
      status.textContent = 'Enter a value of at most 8192 bytes, or skip.';
      return;
    }
    submitting = true;
    password.value = '';
    for (const control of form.querySelectorAll('input, button')) control.disabled = true;
    try {
      const response = await fetch(`/api/sessions/${encodeURIComponent(prompt.session)}/private-input/${encodeURIComponent(prompt.id)}`, {
        method: 'POST', redirect: 'error', credentials: 'same-origin',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(choice === 'saved' ? { status: choice, value } : { status: choice }),
      });
      if (!response.ok) throw new Error('private response not confirmed');
      const result = await response.json();
      if (!['saved', 'declined', 'skipped', 'expired', 'cancelled', 'unavailable', 'busy', 'failed'].includes(result.status)) {
        throw new Error('invalid private status');
      }
      form.replaceWith(el('div', { class: 'stat' }, `private request: ${result.status}`));
      answered();
    } catch (_) {
      // Never display an HTTP error body alongside a private payload.
      status.textContent = 'Response not confirmed. Inspect request status before trying again.';
      submitting = false;
      for (const control of form.querySelectorAll('input, button')) control.disabled = false;
    }
  };
  const form = el('form', { class: 'private-input-form', autocomplete: 'off', onsubmit: (e) => {
    e.preventDefault(); submit('saved');
  } }, el('p', {}, `Private credential: ${prompt.name}`), el('p', {}, prompt.reason), password,
    el('button', { type: 'submit' }, 'Save privately'),
    el('button', { type: 'button', onclick: () => submit('declined') }, 'Decline'),
    el('button', { type: 'button', onclick: () => submit('skipped') }, 'Skip'), status);
  form.dataset.inputKey = `question:${prompt.id}`;
  form.dataset.inputShape = inputShape(prompt) || '';
  const out = chatOut();
  if (out) { out.append(form); out.scrollTop = out.scrollHeight; }
}

function questionText(text) {
  const paragraph = el('p', {});
  // A link is still a user action. Server-authored markup is always plain text.
  let start = 0;
  for (const match of text.matchAll(/https:\/\/[^\s<>"']+/g)) {
    paragraph.append(document.createTextNode(text.slice(start, match.index)));
    try {
      const url = new URL(match[0]);
      paragraph.append(url.protocol === 'https:' && !url.username && !url.password
        ? el('a', { href: url.href, target: '_blank', rel: 'noopener noreferrer', referrerpolicy: 'no-referrer' }, match[0])
        : document.createTextNode(match[0]));
    } catch { paragraph.append(document.createTextNode(match[0])); }
    start = match.index + match[0].length;
  }
  paragraph.append(document.createTextNode(text.slice(start)));
  return paragraph;
}

function askUser(request) {
  finishModel();
  const shape = inputShape(request.questions);
  if (reuseInput('question', request.id, shape)) return;
  waitingOn(request.questions[0] ? request.questions[0].question : 'a question');
  const fields = request.questions.map((q, i) => {
    const name = `q${request.id}_${i}`;
    const rows = q.choices.map((choice) => el('label', {},
      el('input', { type: q.multi ? 'checkbox' : 'radio', name, value: choice }), ` ${choice}`));
    // Always a free-text row: the answer worth having is often not on the list.
    const other = el('input', { type: 'text', name: `${name}_other`,
      placeholder: q.choices.length ? 'or type your own answer' : 'your answer' });
    return el('fieldset', {}, questionText(q.question), ...rows, other);
  });
  const submit = (answers) => {
    send({ type: 'answers', id: request.id, answers });
    form.replaceWith(el('div', { class: 'stat' },
      answers.map((a) => `answered: ${a.join(', ') || '(skipped)'}`).join('\n')));
    answered();
  };
  const typed = (q, i) => {
    const name = `q${request.id}_${i}`;
    // A typed answer wins: someone who wrote past the options meant to.
    const own = form.querySelector(`[name="${name}_other"]`).value.trim();
    return own ? [own] : [...form.querySelectorAll(`[name="${name}"]:checked`)].map((n) => n.value);
  };
  const form = el('form', { class: 'ask-form', onsubmit: (e) => {
      e.preventDefault();
      submit(request.questions.map(typed));
    } },
    ...fields,
    el('button', { type: 'submit' }, 'Answer'),
    el('button', { type: 'button', onclick: () => submit(request.questions.map(() => [])) }, 'Skip'));
  form.dataset.inputKey = `question:${request.id}`;
  form.dataset.inputShape = shape || '';
  const out = chatOut();
  if (out) { out.append(form); out.scrollTop = out.scrollHeight; }
}

// The selects are built from the lists the server sent, so a stance added to
// the engine appears here without the page knowing its name.
let modelViewRequest = 0;
async function refreshModelSelection(session) {
  if (!session) return;
  const request = ++modelViewRequest;
  try {
    const view = await api(`/api/sessions/${encodeURIComponent(session)}/model-selection`);
    if (request !== modelViewRequest || state.chat.session !== session || !state.chat.settings) return;
    if (view.selected) {
      state.chat.settings.model = view.selected;
      if(view.selected_effort) state.chat.settings.effort = view.selected_effort;
      state.chat.modelPickNotice = `Selected: ${view.selected}${view.selected_effort ? ` / ${view.selected_effort}` : ''} · revision ${view.revision}${view.pending ? ' · queued for next turn' : ''}${view.last_effective ? ` · last turn boundary: ${view.last_effective}${view.last_effective_effort ? ` / ${view.last_effective_effort}` : ''}` : ''}`;
      renderSettings();
    }
  } catch { /* Older daemons have no durable model-selection endpoint. */ }
}
let pendingModelPick = null;
async function pickSessionModel(model, retry = false, effort = null, expected = null) {
  const session = state.chat.session;
  if (!session) { send({ type: 'setting', name: 'model', value: model }); if(effort) send({type:'setting',name:'effort',value:effort}); return true; }
  try {
    if (!retry) {
      if (pendingModelPick) throw new Error('Retry or discard the previous model selection first.');
      const view = expected ?? await api(`/api/sessions/${encodeURIComponent(session)}/model-selection`);
      if (state.chat.session !== session) return false;
      pendingModelPick = { session, request: { id: crypto.randomUUID(), expected_revision: view.revision, model, ...(effort ? {effort} : {}) } };
    }
    const pick = pendingModelPick;
    if (!pick || pick.session !== session) throw new Error('Return to the original session to retry its model selection.');
    const receipt = await api(`/api/sessions/${encodeURIComponent(session)}/model-selection`, pick.request);
    if (pendingModelPick !== pick) return false;
    pendingModelPick = null;
    if (session !== state.chat.session) return true;
    if (routeBlocked?.session === session) setRouteBlocked(null);
    renderPromptRetry();
    state.chat.settings.model = receipt.model;
    if(receipt.effort) state.chat.settings.effort = receipt.effort;
    state.chat.modelPickNotice = `${receipt.model}${receipt.effort ? ` / ${receipt.effort}` : ''} saved as revision ${receipt.revision}; applies at the next turn boundary.`;
    renderSettings(); return true;
  } catch (error) {
    if (session !== state.chat.session) return false;
    state.chat.modelPickNotice = `Model selection not confirmed: ${error.error || error.message || error}`;
  }
  renderSettings(); return false;
}
function renderSettings() {
  chatChanged();
  const bar = $('#settings');
  const s = state.chat.settings;
  if (!bar || !s) return;
  const pick = (name, values, selected) => el('label', {},
    name+' ',
    el('select', { title:name==='effort'?'Requested effort':name, onchange: (e) => name === 'model' ? pickSessionModel(e.target.value) : name === 'effort' && state.chat.session ? pickSessionModel(s.model, false, e.target.value) : send({ type: 'setting', name, value: e.target.value }) },
      values.map(v => el('option', { value: v, selected: v === selected }, v))));
  const {spent,context,modelRequest,modelPickNotice:notice}=state.chat;
  const selected=notice?.startsWith('Selected:');
  const metrics=$('#request-info');
  const summary=$('#request-summary');
  if(metrics && summary){
    const percent=context?.size>0 ? Math.round(context.used/context.size*100) : null;
    summary.textContent=percent===null?'Usage':'Context '+percent+'%';
    summary.hidden=!(selected||context||modelRequest||spent);
    metrics.replaceChildren(...[
      selected && el('div',{},notice),
      modelRequest && el('div',{'data-testid':'model-request'},
        `Last request (${modelRequest.model}): requested ${modelRequest.requested_effort}; ${modelRequest.effort}`),
      context && el('div',{},`Context: ${context.used} / ${context.size} tokens`),
      spent && el('div',{},`${spent.input_tokens} in / ${spent.output_tokens} out`+
        (spent.cached_tokens ? ` (${spent.cached_tokens} cached)` : '')),
    ].filter(Boolean));
  }
  const controls = [
    selected && notice.includes('queued for next turn') ? el('span',{class:'sub'},'Queued for next turn') : null,
    notice && !selected ? el('span', { class: 'sub', 'aria-live': 'polite' }, state.chat.modelPickNotice) : null,
    pendingModelPick ? el('button', { onclick: () => pickSessionModel(pendingModelPick.request.model, true) }, 'Retry model selection') : null,
    pendingModelPick ? el('button', { onclick: () => { pendingModelPick = null; state.chat.modelPickNotice = 'Local retry discarded; inspect the saved selection before choosing again.'; renderSettings(); } }, 'Discard retry') : null,
    pick('stance', s.stances && s.stances.length ? s.stances : [s.mode], s.mode),
    pick('effort', s.efforts && s.efforts.length ? s.efforts : [s.effort], s.effort),
    // Only where there is a choice. A daemon with nothing under `[models]`
    // sends an empty list, and so does one older than the field — a select with
    // one option in it is a control that does nothing.
    //
    // The one in use goes in front where it is not among them, which is the
    // ordinary case for a configuration still written as `provider/model`: a
    // select that does not contain its own current value shows the wrong answer
    // and changes it on the first click.
    (() => {
      const named = s.models || [];
      const all = named.includes(s.model) ? named : [s.model, ...named];
      return all.length > 1 ? pick('model', all, s.model) : s.model ? el('span',{class:'single-model'},s.model) : null;
    })(),
  ];
  bar.replaceChildren(...controls.filter(node => node !== null));
}

// Which session the next prompt goes to: a new one, or any of the recent
// ones, whose transcript is read back into the stream when chosen.
function receiveQueueDraft() {
  const text = takeRestored(state.chat.session);
  if (text === null) return;
  const input = $('#chat-input');
  const draft = input?.value ?? state.chat.draft ?? '';
  state.chat.draft = draft + (draft ? '\n\n' : '') + text;
  if (input) { input.value = state.chat.draft; input.focus(); }
}

function rememberRenamedBranch(updated) {
  const saved = state.chat.sessions.find(session => session.id === updated.id);
  if (saved) saved.title = updated.title;
  else state.chat.sessions.unshift({ id: updated.id, title: updated.title, updated_at: Math.floor(Date.now() / 1000) });
  renderPicker();
}

function renderPicker() {
  chatChanged();
  receiveQueueDraft();
  const background = $('#background-controls');
  if (background && background.dataset.session !== (state.chat.session || '')) {
    background.dataset.session = state.chat.session || '';
    background.querySelector('section')?.remove();
    if (background.open) background.append(backgroundPanel(state.chat.session));
  }
  const branches = $('#branch-controls');
  if (branches && branches.dataset.session !== (state.chat.session || '')) {
    branches.dataset.session = state.chat.session || '';
    branches.querySelector('section')?.remove();
    if (branches.open) branches.append(branchPanel(state.chat.session, continueIn, quoteIntoDraft, branchFromEvent, rememberRenamedBranch));
  }
  const queue = $('#queue-controls');
  if (queue && queue.dataset.session !== (state.chat.session || '')) {
    queue.dataset.session = state.chat.session || '';
    queue.querySelector('section')?.remove();
    if (queue.open) queue.append(queuePanel(state.chat.session, receiveQueueDraft, receiveQueueReceipt));
  }
  const mcp = $('#mcp-controls');
  if (mcp && mcp.dataset.session !== (state.chat.session || '')) {
    mcp.dataset.session = state.chat.session || '';
    mcp.querySelector('section')?.remove();
    mcp.querySelectorAll(':scope > details').forEach(node=>node.remove());
    if (mcp.open) { mcp.append(mcpPanel(state.chat.session)); if(state.chat.session) mcp.append(appsPanel(state.chat.session,text=>{const input=$("#chat-input");if(input){input.value=input.value?input.value+"\n\n"+text:text;input.dispatchEvent(new Event("input"));}})); }
  }
  const box = $('#picker');
  if (!box) return;
  const current = state.chat.session;
  const options = [el('option', { value: '', selected: !current }, 'new session')];
  for (const s of state.chat.sessions) {
    options.push(el('option', { value: s.id, selected: String(s.id) === String(current) },
      `${s.tree?.prefix || ''}${s.title || '(untitled)'} · ${ago(s.updated_at)}`));
  }
  if (current && !state.chat.sessions.some(s => String(s.id) === String(current))) {
    options.push(el('option', { value: current, selected: true }, `session ${current}`));
  }
  box.replaceChildren(el('label', {}, 'session ',
    el('select', { onchange: (e) => continueIn(e.target.value || null) }, options)));
}

// Read back what the session already holds, so a resumed conversation is
// seen and not only continued.
export async function resume(session) {
  if (state.chat.busy) return;
  finishModel(false);
  state.chat.session = session;
  void refreshRecovery();
  resetExtensions();
  const out = chatOut();
  if (out) out.replaceChildren();
  const load = historyLoad;
  const ownsHistory = () => load === historyLoad && state.chat.session === session &&
    !state.chat.busy && chatOut() === out;
  renderPicker();
  if (!session) return;
  await restoreExtensions(session);
  if (!ownsHistory()) return;
  if(!out)return;
  if(scrollFollow?.viewport===out)return historyMarker(out,session,false);
  try{
    const page=await readConversation(session,ownsHistory);
    if(page&&ownsHistory())out.append(...page.items.map(e=>historyRow(session,e)).filter(Boolean));
  }catch(error){if(ownsHistory())say('err',error.error||String(error));}
}

// What follows the last `@` of the word the caret is in, or null when no file
// is being named.
//
// The word rather than the whole line, because a prompt is a sentence and `@`
// belongs to one file in it; behind the caret rather than the whole value, so
// going back to fix an earlier mention offers that one. A second `@` in the
// word means an address, which is not a mention.
function naming(input) {
  const before = input.value.slice(0, input.selectionStart ?? input.value.length);
  const word = before.split(/\s/).pop();
  if (!word.startsWith('@')) return null;
  const fragment = word.slice(1);
  return fragment.includes('@') ? null : fragment;
}

// Put `path` where the mention being typed is, and a space after it: the name
// is finished and the sentence goes on.
function name(input, path) {
  const at = input.selectionStart ?? input.value.length;
  const fragment = naming(input);
  if (fragment === null) return;
  const start = at - fragment.length - 1;
  // A space after it, so the sentence goes on — unless there is already one,
  // which is what completing a mention in the middle of a line runs into.
  const rest = input.value.slice(at);
  const gap = rest.startsWith(' ') ? '' : ' ';
  input.value = `${input.value.slice(0, start)}@${path}${gap}${rest}`;
  const caret = start + path.length + 1 + gap.length;
  state.chat.draft = input.value;
  input.setSelectionRange(caret, caret);
  input.focus();
}

// Ranked by the daemon, because a browser cannot walk a filesystem and a second
// ranking written here is a second answer to one question. A newer keystroke
// wins: the answer to `@ser` is worthless once `@serv` has been asked.
let asked = 0;
async function offer(input, row) {
  const fragment = naming(input);
  if (fragment === null) {
    row.replaceChildren();
    return;
  }
  const mine = ++asked;
  let found = [];
  try {
    found = await api(`/api/files?fragment=${encodeURIComponent(fragment)}${state.chat.workspace?`&workspace=${encodeURIComponent(state.chat.workspace)}`:''}`);
  } catch {
    found = [];
  }
  if (mine !== asked) return;
  row.replaceChildren(...found.map((path, at) => el('button', {
    type: 'button',
    class: at === 0 ? 'chip picked' : 'chip',
    onclick: () => { name(input, path); row.replaceChildren(); },
  }, path)));
}

export async function renderChat() {
  const generation=++viewGeneration;
  try { state.chat.sessions = (await api('/api/sessions?tree=true')).items.slice(0, 80); } catch { state.chat.sessions = []; }
  if(generation!==viewGeneration||state.tab!=='chat')return;
  if(state.chat.session){
    let selected=state.chat.sessions.find(item=>item.id===state.chat.session);
    if(!selected){try{selected=await api(`/api/sessions/${encodeURIComponent(state.chat.session)}`);}catch{/* History will show an unavailable session. */}}
    if(generation!==viewGeneration||state.tab!=='chat')return;
    if(selected?.workspace)state.chat.workspace=selected.workspace;
  }
  const stream = el('div', { class: 'stream', id: 'stream', role:'log', 'aria-label':'Conversation', 'aria-live':'off', tabindex:'0' });
  const copyAnswer = async (summary = false) => {
    const session = state.chat.session;
    if (!session) { say('stat', 'Open a saved session first.'); return; }
    try {
      const answer = await api(`/api/sessions/${encodeURIComponent(session)}/last-answer?summary=${summary}`);
      if (session !== state.chat.session) return;
      try {
        if (!navigator.clipboard?.writeText) throw new Error('Clipboard unavailable');
        await navigator.clipboard.writeText(answer.text);
      } catch {
        const text = el('textarea', {rows:8, readOnly:true, 'aria-label':'Saved answer to copy manually'}, answer.text);
        const fallback = el('div', {class:'card'}, el('p', {}, `Clipboard unavailable. Select this saved text (#${answer.seq}) to copy manually.`), text,
          el('button', {onclick:()=>fallback.remove()}, 'Close'));
        stream.append(fallback); text.focus(); text.select(); return;
      }
      say('stat', `Copied saved ${summary ? 'summary' : 'answer'} #${answer.seq}${answer.truncated ? ' (bounded excerpt)' : ''}.`);
    } catch(error) { say('stat', error.error || error.message || String(error)); }
  };

  const drainStatus = el('pre', {role:'status'}, 'Load status to inspect daemon admission.');
  let drainId = null;
  const drainAction = async (action) => {
    try {
      const view = await api('/api/daemon/drain', action || undefined);
      drainId = view.id; drainStatus.textContent = JSON.stringify(view, null, 2);
    } catch(error) { drainStatus.textContent = error.error || error.message || String(error); }
  };
  const drain = el('details', {}, el('summary', {}, 'Drain before updating daemon'),
    el('p', {}, 'Wait up to 300 seconds for current work. Pending questions and Stop remain available. Timeout never forces a restart.'),
    el('div', {class:'row'},
      el('button', {onclick:()=>drainAction()}, 'Refresh status'),
      el('button', {onclick:()=>drainAction({action:'start', id:crypto.randomUUID(), timeout_secs:300, restart:false})}, 'Drain'),
      el('button', {onclick:()=>drainAction({action:'start', id:crypto.randomUUID(), timeout_secs:300, restart:true})}, 'Drain and restart'),
      el('button', {onclick:()=>{if(drainId)drainAction({action:'cancel', id:drainId});}}, 'Cancel observed drain')), drainStatus);
  const input = el('textarea', { id: 'chat-input' , rows: 2, 'aria-label': 'Prompt', placeholder: 'Ask Rook to build, fix, or explain something…', autofocus: true }, state.chat.draft || '');
  const sendButton = el('button', { id: 'send', type: 'submit', title:'Enter to send · Shift Enter for a new line' }, 'Send');
  const followupButton = el('button', { type: 'submit', value: 'follow_up', title: 'Start a separate turn after this turn or goal finishes' }, 'Queue follow-up');
  const retryButton = el('button', { id: 'retry-prompt', type: 'button', hidden: true,
    title: 'Resend the exact previous prompt and caller ID after uncertain delivery',
    onclick: async () => {
      const pending = retryPrompt.candidate();
      if (!pending || state.chat.busy || confirmingRoute) return;
      if (pending === routeBlocked) {
        const session = pending.session;
        if (!session || session !== state.chat.session) {
          say('err', 'Open the original session to confirm its model.');
          return;
        }
        confirmingRoute = true;
        renderPromptRetry();
        const current = () => retryPrompt.candidate() === pending && session === state.chat.session && !state.chat.busy && retryButton.isConnected;
        try {
          const view = await api(`/api/sessions/${encodeURIComponent(session)}/model-selection`);
          if (!current()) return;
          if (!view.selected || pendingModelPick) {
            say('err', 'Resolve the session model selection before retrying.');
            return;
          }
          if (!confirm(`The route or credential source for “${view.selected}” changed. Check its connection in Settings before proceeding.\n\nTrust the current connection and resend the saved prompt with session context?`)) return;
          if (!await pickSessionModel(view.selected, false, null, view) || !current()) return;
        } catch (error) {
          say('err', error.error || error.message || String(error));
          return;
        } finally {
          confirmingRoute = false;
          renderPromptRetry();
        }
      }
      const frame = retryPrompt.retry();
      if (!frame) return;
      send(frame);
      say('stat', 'Retrying the saved prompt with its original ID and options');
      working();
    } }, 'Retry saved prompt');
  const discardButton = el('button', { id: 'discard-prompt', type: 'button', hidden: true,
    onclick: () => { retryPrompt.discard(); renderPromptRetry(); } }, 'Discard saved prompt');
  const retryStopButton = el('button', { id: 'retry-stop', type: 'button', hidden: true,
    title: 'Retry the saved Stop with its original caller ID and goal generation',
    onclick: retrySavedStop }, 'Retry saved Stop');
  const discardStopButton = el('button', { id: 'discard-stop', type: 'button', hidden: true,
    onclick: () => { retryStop.discard(); renderStopRetry(); } }, 'Discard saved Stop');
  const stopButton = el('button', { id: 'stop', type: 'button', hidden: true, onclick: stop }, 'Stop');
  const reconnectButton = el('button', { id: 'reconnect-chat', type: 'button', hidden: true,
    onclick: () => recovery ? recovery.retry() : connect() }, 'Reconnect');

  let loadingAttachments = false;
  const attachmentsInput = el('input', { id: 'attachments', type: 'file', multiple: true, 'aria-label': 'Images or UTF-8 context files' });
  const pendingFiles = el('div', { class: 'row', 'aria-label': 'Pending selected files' });
  function showPendingFiles() {
    pendingFiles.replaceChildren();
    if (!retainedDraftFiles.length && !attachmentsInput.files?.length) return;
    pendingFiles.append(el('span', {}, retainedDraftFiles.length
      ? `Pending files: ${retainedDraftFiles.map(file => file.name.slice(0, 120)).join(', ')}`
      : 'Selected files exceed attachment limits; clear or choose fewer files.'),
      el('button', { type: 'button', onclick: () => {
        retainedDraftFiles = []; attachmentsInput.value = ''; showPendingFiles();
      } }, 'Clear selected files'));
  }
  attachmentsInput.addEventListener('change', () => {
    try { retainedDraftFiles = admitDraftFiles(attachmentsInput.files, state.chat.historicalAttachments || []); }
    catch (error) { retainedDraftFiles = []; say('err', String(error)); }
    showPendingFiles();
  });
  showPendingFiles();
  const historicalAttachments = el('div', { class: 'row', 'aria-label': 'Historical attachments' });
  const showHistoricalAttachments = () => {
    const kept = state.chat.historicalAttachments || [];
    historicalAttachments.replaceChildren(...(kept.length ? [
      el('span', {}, `Historical attachments: ${kept.length} (${kept.map(a => a.name.slice(0, 120)).join(', ')})`),
      el('button', { type: 'button', onclick: () => { state.chat.historicalAttachments = []; showHistoricalAttachments(); } }, 'Clear historical attachments'),
    ] : []));
  };
  showHistoricalAttachments();
  const recipePath = el('input', { id: 'recipe-name', 'aria-label': 'Run recipe', placeholder: 'Recipe name or workspace-relative .toml file (optional)' });
  const recipeParameters = el('textarea', { id: 'recipe-parameters', 'aria-label': 'Recipe parameters', placeholder: 'Parameters as JSON, for example {"scope":"src"}', rows: 2 });
  const outputPath = el('input', { id: 'output-file', 'aria-label': 'Final answer file', placeholder: 'Save final answer: workspace-relative path (optional)' });
  const outputSchema = el('textarea', { id: 'output-schema', 'aria-label': 'Output JSON Schema', placeholder: 'JSON Schema (optional)', rows: 3 });
  const repairs = el('input', { id: 'output-repairs', type: 'number', min: 0, max: 3, value: 2, title: 'Format repair attempts' });
  const outputSettings = el('details', {}, el('summary', {}, 'Attachments, recipe and output'),
    el('div', { class: 'row' }, el('label', { for: 'attachments' }, 'Images or text files (up to 4)'), attachmentsInput),
    el('div', { class: 'row' }, recipePath), el('div', { class: 'row' }, recipeParameters),
    el('div', { class: 'row' }, outputPath), el('div', { class: 'row' }, outputSchema),
    el('div', { class: 'row' }, el('label', { for: 'output-repairs' }, 'Repair attempts'), repairs));
  const naming = el('div', { class: 'row', id: 'naming' });
  const presets=presetPanel(input,preset=>{
    return preset.model || preset.effort ? pickSessionModel(preset.model || state.chat.settings.model, false, preset.effort) : true;
  });
  const form = el('form', { class: 'ask', onsubmit: async (event) => {
    event.preventDefault();
    if (input.value.trim() === '/recovery') {
      input.value='';
      input.dispatchEvent(new Event('input'));
      showRecovery();
      return;
    }
    if(state.chat.connection==='project'){connectionChanged({kind:'project'});return;}
    if (loadingAttachments) return;
    let files;
    try { files = admitDraftFiles([...(attachmentsInput.files?.length ? attachmentsInput.files : retainedDraftFiles), ...terminalFiles()],
      state.chat.historicalAttachments || []); }
    catch (error) { say('err', String(error)); return; }
    const text = input.value.trim() || (recipePath.value.trim() ? `Run recipe ${recipePath.value.trim()}` : files.length ? 'Analyse the attachments' : '');
    if (!text) return;
    askToNotify();
    const submittingSession = state.chat.session;
    const wasBusy = state.chat.busy;
    const followUp = event.submitter?.value === 'follow_up';
    let options;
    try {
      const schema = outputSchema.value.trim();
      if (new TextEncoder().encode(schema).length > 65536) throw new Error('Output schema exceeds 64 KiB');
      const retries = Number(repairs.value);
      if (!Number.isInteger(retries) || retries < 0 || retries > 3) throw new Error('Repair attempts must be 0..3');
      let recipe = null;
      if (recipePath.value.trim()) {
        if (new TextEncoder().encode(recipeParameters.value).length > 65536) throw new Error('Recipe parameters exceed 64 KiB');
        const parameters = JSON.parse(recipeParameters.value.trim() || '{}');
        if (!parameters || Array.isArray(parameters) || typeof parameters !== 'object' ||
            Object.values(parameters).some(value => typeof value !== 'string')) throw new Error('Recipe parameters must be a JSON object of strings');
        recipe = { path: recipePath.value.trim(), parameters };
      }
      const kept = state.chat.historicalAttachments || [];
      if (files.length + kept.length > 4) throw new Error('At most 4 attachments per turn');
      if (state.chat.busy && (files.length || kept.length)) throw new Error('Wait for the running turn to finish before attaching files');
      loadingAttachments = true;
      const attachments = [...kept];
      for (const file of files) {
        const isImage = imageFile(file);
        const bytes = await file.arrayBuffer();
        if (isImage) {
          const uri = await new Promise((resolve, reject) => {
            const reader = new FileReader();
            reader.onload = () => resolve(reader.result);
            reader.onerror = () => reject(reader.error);
            reader.readAsDataURL(new Blob([bytes]));
          });
          const extension = file.name.split('.').pop().toLowerCase();
          const mime = file.type.startsWith('image/') ? file.type : `image/${extension === 'jpg' ? 'jpeg' : extension}`;
          attachments.push({ type: 'image', name: file.name, mime_type: mime, data: uri.slice(uri.indexOf(',') + 1) });
        } else {
          attachments.push({ type: 'text', name: file.name, text: new TextDecoder('utf-8', { fatal: true }).decode(bytes) });
        }
      }
      options = { recipe, attachments, output: outputPath.value.trim() || null,
        output_schema: schema ? JSON.parse(schema) : null, schema_retries: retries };
    } catch (error) { say('err', String(error)); return; }
    finally { loadingAttachments = false; }
    if (state.chat.session !== submittingSession || !input.isConnected || state.chat.busy !== wasBusy) {
      say('stat', 'Conversation changed while preparing attachments; the draft was not submitted.');
      return;
    }
    if (followUp || pendingSubmission() || submissionError() || (wasBusy && !text.startsWith('/goal '))) {
      try {
        if (options.attachments.length) throw new Error('Queued corrections cannot include attachments');
        if (followUp && (options.recipe || options.output || options.output_schema)) throw new Error('Follow-ups currently accept text only; clear recipe and output settings first');
        const submission = submitSteering(submittingSession, text, followUp ? 'follow_up' : 'submit');
        $('#queue-controls section')?.refreshSubmission?.();
        const result = await submission;
        receiveQueueReceipt(result.session, result.entry);
        if (state.chat.session === submittingSession && input.isConnected && input.value.trim() === text) {
          input.value = ''; state.chat.draft = '';
        }
      } catch (error) {
        say('err', `${error.error || String(error)} Open Message queue to retry the saved submission.`);
      } finally {
        $('#queue-controls section')?.refreshSubmission?.();
      }
      return;
    }
    if (retryPrompt.candidate()) {
      say('err', 'Resolve the saved prompt first: use Retry saved prompt or Discard saved prompt. Your draft is retained.');
      return;
    }
    const message = { type: 'prompt', session: state.chat.session, text,
      id: crypto.randomUUID(), options };
    if (!jsonWithin(message, 16 * 1024 * 1024)) {
      say('err', 'The prompt and attachments exceed the 16 MiB message limit; the draft was retained.'); return;
    }
    if (!retryPrompt.remember(message)) {
      say('stat', 'Browser storage could not retain this prompt across reloads; keep this tab open to retry it.');
    }
    send(message);
    clearClips();
    input.value = '';
    state.chat.draft = '';
    attachmentsInput.value = '';
    retainedDraftFiles = [];
    showPendingFiles();
    state.chat.historicalAttachments = [];
    showHistoricalAttachments();
    state.chat.branchNotice = '';
    $('#branch-draft-note')?.replaceChildren();
    // While a turn runs this is something to say to it, and the server echoes
    // it back as `interjected` — so the transcript is written there, once, and
    // the working state is left alone.
    if (state.chat.busy) return;
    say('you', `› ${text}`);
    working();
  } }, input,naming,historicalAttachments,pendingFiles,el('div',{id:'terminal-clips'}),
  el('div',{class:'composer-toolbar'},
    el('button',{type:'button',class:'icon-button','aria-label':'Attach images or text files',title:'Attach images or text files',onclick:()=>attachmentsInput.click()},icon('paperclip')),
    ...(window.rookDesktop?.dictate ? [el('button',{id:'dictate',type:'button',class:'icon-button',
      'aria-label':'Диктовка',title:'Диктовка · Whisper Base',onclick:async event=>{
        const button=event.currentTarget;
        const session=state.chat.session, workspace=state.chat.workspace;
        button.disabled=true;
        try{
          const text=await window.rookDesktop.dictate();
          if(!text || !input.isConnected || session!==state.chat.session || workspace!==state.chat.workspace)return;
          const at=input.selectionEnd;
          const before=at && !/\s/.test(input.value[at-1])?' ':'';
          const after=at<input.value.length && !/^[\s.,!?;:]/.test(input.value.slice(at))?' ':'';
          input.setRangeText(before+text+after,at,at,'end');
          input.dispatchEvent(new Event('input',{bubbles:true}));
          input.focus();
        }catch(error){say('stat',error.message);}
        finally{button.disabled=false;}
      }},icon('mic'))] : []),
    el('button',{class:'composer-more',type:'button',popovertarget:'composer-options'},'Options'),
    el('div',{class:'composer-options',id:'composer-options',popover:'auto',onkeydown:e=>{
      if(e.key==='Enter'&&e.target.tagName==='INPUT')e.preventDefault();
    }},outputSettings,presets),
    el('span',{class:'toolbar-spacer'}),followupButton,stopButton,sendButton),
  el('div',{class:'composer-recovery'},retryButton,discardButton,retryStopButton,discardStopButton));
  // Naming a file meant knowing the path and typing it, which in a browser
  // means leaving the page to go and look. The ranking is the daemon's, so the
  // page offers the same list the terminal does.
  const resizeInput=()=>{if(input.style){input.style.height='auto';input.style.height=`${Math.min(210,Math.max(60,input.scrollHeight))}px`;}};
  input.addEventListener('input', () => { state.chat.draft = input.value; offer(input, naming);resizeInput();clearTimeout(draftTimer);draftTimer=setTimeout(saveDraft,300); });
  input.addEventListener('keydown', (e) => {
    const offered = naming.firstElementChild;
    if (e.key === 'Enter' && !e.shiftKey && !e.altKey && !e.isComposing) {
      e.preventDefault();
      form.requestSubmit();
      return;
    }
    if (e.key === 'Tab' && offered) {
      // Tab moves focus by default, which here means leaving the box you are
      // still typing in.
      e.preventDefault();
      name(input, offered.textContent);
      state.chat.draft = input.value;
      naming.replaceChildren();
      return;
    }
    // Escape closes the list first and stops the turn only when there is no
    // list: one key, and the nearer thing goes first.
    if (e.key === 'Escape') {
      if (offered) naming.replaceChildren();
      else stop();
    }
  });

  const history = el('details', {}, el('summary', {}, 'Search, jump and quote history'));
  history.addEventListener('toggle', () => {
    if (!history.open) { history.querySelector('section')?.remove(); return; }
    const session = state.chat.session;
    if (session && !history.querySelector('section')) history.append(historyPanel(session, text => quoteIntoDraft(session, text), undefined, seq => branchFromEvent(session, seq)));
  });
  const mcp = el('details', { id: 'mcp-controls' }, el('summary', {}, 'MCP connections'));
  const background = el('details', { id: 'background-controls' }, el('summary', {}, 'Background work · session family'));
  background.addEventListener('toggle', () => {
    background.querySelector('section')?.remove();
    if (background.open) background.append(backgroundPanel(state.chat.session));
  });
  const branches = el('details', { id: 'branch-controls' }, el('summary', {}, 'Conversation branches'));
  branches.addEventListener('toggle', () => {
    branches.querySelector('section')?.remove();
    if (branches.open) branches.append(branchPanel(state.chat.session, continueIn, quoteIntoDraft, branchFromEvent, rememberRenamedBranch));
  });
  mcp.addEventListener('toggle', () => {
    mcp.querySelector('section')?.remove();
    mcp.querySelectorAll(':scope > details').forEach(node=>node.remove());
    if (mcp.open) { mcp.append(mcpPanel(state.chat.session)); if(state.chat.session) mcp.append(appsPanel(state.chat.session,text=>{const input=$("#chat-input");if(input){input.value=input.value?input.value+"\n\n"+text:text;input.dispatchEvent(new Event("input"));}})); }
  });
  const queue = el('details', { id: 'queue-controls' }, el('summary', {}, 'Message queue'));
  queue.addEventListener('toggle', () => {
    queue.querySelector('section')?.remove();
    if (queue.open) queue.append(queuePanel(state.chat.session, receiveQueueDraft, receiveQueueReceipt));
  });
  const actions=el('details',{},el('summary',{},'Conversation actions'),el('div',{class:'row',id:'picker'}),
    el('div',{class:'row'},el('button',{onclick:()=>copyAnswer(false)},'Copy last answer'),el('button',{onclick:()=>copyAnswer(true)},'Copy internal summary'),
      el('button',{onclick:async()=>{if(!state.chat.session)return;try{const results=await api(`/api/sessions/${encodeURIComponent(state.chat.session)}/delegated-results`);say('stat',JSON.stringify(results,null,2));}catch(error){say('stat',error.error||error.message||String(error));}}},'Delegated results')));
  inspector=workbench([actions,history,branches,background,mcp,queue,drain],quoteIntoDraft);
  nav.inspect=()=>{
    if($('#view').dataset.dock==='maximized'){
      window.rookDesktop?.restoreDock?.();
      inspector?.toggle(true);
    }else inspector?.toggle();
  };
  const welcome=el('div',{class:'chat-welcome'},el('div',{class:'welcome-mark'},icon('rook')),
    el('h2',{},'What are we working on?'),el('p',{},'Start with a message, a file, or a workflow.'),
    el('div',{class:'suggestions'},[
      ['folder','Explore the project','Understand how it fits together','Explore this project and explain its architecture and important entry points.'],
      ['code','Fix a bug','Find the cause, then make a fix','Help me investigate a bug in this project. Start by asking what is going wrong.'],
      ['changes','Review changes','Get another set of eyes','Review the current changes in this project. Explain any problems and suggest focused fixes.'],
    ].map(([symbol,title,description,text])=>el('button',{type:'button',class:'suggestion',onclick:()=>{
      if(input.value.trim())return;input.value=text;input.dispatchEvent(new Event('input'));input.focus();
    }},icon(symbol),el('strong',{},title),el('small',{},description)))));
  const jump=el('button',{class:'jump-latest',type:'button',hidden:true,onclick:()=>scrollFollow?.latest()},icon('down'),' New messages');
  const main=el('section',{class:'chat-main',id:'chat-main','data-empty':String(!state.chat.session&&!state.chat.busy)},welcome,stream,jump,
    el('div',{id:'extension-widget',style:'max-height:20rem;overflow:auto',hidden:true}),
    el('div',{class:'composer-dock'},
      el('button',{id:'review-execution',type:'button',hidden:true,onclick:showRecovery}),
      el('aside',{id:'chat-connection',class:'chat-connection',hidden:true,role:'status','aria-live':'polite'},
        icon('link'),el('div',{class:'connection-copy'},el('strong',{id:'connection-title'}),el('p',{id:'connection-description'})),
        el('div',{class:'connection-actions'},el('button',{id:'connection-project',type:'button',hidden:true,onclick:()=>$('#workspace-location')?.click()},'Choose folder'),reconnectButton)),
      el('div',{class:'composer-card'},
      el('p',{id:'branch-draft-note',class:'sub',role:'status'},state.chat.branchNotice||''),form),
      el('div',{class:'composer-footer'},el('div',{class:'row',id:'settings'}),el('button',{id:'request-summary',type:'button',hidden:true,popovertarget:'request-info',title:'Model and token usage'}),
        el('div',{id:'request-info',popover:'auto','aria-label':'Model and token usage'})),
      el('p',{id:'draft-notice',class:'muted',hidden:true,role:'status'})));
  $('#view').replaceChildren(el('div',{class:'chat-layout'},main,inspector.root));
  renderClips();
  scrollFollow=followViewport(stream,unread=>{jump.hidden=!unread;});
  recovery=connectionRecovery({inspect:inspectConnection,reopen:connect,changed:connectionChanged,
    visible:()=>!document.hidden&&state.tab==='chat'});
  renderPicker();
  renderSettings();
  if (extensionDisplay?.session === state.chat.session) extensionUi(extensionDisplay);
  const reuseSocket=socket?.readyState===1;
  const connection=connect();
  if(connection.readyState===1){recovery.opened();connectionChanged({kind:'ready'});}
  if(reuseSocket&&state.chat.session&&state.chat.busy)connection.send(JSON.stringify({type:'attach',session:state.chat.session}));
  if (state.chat.busy) working();
  else { renderPromptRetry(); renderStopRetry(); }
  if (state.chat.session && !state.chat.busy) await resume(state.chat.session);
  if(input.isConnected){resizeInput();input.focus();}
}

// From another tab: continue this session in the chat.
export function continueIn(session, prepared = null) {
  let files;
  try {
    const chosen = $('#attachments')?.files;
    files = prepared ? [] : admitDraftFiles(chosen?.length ? chosen : retainedDraftFiles,
      state.chat.historicalAttachments || []);
  } catch (error) { state.chat.nextWorkspace=null;say('err', String(error)); return false; }
  const workspace=state.chat.nextWorkspace || state.chat.sessions.find(item=>item.id===session)?.workspace || state.chat.workspace;
  state.chat.nextWorkspace=null;
  if(files.length&&!prepared&&(session!==state.chat.session||workspace!==state.chat.workspace)){
    say('err','Send or remove the selected files before changing sessions. Your draft and attachments are retained.');return false;
  }
  state.chat.draft=$('#chat-input')?.value ?? state.chat.draft ?? '';
  saveDraft();
  // Detach this observer before choosing another conversation. A queued frame
  // from the old socket must not change the selected session or its controls.
  const previous = socket;
  finishModel(false);
  socket = null;
  previous?.close();
  state.chat.draft = prepared ? prepared.text : drafts.get(session,workspace);
  if (prepared) state.chat.historicalAttachments = prepared.attachments;
  retainedDraftFiles = files;
  done();
  callStatus = null;
  state.chat.spent = null; state.chat.context = null; state.chat.modelRequest = null;
  state.chat.modelPickNotice=null;
  state.chat.session = session;
  state.chat.workspace=workspace;
  nav.go('chat');
  return true;
}

export async function branchFromEvent(session, event) {
  const canLoad = () => !($('#chat-input')?.value ?? state.chat.draft ?? '') &&
    !($('#attachments')?.files.length) && !retainedDraftFiles.length && !(state.chat.historicalAttachments?.length);
  if (!canLoad()) throw new Error('Save or clear the current draft and attachments before branching.');
  const forked = await api(`/api/sessions/${encodeURIComponent(session)}/branch`, { event });
  if (!canLoad()) throw new Error(`Created branch ${forked.node.id}; current draft retained because it changed while the branch was being created.`);
  state.chat.branchNotice = forked.draft?.notice || 'New branch created. Edit the draft and send when ready; workspace files are unchanged.';
  continueIn(forked.node.id, forked.draft || { text: '', attachments: [] });
}

// A quote is just draft text. It cannot send a prompt or switch a running turn.
export function quoteIntoDraft(session, text) {
  const input = $('#chat-input');
  const draft = input?.value ?? state.chat.draft ?? '';
  state.chat.draft = draft + (draft ? '  ' : '') + text;
  if (state.tab === 'chat' && input) {
    input.value = state.chat.draft;
    input.dispatchEvent(new Event('input'));
    input.focus();
  } else {
    if (!state.chat.busy) state.chat.session = session;
    nav.go('chat');
  }
}
