// Optional integration probe against an isolated Rook install and loopback model.
const {worker}=require('./worker.cjs');
const {snapshot,remember,receive,configuration}=require('./spaces.cjs');
const {execFile}=require('node:child_process');
const {promisify}=require('node:util');
const exec=promisify(execFile);
const http=require('node:http');
const fs=require('node:fs/promises');
const {join,resolve}=require('node:path');
const assert=require('node:assert/strict');
const {randomUUID}=require('node:crypto');
async function run(){
  const cli=resolve(process.argv[2]);
  const dir=await fs.mkdtemp(join(require('node:os').tmpdir(),'rook-integration-'));
  const root=await fs.realpath(dir);
  const project=join(root,'work'), other=join(root,'personal');
  await Promise.all([project,other].map(d=>fs.mkdir(d)));
  const env={...process.env,ROOK_HOME:root,ROOK_CONFIG_DIR:root,ROOK_PHONE_SAMPLE:randomUUID()};
  const rook=async(...args)=>(await exec(cli,['-C',project,...args],{env,windowsHide:true,timeout:30000})).stdout;
  const config=join(root,'spaces.json');
  const tokenFile=join(root,'phone.txt');
  await fs.writeFile(tokenFile,env.ROOK_PHONE_SAMPLE,{mode:0o600});
  const server=http.createServer(async(req,res)=>{
    let raw='';
    req.setEncoding('utf8');
    for await(const part of req)raw+=part;
    const request=JSON.parse(raw);
    const checking=raw.includes('Here is the proposed reply you are judging');
    const content=checking?'The requested answer is present.\nVERDICT: holds':'Test result';
    if(!request.stream){
      res.writeHead(200,{'content-type':'application/json'});
      res.end(JSON.stringify({choices:[{message:{role:'assistant',content:checking?content:'{"action":"finish"}'},finish_reason:'stop'}],
        usage:{prompt_tokens:100,completion_tokens:10,total_tokens:110}}));
      return;
    }
    const chunk={choices:[{delta:{content},message:{role:'assistant',content},finish_reason:'stop'}],
      usage:{prompt_tokens:100,completion_tokens:10,total_tokens:110}};
    res.writeHead(200,{'content-type':'text/event-stream'});
    res.end('data: '+JSON.stringify(chunk)+'\n\ndata: [DONE]\n\n');
  });
  await new Promise(ok=>server.listen(0,'127.0.0.1',ok));
  await fs.writeFile(join(root,'config.toml'),[
    "[agent]","model='local'","install_servers=false","plan_first=false","[models.local]","api='openai'","model='test'",
    "url='http://127.0.0.1:"+server.address().port+"/v1'","context_window=128000",
    "[remote_agents]","enabled=true","routes=['phone']","api_routes=['phone']","[inbound]","enabled=true",
    "[inbound.routes.phone]","workspace="+JSON.stringify(project),"secret='phone_key'",
    "task='Answer the request in operation.text. No modifications.'","autonomous=false","max_iterations=3","max_tokens=65536","max_seconds=90",
    "[[mcp]]","name='spaces'","command="+JSON.stringify(process.execPath),
    "args="+JSON.stringify([join(__dirname,'memory.mjs'),config,'auto',cli]),"env={ ROOK_MCP_WORKSPACE='{workspace}' }"
  ].join('\n'));
  let started=false;
  try {
    await fs.writeFile(config,JSON.stringify({spaces:[
      {id:'work',mode:'peer',directory:root,workspace:project},
      {id:'personal',mode:'local',directory:root,workspace:other}
    ].map(s=>({...s,directory:join(root,'external')}))}));
    await rook('secrets','add','phone_key','--source','env:ROOK_PHONE_SAMPLE');
    await rook('daemon','start');
    started=true;
    const {base,health}=JSON.parse(await rook('--json','daemon','status'));
    assert.ok(health.store_root.includes('rook-integration-'));
    const opts={base,dir,device:'first',route:{id:'home',route:'phone',tokenFile}};
    const op={action:'submit',text:'Give a short answer',request:randomUUID()};
    const {id}=await worker(opts,op);
    assert.ok(id);
    assert.equal((await worker(opts,op)).id,id);
    assert.deepEqual(await worker(opts,{action:'list'}),[id]);
    await assert.rejects(worker({...opts,device:'other'},{action:'status',id}));
    let state;
    for(let i=0;i<24;i++){
      state=await worker(opts,{action:'status',id});
      if(state.work?.reply)break;
      await new Promise(ok=>setTimeout(ok,400));
    }
    assert.ok(state.work,JSON.stringify(state).slice(0,200));
    const result=await worker(opts,{action:'result',id});
    assert.ok(result.text.includes('Test result'),result.text.slice(0,100));
    console.log('Scoped submit, retry, status, result and receipt isolation OK');
    if(['queued','running','retry_wait'].includes(state.work.status)){
      await worker(opts,{action:'cancel',id,request:randomUUID()});
    }
    if(process.argv.includes('--peer')){
      const {stdout}=await exec(process.execPath,[require.resolve('electron/cli.js'),join(__dirname,'peer-smoke.cjs')],
        {env:{...env,ROOK_TEST_API:base},windowsHide:true,timeout:65000});
      assert.ok(stdout.includes('result OK'));
      console.log(stdout.trim());
    }
    const spaces=await configuration(config);
    Object.assign(process.env,{ROOK_HOME:root,ROOK_CONFIG_DIR:root});
    const space=spaces.get('work');
    await rook('memory','add','project-only-123');
    await rook('memory','add','global-456','--global');
    await remember(space,'project-note');
    const learned=await rook('mcp','call','spaces','space_remember',JSON.stringify({text:'saved via Rook MCP'}));
    assert.ok(learned.includes('work'),learned.slice(0,200));
    const unbound=await exec(cli,['-C',root,'mcp','ls'],{env,cwd:project,windowsHide:true,timeout:30000});
    assert.match(unbound.stdout,/rook-spaces.*\s0\s*$/);
    const personal=(...args)=>exec(cli,['-C',other,'mcp','call','spaces',...args],{env,windowsHide:true,timeout:30000});
    const note=await personal('space_remember',JSON.stringify({text:'personal-only'}));
    assert.ok(note.stdout.includes('personal'));
    assert.ok(!(await personal('space_search',JSON.stringify({query:''}))).stdout.includes('saved via Rook MCP'));
    assert.ok(!(await rook('mcp','call','spaces','space_search',JSON.stringify({query:''}))).includes('personal-only'));
    const recalled=await rook('mcp','call','spaces','space_search',JSON.stringify({query:'saved via Rook MCP'}));
    assert.ok(recalled.includes('saved via Rook MCP'),recalled.slice(0,200));
    const cmd=(query)=>new Promise((resolve,reject)=>{
      const child=execFile(process.execPath,[join(__dirname,'memory.mjs'),config,'work',cli],
        {env,cwd:project,windowsHide:true,timeout:10000},(error,out)=>error?reject(error):resolve(JSON.parse(out)));
      child.stdin.end(JSON.stringify({jsonrpc:'2.0',id:1,method:'tools/call',params:{name:'space_search',arguments:{query}}})+'\n');
    });
    const output=JSON.stringify(await cmd(''));
    assert.ok(output.includes('project-only-123') && output.includes('project-note') && !output.includes('global-456'),output.slice(0,160));
    const share=JSON.stringify(await snapshot(space,cli));
    assert.ok(share.includes('project-only-123') && !share.includes('global-456'));
    assert.equal(await receive(space,'peer',{space:'work',facts:[{text:'distributed-note',tags:[]}]}),1);
    assert.ok(JSON.stringify(await cmd('distributed-note')).includes('distributed-note'));
    await assert.rejects(snapshot(spaces.get('personal'),cli));
    await assert.rejects(receive(spaces.get('personal'),'peer',{space:'personal',facts:[]}));
    console.log('MCP project scope, global exclusion, peer retrieval and personal isolation OK');
  } finally {
    if(started)await rook('daemon','stop').catch(()=>{});
    server.closeAllConnections();server.close();
    await fs.unlink(tokenFile).catch(()=>{});
  }
}
run().catch(e=>{console.error(e.message.slice(-1600));process.exitCode=1;});
