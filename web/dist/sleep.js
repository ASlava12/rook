import {el,api,ago} from './lib.js';

const endpoint='/api/memory/sleep';
const last = row => row.last_used ?? row.fact.created_at;
export function groups(view,days) {
  const cutoff=view.now-days*86400;
  const tabs={ready:[],review:[],delete:[],pinned:[],recent:[]};
  for(const row of [...view.rows].sort((a,b)=>last(a)-last(b))){
    const key=row.fact.pinned?'pinned':row.proposal?.decision==='delete'?'delete':row.proposal?'review':
      Math.max(last(row),row.reviewed||0)<=cutoff?'ready':'recent';
    tabs[key].push(row);
  }
  return tabs;
}
export function sleepPanel(initial) {
  const shell=el('section',{class:'card sleep-panel'});
  const header=el('div',{class:'sleep-top'}), tabs=el('div',{class:'sleep-tabs'}), body=el('div',{}),
    status=el('div',{class:'sleep-status',role:'status'}), list=el('div',{class:'sleep-list'});
  const schedule=el('span',{class:'muted'});
  const summary=el('div',{class:'sleep-line'},schedule);
  const controls=el('div',{},header,summary,tabs,body,list);
  let stopping=false;
  const stop=el('button',{hidden:true,onclick:()=>{stopping=true;stop.disabled=true;status.textContent='Stopping after this batch…';}},'Stop after batch');
  shell.append(controls,status,stop);
  let view, sessions=[],workspace=initial,global=false,days=30,tab='ready',busy=false;
  const scope=el('select',{'aria-label':'Memory scope'});
  const age=el('select',{'aria-label':'Time since last use'},...[0,1,7,30,90,180,365].map(n=>
    el('option',{value:n,selected:n===days},n===1?'1 day':n ? n+' days' : 'All ages')));
  const scopeLabel=()=>global?'Global memory':workspace;
  const button=(text,fn,cls='')=>el('button',{class:cls,onclick:()=>run(fn)},text);
  async function run(fn){
    if(busy)return;
    busy=controls.inert=true;
    status.textContent='';
    try {await fn();}
    catch(e){
      status.textContent=e.error||e.message||String(e);
      if(!view&&scope.value)status.textContent+=' · Check that the project folder is available.';
    }
    finally{busy=controls.inert=false;}
  }
  const action=(name,rows,extra={})=>api(endpoint,{workspace,global,model:view.model,action:name,days,
    revisions:rows.map(r=>r.revision),...extra});
  async function refresh(pick=false){
    view=await api(endpoint+'?'+new URLSearchParams({workspace,global}));
    const g=groups(view,days);
    const mode=view.enabled===false?'Off (memory disabled)':({never:'Never',idle:'When idle',always:'Always'}[view.mode]||'Never');
    schedule.textContent='Auto · '+mode+(view.enabled && view.mode!=='never'?' · '+view.days+'d':'')+'   /   Model · '+view.model;
    age.title='Manual review only · Time since last use';
    const current=scope.selectedOptions[0];
    current.textContent=current.dataset.label+' · '+view.rows.length;
    if(pick) tab=g.delete.length?'delete':g.review.length?'review':'ready';
    render();
  }
  async function apply(name,rows){
    if(name==='delete' && !confirm('Remove '+rows.length+' flagged note(s) from '+scopeLabel()+'?\n\n'+
      (rows.length===1 ? rows[0].fact.text : 'Only notes in this removal queue will be forgotten. Other computers keep their copies.')))return;
    if(name==='pin' && !confirm('Pin this note for future requests in '+scopeLabel()+'?'))return;
    await action(name,rows);
    await refresh();
    status.textContent=name==='delete'?'Removed from current memory. Previous versions remain in history.':'Memory updated.';
  }
  async function review(rows){
    if(!rows.length || !confirm('Send '+rows.length+' notes from '+scopeLabel()+' to '+view.model+' for review? Model usage may incur costs. Nothing is deleted automatically.'))return;
    let count=0,attempted=0;
    stopping=false;stop.disabled=false;stop.hidden=rows.length<=8;
    try{
      for(let i=0;i<rows.length && shell.isConnected && !stopping;){
        const batch=[];
        let size=0;
        while(i<rows.length && batch.length<8){
          const cost=new TextEncoder().encode(JSON.stringify(rows[i].fact.text)).length+80;
          if(batch.length && cost+size>65536)break;
          batch.push(rows[i++]);size+=cost;
        }
        status.textContent='Reviewing '+i+' of '+rows.length+' · '+view.model;
        count+=(await action('review',batch)).reviewed;attempted=i;
      }
    }finally{stop.hidden=true;if(shell.isConnected)await refresh(true);}
    status.textContent=count+' reviewed · '+(attempted-count)+' skipped · '+(rows.length-attempted)+' remaining · No notes deleted';
  }
  function note(row){
    const {fact,proposal}=row;
    const tools=el('div',{class:'sleep-line'});
    const card=el('article',{},el('small',{},(row.last_used?'Last used ':'Created ')+ago(last(row))+
      (row.reviewed?' · Reviewed '+ago(row.reviewed):'')+' · '+fact.id),el('p',{},fact.text));
    if(proposal){
      card.append(el('div',{class:'sleep-reason'},el('strong',{},({pin:'Pin',keep:'Keep',delete:'Remove?'})[proposal.decision]+' · '),proposal.reason));
      if(proposal.insight?.trim() && !view.rows.some(r=>r.fact.text===proposal.insight.trim())){
        card.append(el('blockquote',{},proposal.insight));
        tools.append(button('Save as new note',()=>apply('insight',[row]),'sleep-primary'));
      }
      tools.append(button('Keep',()=>apply('keep',[row])));
    }
    tools.append(button(fact.pinned?'Unpin':'Pin',()=>apply(fact.pinned?'unpin':'pin',[row])));
    if(tab==='delete')tools.append(button('Delete',()=>apply('delete',[row]),'sleep-danger'));
    if(tab==='ready')tools.append(button('Review',()=>review([row])));
    card.append(tools);
    return card;
  }
  function history(){
    const candidates=sessions.filter(s=>s.workspace===workspace&&s.updated_at<=view.now-days*86400);
    body.append(el('p',{class:'muted'},'Extract a reusable lesson from a past answer. Original sessions stay intact.'));
    if(!candidates.length){list.append(el('p',{},'No sessions in this date range.'));return;}
    const pick=el('select',{'aria-label':'Past session'},...candidates.map(s=>el('option',{value:s.id},ago(s.updated_at)+' · '+s.title.slice(0,100))));
    const preview=el('article',{});
    const load=async()=>{
      preview.replaceChildren();
      const session=pick.value;
      const saved=await api('/api/sessions/'+encodeURIComponent(session)+'/last-answer');
      if(saved.truncated)throw Error('This answer is too long to review safely.');
      const result=el('div',{});
      preview.append(el('details',{},el('summary',{},'Saved answer · #'+saved.seq),el('p',{},saved.text)),
        button('Extract lesson',async()=>{
          if(!confirm('Send this saved answer to '+view.model+'?'))return;
          status.textContent='Extracting a lesson…';
          const {draft}=await action('distill',[],{session,seq:saved.seq});
          status.textContent=draft?'Review before saving':'No reusable lesson found.';
          result.replaceChildren();
          if(!draft)return;
          const text=el('textarea',{'aria-label':'Suggested lesson',rows:4},draft);
          result.append(text,button('Save to project memory',async()=>{
            if(!text.value.trim())return;
            const response=await api('/api/memory/add',{workspace,text:text.value.trim(),exact_project:true});
            if(response.learned?.learned==='scoped_elsewhere')throw Error('Already stored in another scope.');
            await refresh();status.textContent='Saved to project memory.';
          },'sleep-primary'));
        },'sleep-primary'),result);
    };
    pick.onchange=()=>run(load);
    list.append(pick,button('Preview',load),preview);
  }
  function render(){
    const g=groups(view,days);
    tabs.replaceChildren();
    for(const [key,label] of Object.entries({ready:'Idle',review:'Suggestions',delete:'To remove',pinned:'Pinned',recent:'Recent',history:'Sessions'})){
      if(global&&key==='history')continue;
      const b=button(label+(g[key]?' · '+g[key].length:''),()=>{tab=key;render();});
      b.setAttribute('aria-pressed',String(tab===key));tabs.append(b);
    }
    body.replaceChildren();list.replaceChildren();list.scrollTop=0;
    if(tab==='history'){history();return;}
    const rows=g[tab];
    const info={ready:'Oldest first. Without a recorded use, age starts at creation. A review restarts the waiting period.',
      review:'Choose what to keep, pin or save as a separate lesson.',delete:'Only your confirmation can remove these notes. Reuse cancels a recommendation.',
      pinned:'Protected from automatic review. Pinned notes get priority in context.',recent:'Recently used, created or reviewed.'};
    const line=el('div',{class:'sleep-line'},el('span',{class:'muted'},info[tab]));
    body.append(line);
    if(tab==='ready'&&rows.length)line.append(button('Run sleep · '+rows.length,()=>review(rows),'sleep-primary'));
    if(tab==='delete'&&rows.length)line.append(button('Delete all flagged · '+rows.length,()=>apply('delete',rows),'sleep-danger'));
    if(!rows.length)list.append(el('p',{class:'muted'},tab==='ready'?'Nothing due. Choose a shorter interval or review past sessions.':'No notes here.'));
    for(const row of rows)list.append(note(row));
  }
  scope.onchange=()=>run(async()=>{
    global=scope.value==='';workspace=scope.value||initial;
    view=null;tabs.replaceChildren();body.replaceChildren();list.replaceChildren();
    await refresh(true);
  });
  age.onchange=()=>{days=Number(age.value);if(!view)return;if(tab!=='history')tab='ready';render();};
  async function loadScopes(){
    const [health,data,memory]=await Promise.all([api('/api/health'),api('/api/sessions'),api('/api/memory?all=true')]);
    initial=workspace=initial||health.workspace;
    sessions=data.items;
    const counts=new Map();
    for(const fact of memory.items){
      const path=fact.scope.kind==='global'?'':fact.scope.path;
      if(typeof path==='string')counts.set(path,(counts.get(path)||0)+1);
    }
    const projects=new Set([initial,...[...counts.keys()].filter(Boolean).sort(),health.workspace,
      ...sessions.map(s=>s.workspace).filter(Boolean)]);
    scope.replaceChildren(el('option',{value:initial},'Current · '+initial),
      el('option',{value:''},'Global memory'),
      ...[...projects].filter(path=>path!==initial).map(path=>el('option',{value:path},path)));
    for(const option of scope.options){
      option.dataset.label=option.textContent;
      option.textContent+=' · '+(counts.get(option.value)||0);
    }
    header.append(el('strong',{},'☾  Memory sleep'),scope,age,button('Refresh',()=>refresh(true)));
    if(window.rookDesktop?.devices)header.append(button('Sync devices',window.rookDesktop.devices));
    await refresh(true);
  }
  if(window.rookDesktop?.sleepSettings){
    summary.append(button('Sleep settings',window.rookDesktop.sleepSettings));
    shell.addEventListener('settings-closed',()=>run(()=>refresh()));
  }else if(window.rookDesktop?.settings){
    summary.append(button('Settings → Memory',window.rookDesktop.settings));
  }else{
    summary.append(el('small',{class:'muted'},'Configure memory.sleep_mode, sleep_model and sleep_days in config.toml'));
  }
  run(loadScopes);
  return shell;
}
