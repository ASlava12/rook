import { pending, reviewKey, reviewQuestion, parsePlan } from './recovery-plan.js';
import { el, api, state } from './lib.js';

const path = session => '/api/sessions/' + encodeURIComponent(session) + '/recovery';
const errorText = error => error.error || error.message || String(error);
export const reviewCount = receipts => receipts.reduce((n,r)=>n+r.unknown.length,0);

let revision = 0;
export async function refreshRecovery() {
  const button = document.querySelector('#review-execution');
  if (!button) return;
  const session = state.chat.session, request = ++revision;
  button.hidden = true;
  if (!session) return;
  try {
    const count = reviewCount(await api(path(session)));
    if (revision !== request || session !== state.chat.session || !button.isConnected) return;
    button.textContent = 'Changes paused · Review ' + count + (count === 1 ? ' operation' : ' operations');
    button.hidden = !count;
  } catch { /* /recovery still exposes connection errors on demand. */ }
}

export function openRecovery(resume,confirmModel) {
  const session = state.chat.session;
  if (document.querySelector('#execution-dialog')) return;
  const button = (label, action) => el('button',{type:'button',onclick:action},label);
  const close = button('Close',()=>dialog.close());
  const reload = button('Refresh',load);
  const status = el('p',{role:'status'});
  const decide = button('Let Rook decide and continue',()=>review());
  decide.className='primary';
  const manual=button('Choose manually',()=>{
    plan=pending(snapshot).map(item=>({...item,action:'ask',reason:'Choose based on the saved operation details.'}));
    renderChoices();
    decide.textContent='Continue with these choices';
    decide.disabled=true;
    manual.hidden=true;
    status.textContent='Select one action per operation. Nothing has been repeated.';
  });
  decide.hidden=manual.hidden=true;
  const list = el('section');
  const dialog = el('dialog',{class:'project-dialog execution-dialog',id:'execution-dialog',
    'aria-labelledby':'execution-title',onclose:()=>dialog.remove()},
    el('div',{class:'row'},el('h2',{id:'execution-title'},'Execution and recovery'),reload,close),status,decide,manual,list);
  let snapshot=[], plan=null, changed=null;
  const current = () => dialog.open && session === state.chat.session;
  let busy = false;
  function lock(value) {
    busy = manual.disabled = reload.disabled = list.inert = value;
    decide.disabled = value || state.chat.busy || !!plan?.some(row=>row.action==='ask');
  }
  async function review() {
    if (busy || !current() || state.chat.busy) return;
    lock(true);
    let writing=false;
    try {
      resume(session);
      if(changed) {
        const view=changed;
        await confirmModel(view);
        if(!current()) return;
        resume(session);
        changed=null;
        decide.textContent='Let Rook decide and continue';
        manual.hidden=false;
      }
      if(!plan) {
        status.textContent='Reviewing saved evidence with the session model… No commands are running in this review.';
        const reply=await api('/api/sessions/'+encodeURIComponent(session)+'/aside',{question:reviewQuestion(snapshot)});
        if(!current()) return;
        plan=parsePlan(reply,snapshot);
      }
      if(plan.some(item=>item.action==='ask')) {
        status.textContent='Choose how to handle the uncertain results below. No text needed.';
        decide.textContent='Continue with these choices';
        manual.hidden=true;
        renderChoices();
        return;
      }
      const fresh=await api(path(session));
      if(!current()) return;
      if(reviewKey(fresh)!==reviewKey(snapshot) || fresh.some(r=>r.status==='running'||r.pending||r.background.length))
        throw Error('Execution changed or is still running. Refresh before continuing.');
      resume(session);
      writing=true;
      close.disabled=true;
      dialog.oncancel=e=>e.preventDefault();
      status.textContent='Saving the recovery plan…';
      for(const {owner,op,action,reason,manual} of plan) {
        if(!current()) return;
        resume(session);
        await api(path(owner),{operation:op.id,note:(manual?'User choice':'Model review')+' · '+action+' · '+reason});
      }
      if(!current()) return;
      const after=await api(path(session));
      if(!current()) return;
      if(after.some(r=>r.status==="running"||r.pending||r.background.length)||reviewCount(after)) throw Error('More interrupted work found. Refresh to review it.');
      resume(session,plan);
      dialog.close();
    } catch(error) {
      if(writing && current()) {
        lock(false);
        await load();
        status.textContent='Recovery stopped. Check the remaining operations. '+errorText(error);
        return;
      }
      if(!current()) return;
      if(errorText(error).includes('selected model route or credential source changed')) {
        try {
          const view=await api('/api/sessions/'+encodeURIComponent(session)+'/model-selection');
          if(!current()) return;
          if(!view.selected) throw Error('Select a model in the chat first.');
          changed=view;
          manual.hidden=true;
          status.textContent='The connection or credential source for “'+view.selected+'” changed. Check Settings if unexpected. Confirming sends session context to the current connection for review and continuation.';
          decide.textContent='Trust '+view.selected+' and continue';
          return;
        } catch(problem) { status.textContent=errorText(problem); return; }
      }
      status.textContent=errorText(error);
    } finally {
      lock(false);
      if(writing) { close.disabled=false; dialog.oncancel=null; void refreshRecovery(); }
    }
  }
  function renderChoices() {
    list.querySelectorAll('article').forEach((article,i)=>{
      const item=plan[i];
      const summary=article.querySelector('p');
      summary.textContent=item.reason;
      if(item.action!=='ask') return;
      const choice=article.querySelector('select');
      choice.hidden=false;
      choice.onchange=()=>{
        item.action=choice.value;
        item.manual=true;
        decide.disabled=plan.some(row=>row.action==='ask');
      };
    });
  }
  async function load() {
    if (!session) { status.textContent='Open a saved session first.'; reload.hidden=true; return; }
    if (busy) return;
    lock(true);
    decide.hidden=manual.hidden=true;
    plan=changed=null;
    status.textContent='Checking this session and its subtasks…';
    try {
      const receipts = await api(path(session));
      if (!current()) return dialog.close();
      const count = reviewCount(receipts);
      snapshot=receipts;
      decide.hidden=manual.hidden=!count;
      decide.textContent='Let Rook decide and continue';
      status.textContent=count
        ? 'Rook will review '+count+' interrupted operations, clear the pause and continue. Only missing read-only work may be repeated. Uncertain actions need your choice.'
        : 'No unknown results. Close this window to return to the conversation.';
      list.replaceChildren();
      for(const {owner,op} of pending(receipts)) {
        const choice=el('select',{hidden:true,'aria-label':'Recovery choice'},
          el('option',{value:'ask'},'Choose an action…'),
          el('option',{value:'recheck'},'Check again without making changes'),
          el('option',{value:'reuse'},'Continue without repeating'));
        list.append(el('article',{},el('strong',{},op.tool+' · #'+op.call_seq),
          el('p',{}),choice,
          el('details',{},el('summary',{},'Details'),
            el('p',{class:'sub'},'Session '+owner+' · Operation '+op.id),el('pre',{},op.arguments))));
      }
      for(const receipt of receipts) {
        const owner=receipt.session;
        const info=el('details',{},el('summary',{},owner+' · '+receipt.status+' · '+receipt.completed_operations+' recorded'),
          el('pre',{},receipt.task));
        for (const op of [receipt.pending,...receipt.background].filter(Boolean))
          info.append(el('pre',{},op.tool+' · '+op.id+'\n'+op.arguments));
        list.append(info);
      }
    } catch (error) { status.textContent=errorText(error); }
    finally { lock(false); }
  }
  document.querySelector('#chat-main').append(dialog);
  dialog.showModal();
  void load();
}
