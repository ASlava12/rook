const test=require('node:test');
const assert=require('node:assert/strict');
const fs=require('node:fs/promises');
const {join}=require('node:path');
const {tmpdir}=require('node:os');
const {bindings,projectFacts,receive,remember,snapshot}=require('./spaces.cjs');

async function fixture(t){
  const root=await fs.mkdtemp(join(tmpdir(),'rook-spaces-'));
  t.after(()=>fs.rm(root,{recursive:true,force:true}));
  const workspace=join(root,'project');
  await fs.mkdir(workspace);
  return {id:'team',mode:'local',workspace,directory:join(root,'data')};
}

test('reassigning a space never republishes its old local notes',async t=>{
  const item=await fixture(t);
  const bind=async changes=>(await bindings({spaces:[{...item,...changes}]})).get('team');
  const personal=await bind({});
  const secret=await remember(personal,'local fact');
  const shared=await bind({mode:'peer'});
  const other=join(item.directory,'..','other');
  await fs.mkdir(other);
  const moved=await bind({workspace:other});
  assert.equal(new Set([personal.directory,shared.directory,moved.directory]).size,3);
  assert.ok(await fs.stat(join(personal.directory,'notes',secret.id+'.json')));
  await assert.rejects(fs.stat(shared.directory),{code:'ENOENT'});
  await assert.rejects(snapshot(personal,'missing'),/not shared/);
  await assert.rejects(receive(personal,'other',{space:'team',facts:[]}),/not shared/);
  await assert.rejects(receive(shared,'other',{space:'foreign',facts:[]}),/Wrong space/);
});

test('one project cannot be accidentally bound twice or store notes inside itself',async t=>{
  const item=await fixture(t);
  await assert.rejects(bindings({spaces:[item,{...item,id:'another',mode:'peer'}]}),/Duplicate workspace/);
  await assert.rejects(bindings({spaces:[{...item,directory:item.workspace}]}),/outside/);
});

test('a project alias cannot hide a nested memory directory',async t=>{
  const item=await fixture(t);
  const alias=join(item.directory,'..','alias');
  await fs.symlink(item.workspace,alias,process.platform==='win32'?'junction':'dir');
  const nested={...item,directory:join(alias,'missing','notes')};
  await assert.rejects(bindings({spaces:[nested]}),/outside/);
  await assert.rejects(fs.stat(nested.directory),{code:'ENOENT'});
});

test('exclude global, ancestor and descendant facts',async t=>{
  const {workspace}=await fixture(t);
  const rows=[{kind:'global'},...[workspace,join(workspace,'..'),join(workspace,'src')].map(path=>({kind:'project',path}))]
    .map((scope,i)=>({scope,text:String(i),tags:[]}));
  assert.deepEqual(projectFacts(rows,workspace).map(f=>f.text),['1']);
});
