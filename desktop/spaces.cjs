// Operator-owned bindings. Neither the model nor the peer selects a filesystem path.
const fs = require('node:fs/promises');
const path = require('node:path');
const {randomUUID,createHash} = require('node:crypto');
const {promisify}=require('node:util');
const exec=promisify(require('node:child_process').execFile);
const name=/^[A-Za-z0-9_-]{1,48}$/;
const same=(a,b)=>typeof a==='string' && path.isAbsolute(a) && path.relative(path.toNamespacedPath(a),path.toNamespacedPath(b))==='';
const digest=value=>createHash('sha256').update(JSON.stringify(value)).digest('hex');
const maxBytes=8*1024*1024;

async function readFile(file) {
  const stat=await fs.lstat(file);
  if(!stat.isFile() || stat.size>maxBytes) throw Error('Invalid memory file');
  return JSON.parse(await fs.readFile(file,'utf8'));
}
async function save(file, value) {
  const text=JSON.stringify(value);
  if(Buffer.byteLength(text)>maxBytes)throw Error('Memory snapshot exceeds 8 MiB');
  await fs.mkdir(path.dirname(file),{recursive:true,mode:0o700});
  const tmp=file+'.'+randomUUID()+'.tmp';
  await fs.writeFile(tmp,text,{flag:'wx',mode:0o600});
  await fs.rename(tmp,file);
}
function fact(f) {
  if(typeof f?.text!=='string' || !f.text.trim() || f.text.length>65536 ||
     !Array.isArray(f.tags) || f.tags.length>64 || f.tags.some(t=>typeof t!=='string'||t.length>256))
    throw Error('Invalid memory fact');
  return {text:f.text,tags:f.tags,pinned:f.pinned===true,created_at:Number.isSafeInteger(f.created_at)?f.created_at:0};
}
function projectFacts(rows, workspace) {
  return rows.filter(x=>x.scope?.kind==='project' && same(x.scope.path,workspace)).map(fact);
}
async function configuration(file) {
  if (!file || !path.isAbsolute(file)) throw Error('Set ROOK_SPACES to an absolute operator config file');
  return bindings(await readFile(file));
}
// Normalize both sides of the containment check. Windows short names and
// symlinked temp directories may otherwise appear to be separate projects.
// The storage directory need not exist until the first note is written.
async function storagePath(directory) {
  const missing=[];
  for (;;) {
    try {
      await fs.lstat(directory);
    } catch (error) {
      const parent=path.dirname(directory);
      if (error.code!=='ENOENT'||parent===directory) throw error;
      missing.unshift(path.basename(directory));
      directory=parent;
      continue;
    }
    // Fail closed on dangling links and inaccessible directories.
    return path.join(await fs.realpath(directory),...missing);
  }
}
async function bindings(raw) {
  if (!Array.isArray(raw.spaces)||raw.spaces.length>32) throw Error('Invalid spaces');
  const spaces=new Map();
  for(const item of raw.spaces) {
    if(typeof item.id!=='string'||!name.test(item.id)||spaces.has(item.id)||!path.isAbsolute(item.workspace) ||
       !path.isAbsolute(item.directory)|| !['local','peer'].includes(item.mode))
      throw Error('Invalid or duplicate space');
    const workspace=await fs.realpath(item.workspace);
    if([...spaces.values()].some(s=>same(s.workspace,workspace)))throw Error('Duplicate workspace binding');
    const directory=await storagePath(path.join(item.directory,item.id,digest([workspace,item.mode])));
    const relative=path.relative(workspace,directory);
    if (!relative.startsWith('..'+path.sep) && relative!=='..' && !path.isAbsolute(relative))
      throw Error('Store external memory outside the project');
    spaces.set(item.id,{id:item.id,mode:item.mode,workspace,directory});
  }
  return spaces;
}
async function owned(space,cli) {
  const {stdout}=await exec(cli,['-C',space.workspace,'--json','memory','ls'],
    {maxBuffer:maxBytes,timeout:15000,windowsHide:true,cwd:__dirname});
  const rows=projectFacts(JSON.parse(stdout),space.workspace);
  const local=await files(space,'notes');
  return rows.concat(local.map(fact));
}
async function files(space,kind) {
  const base=path.join(space.directory,kind);
  let names;
  try {names=await fs.readdir(base);} catch(e){if(e.code==='ENOENT')return [];throw e;}
  const values=[];
  let total=0;
  for(const file of names.sort()){
    if(!/^[a-f0-9]{64}\.json$/.test(file))continue;
    const value=await readFile(path.join(base,file));
    total+=Buffer.byteLength(JSON.stringify(value));
    if(total>maxBytes)throw Error('Memory cache too large');
    values.push(value);
  }
  return values;
}
async function remember(space,text,tags=[]) {
  const record=fact({text,tags,created_at:Math.floor(Date.now()/1000)});
  const id=digest([record.text,record.tags]);
  await save(path.join(space.directory,'notes',id+'.json'),record);
  return {id,space:space.id};
}
function shared(space) {
  if(!space||space.mode!=='peer')throw Error('Space not shared');
}
async function snapshot(space,cli) {
  shared(space);
  const facts=await owned(space,cli);
  if(Buffer.byteLength(JSON.stringify(facts))>maxBytes)throw Error('Snapshot too large');
  return {space:space.id,facts};
}
async function receive(space,device,snapshot) {
  shared(space);
  if(snapshot?.space!==space.id||!Array.isArray(snapshot.facts))throw Error('Wrong space');
  const facts=snapshot.facts.map(fact);
  await save(path.join(space.directory,'replicas',digest(device)+'.json'),{facts});
  return facts.length;
}
async function search(space,query,cli) {
  if(typeof query!=='string'||query.length>1000)throw Error('Invalid query');
  const sources=[{facts:await owned(space,cli)}];
  if(space.mode==='peer') sources.push(...await files(space,'replicas'));
  const words=query.toLowerCase().split(/\s+/).filter(Boolean).slice(0,20);
  const results=new Map();
  for (const [i,source] of sources.entries())for(const row of source.facts) {
    const f=fact(row);
    const id=digest([f.text,f.tags]);
    const haystack=(f.text+' '+f.tags.join(' ')).toLowerCase();
    const score=words.filter(w=>haystack.includes(w)).length;
    if((score||!words.length)&&!results.has(id))results.set(id,{id,score,origin:i?'replica':'local',text:f.text.slice(0,2000),truncated:f.text.length>2000});
  }
  return [...results.values()].sort((a,b)=>b.score-a.score).slice(0,8);
}
module.exports={bindings,configuration,projectFacts,remember,search,snapshot,receive,shared,save,readFile,digest};
