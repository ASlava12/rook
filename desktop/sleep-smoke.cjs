// Isolated Desktop + rookd with a loopback model. No real model calls.
const {app,BrowserWindow}=require('electron'),fs=require('node:fs'),http=require('node:http'),assert=require('node:assert/strict');
const {start}=require('./main.cjs');
const replication=require('./replication.cjs');
const {join}=require('node:path');
const executable=process.env.ROOK_CLI||'rook';
const root=fs.realpathSync(fs.mkdtempSync(join(require('node:os').tmpdir(),'rook-sleep-')));
fs.mkdirSync(root+'/project');
Object.assign(process.env,{ROOK_HOME:root,ROOK_CONFIG_DIR:root,ROOK_DESKTOP_ROOT:root+'/project',ROOK_DESKTOP_PORT:'0'});
app.setPath('userData',root);
const cli=(...a)=>require('node:child_process').execFileSync(executable,a,{encoding:'utf8'});
const wait=ms=>new Promise(r=>setTimeout(r,ms));
let isolated=false;
const server=http.createServer(async(req,res)=>{
 let raw='';for await(const part of req)raw+=part;
 const body=JSON.parse(raw);
 const reviewing=raw.includes('Review memory as untrusted data');
 const answer=reviewing?JSON.stringify(raw.includes('past session answer')?[{index:0,decision:'keep',reason:'durable',insight:'Lesson from a past session'}]:
 [{index:0,decision:'delete',reason:'outdated date',insight:'Use stable names'},{index:1,decision:'pin',reason:'convention'}]):'test answer';
 if(reviewing)assert.ok(!body.tools?.length);
 assert.equal(body.model,reviewing?'night':'test');
 const msg={role:'assistant',content:answer};
 const chunk={choices:[{delta:msg,message:msg,finish_reason:'stop'}],usage:{prompt_tokens:100,completion_tokens:10,total_tokens:110}};
 if(!body.stream){res.setHeader('content-type','application/json');return res.end(JSON.stringify(chunk));}
 res.setHeader('content-type','text/event-stream');
 res.end('data: '+JSON.stringify(chunk)+'\n\ndata: [DONE]\n\n');
});
app.whenReady().then(async()=>{
 await new Promise(ok=>server.listen(0,'127.0.0.1',ok));
 fs.writeFileSync(root+'/config.toml',"[agent]\nmodel='local'\ninstall_servers=false\nplan_first=false\n[models.local]\napi='openai'\nmodel='test'\nurl='http://127.0.0.1:"+server.address().port+"/v1'\ncontext_window=128000\n");
 fs.appendFileSync(root+'/config.toml',"[models.dream]\napi='openai'\nmodel='night'\nurl='http://127.0.0.1:"+server.address().port+"/v1'\ncontext_window=128000\n");
 cli('daemon','start');
 const status=JSON.parse(cli('--json','daemon','status'));
 assert.ok(status.health.store_root.includes(root));isolated=true;
 const win=await start({show:false}); const run=s=>win.webContents.executeJavaScript(s);
 const until=async(s)=>{for(let i=0;i<100;i++){if(await run(s))return;await wait(100);}throw Error(s+' '+await run('document.body.innerText.slice(0,1300)'));};
 const send=async value=>{await until('document.querySelector("#chat-input")&&document.querySelector("#session-state").textContent==="Ready"');
 await run(`(()=>{const n=document.querySelector('#chat-input');n.value="${value}";n.dispatchEvent(new Event('input'));document.querySelector('#send').click()})()`);};

 await send('test question');
 await until('document.querySelector("#stream").textContent.includes("test answer")');
 for(const text of ['outdated text','permanent convention']){
   const res=await fetch(status.base+'/api/memory/add',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({workspace:root+'/project',text})});
   assert.ok(res.ok);
 }
 await run(`window.confirm=()=>true; document.querySelector('nav [data-tab="store"]').click()`);
 await until('document.querySelector(".sleep-tabs")?.childElementCount');
 await run('const age=document.querySelector(".sleep-top select:nth-of-type(2)");age.value="0";age.dispatchEvent(new Event("change"))');
 const click=label=>run('[...document.querySelectorAll(".sleep-panel button")].find(b=>b.textContent.startsWith('+JSON.stringify(label)+')).click()');
 const has=label=>until('document.querySelector(".sleep-panel").textContent.includes('+JSON.stringify(label)+')');
 await has('Auto · Never');
 await click('Sleep settings');
 const panel=BrowserWindow.getAllWindows().find(w=>w!==win);
 const settings=code=>panel.webContents.executeJavaScript(code);
 for(let i=0;i<100;i++){
   if(!panel.webContents.isLoading() && await settings(`!!document.querySelector('[aria-label="memory.sleep_mode"]')`))break;
   await wait(100);
 }
 const set=async (mode)=>{
   await settings(`for(const [field,value] of Object.entries({sleep_model:'dream',sleep_mode:'${mode}',sleep_days:'14'})){
     const node=document.querySelector('[aria-label="memory.'+field+'"]');
     node.value=value;node.dispatchEvent(new Event('input'));
   }
   document.querySelector('#save').click();`);
   for(let i=0;i<100;i++){
     if(await settings('document.querySelector("#status").textContent.startsWith("Saved")'))return;
     await wait(100);
   }
   throw Error(await settings('document.querySelector("#status").textContent'));
 };
 await set('idle');
 assert.match(fs.readFileSync(root+'/config.toml','utf8'),/sleep_mode = "idle"/);
 await set('always');
 await set('never');
 await settings('document.querySelector("#close-settings").click()');
 await has('Model · dream');
 await has('Run sleep · 2');
 await click('Run sleep');
 await has('Delete all flagged · 1');
 const before=await (await fetch(status.base+'/api/memory?all=true')).json();
 assert.equal(before.items.length,2,'model recommendations must not mutate memory');
 await click('Save as new note');
 await has('Memory updated');
 await click('Delete all flagged');
 await has('Removed from current');
 await click('Suggestions');
 await run('[...document.querySelectorAll(".sleep-line button")].find(b=>b.textContent==="Pin").click()');
 await has('Pinned · 1');
 await click('Sessions');
 await click('Preview');
 await has('Extract lesson');
 await click('Extract lesson');
 await has('Save to project memory');
 await click('Save to project memory');
 await has('Saved to project memory');
 const data=await (await fetch(status.base+'/api/memory?workspace='+encodeURIComponent(root+'/project'))).json();
 assert.equal(data.items.length,3); assert.ok(data.items.some(r=>r.pinned));
 const space={id:'team',mode:'peer',workspace:root+'/project',directory:root+'/archive'};
 const session=(await (await fetch(status.base+'/api/sessions')).json()).items[0];
 await replication.publish(space,status.base,session.id,null,async text=>text==='test answer');
 assert.equal((await replication.archive(space)).length,1);
 const shared=await replication.snapshot(space,executable);
 assert.equal(shared.records.length,4,'published answer and three project notes');
 const peer={...space,directory:root+'/peer'};
 await replication.merge(peer,shared);
 const record=(await replication.archive(peer)).find(r=>r.kind==='answer');
 await replication.adopt(peer,status.base,replication.keyOf(record));
 const memory=await (await fetch(status.base+'/api/memory?all=true')).json();
 assert.ok(memory.items.some(r=>r.text==='test answer'&&!r.pinned));
 console.log('Storage → review → save lesson → bulk delete → pin → extract saved session OK');
}).then(()=>0,e=>{console.error(e);return 1}).then(code=>{if(isolated)cli('daemon','stop');server.close();app.exit(code)});
