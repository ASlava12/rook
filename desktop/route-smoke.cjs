// Isolated Desktop + rookd with a loopback model. No real model calls.
const {app}=require('electron'),fs=require('node:fs'),http=require('node:http'),assert=require('node:assert/strict');
const {start}=require('./main.cjs');
const {join}=require('node:path');
const executable=process.env.ROOK_CLI||'rook';
const root=fs.realpathSync(fs.mkdtempSync(join(require('node:os').tmpdir(),'rook-route-')));
fs.mkdirSync(root+'/project');
Object.assign(process.env,{ROOK_HOME:root,ROOK_CONFIG_DIR:root,ROOK_DESKTOP_ROOT:root+'/project',ROOK_DESKTOP_PORT:'0'});
app.setPath('userData',root);
const cli=(...a)=>require('node:child_process').execFileSync(executable,a,{encoding:'utf8'});
const wait=ms=>new Promise(r=>setTimeout(r,ms));
let isolated=false;
const server=http.createServer(async(req,res)=>{
 let raw='';for await(const part of req)raw+=part;
 const body=JSON.parse(raw);
 const review=raw.includes('Review interrupted operations');
 if(review)assert.ok(!body.tools?.length);
 const answer=review?JSON.stringify([{index:0,action:'reuse',reason:'Result found'},{index:1,action:'recheck',reason:'Audit incomplete'}]):body.model==='updated'&&raw.includes('Recovery plan (')?'recovery continued':raw.includes('retry me')?'resumed ok':'test answer';
 assert.ok(['test','updated'].includes(body.model));
 const msg={role:'assistant',content:answer};
 const chunk={choices:[{delta:msg,message:msg,finish_reason:'stop'}],usage:{prompt_tokens:100,completion_tokens:10,total_tokens:110}};
 if(!body.stream){res.setHeader('content-type','application/json');return res.end(JSON.stringify(chunk));}
 res.setHeader('content-type','text/event-stream');
 res.end('data: '+JSON.stringify(chunk)+'\n\ndata: [DONE]\n\n');
});
app.whenReady().then(async()=>{
 await new Promise(ok=>server.listen(0,'127.0.0.1',ok));
 fs.writeFileSync(root+'/config.toml',"[agent]\nmodel='local'\ninstall_servers=false\nplan_first=false\n[models.local]\napi='openai'\nmodel='test'\nurl='http://127.0.0.1:"+server.address().port+"/v1'\ncontext_window=128000\n");
 cli('daemon','start');
 const status=JSON.parse(cli('--json','daemon','status'));
 assert.ok(status.health.store_root.includes(root));isolated=true;
 const win=await start({show:false}); const run=s=>win.webContents.executeJavaScript(s);
 const until=async(s)=>{for(let i=0;i<100;i++){if(await run(s))return;await wait(100);}throw Error(s+' '+await run('document.body.innerText.slice(0,1300)'));};
 const send=async value=>{await until('document.querySelector("#chat-input")&&document.querySelector("#session-state").textContent==="Ready"');
 await run(`(()=>{const n=document.querySelector('#chat-input');n.value="${value}";n.dispatchEvent(new Event('input'));document.querySelector('#send').click()})()`);};

 await send('test question');
 await until('document.querySelector("#stream").textContent.includes("test answer")');
 const id=(await (await fetch(status.base+'/api/sessions')).json()).items[0].id;
 const endpoint=status.base+'/api/sessions/'+id+'/model-selection';
 const get=async()=>await (await fetch(endpoint)).json();
 const rev=(await get()).revision;
 const response=await fetch(endpoint,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({id:'explicit',expected_revision:rev,model:'local'})});
 assert.ok(response.ok);
 fs.writeFileSync(root+'/config.toml',fs.readFileSync(root+'/config.toml','utf8').replace("model='test'","model='updated'"));
 // Intercept only recovery receipts. The child owns its own acknowledgement.
 await run(`window.inspections=[];
 window.originalFetch=window.fetch;
 window.fetch=async (path,options={})=>{
   if(!String(path).endsWith('/recovery'))return originalFetch(path,options);
   if(options.method==='POST'){
     inspections.push([path,JSON.parse(options.body)]);
     return Response.json({});
   }
   return Response.json(['${id}','child'].map(session=>({
     session,status:'needs_review',task:'audit',background:[],completed_operations:0,
     unknown:inspections.some(([url])=>url==='/api/sessions/'+session+'/recovery')?[]:
       [{id:'operation-'+session,tool:'delegate',arguments:'{}',call_seq:1}]
   })));
 };void 0`);
 await send('/recovery');
 await until('document.querySelectorAll("#execution-dialog[open] article").length===2');
 await run(`document.querySelector('#chat-input').value='draft';document.querySelector('#execution-dialog > button').click()`);
 await until('document.querySelector("#execution-dialog > button")?.textContent==="Trust local and continue"');
 assert.equal(await run('inspections.length'),0);
 assert.equal((await get()).revision,rev+1);
 await run('document.querySelector("#execution-dialog > button").click()');
 await until('document.querySelector("#stream").textContent.includes("recovery continued")');
 assert.equal(await run('document.querySelector("#chat-input").value'),'draft');
 assert.equal(await run('inspections.length'),2);
 assert.deepEqual(await run('inspections[1]'),['/api/sessions/child/recovery',{operation:'operation-child',note:'Model review · recheck · Audit incomplete'}]);
 await run('window.fetch=originalFetch;void 0');
 await until('!document.querySelector("#execution-dialog")');
 console.log('Reviewed both operations and resumed once without submitting the draft');
 fs.writeFileSync(root+'/config.toml',fs.readFileSync(root+'/config.toml','utf8').replace("model='updated'","model='test'"));
 await send('retry me');
 await until('document.querySelector("#retry-prompt")?.textContent==="Confirm model and retry"');
 const saved=await run('sessionStorage.getItem("rook:pending-prompt")');
 assert.ok(saved);
 win.webContents.reload();
 await new Promise(resolve=>win.webContents.once('did-finish-load',resolve));
 await until('document.querySelector("#retry-prompt")?.textContent==="Confirm model and retry" && document.querySelector("#session-state").textContent==="Ready"');

 await run('window.confirm=()=>false;document.querySelector("#retry-prompt").click()');
 await until('!document.querySelector("#retry-prompt").disabled');
 assert.equal(await run('sessionStorage.getItem("rook:pending-prompt")'),saved);
 assert.equal((await get()).revision,rev+2);
 await run('window.confirm=()=>true;document.querySelector("#retry-prompt").click()');
 await until('document.querySelector("#stream").textContent.includes("resumed ok")');
 assert.equal((await get()).revision,rev+3);
 assert.equal(await run('sessionStorage.getItem("rook:pending-prompt")'),null);
 console.log('Confirmed model and resumed original prompt');
}).then(()=>0,e=>{console.error(e);return 1}).then(code=>{if(isolated)cli('daemon','stop');server.close();app.exit(code)});
