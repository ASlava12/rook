// A project archive is a set of immutable texts. Never replay a peer's
// commands, pin state, deletion choices, paths or model instructions.
const {join}=require('node:path');
const spaces=require('./spaces.cjs');
const file=space=>join(space.directory,'archive-v1.json');
const limit=8*1024*1024;
const writers=new Map();
const keyOf=row=>spaces.digest([row.kind,row.text]);

function union(...sets){
  const merged=new Map();
  for(const rows of sets){
    if(!Array.isArray(rows)||rows.length>10000)throw Error('Invalid archive size');
    for(const row of rows){
      if(!['note','answer'].includes(row?.kind)||typeof row.text!=='string'||!row.text.trim()||
         Buffer.byteLength(row.text)>65536)throw Error('Invalid archive entry');
      const clean={kind:row.kind,text:row.text.trim()};
      merged.set(keyOf(clean),clean);
    }
  }
  if(merged.size>10000)throw Error('Archive exceeds 10000 entries');
  const records=[...merged.keys()].sort().map(k=>merged.get(k));
  if(Buffer.byteLength(JSON.stringify(records))>limit-1024)throw Error('Archive exceeds 8 MiB');
  return records;
}
async function archive(space){
  spaces.shared(space);
  try{return union(await spaces.readFile(file(space)));}
  catch(e){if(e.code==='ENOENT')return [];throw e;}
}
async function merge(space,snapshot){
  spaces.shared(space);
  if(snapshot?.version!==1||snapshot.space!==space.id)throw Error('Wrong project or format');
  const updates=union(snapshot.records);
  const path=file(space);
  const write=(writers.get(path)||Promise.resolve()).catch(()=>{}).then(async()=>{
    const old=await archive(space), records=union(old,updates);
    if(records.length!==old.length)await spaces.save(path,records);
    return records.length-old.length;
  });
  writers.set(path,write);
  try{return await write;}finally{if(writers.get(path)===write)writers.delete(path);}
}
async function snapshot(space,cli){
  const notes=await spaces.snapshot(space,cli);
  const records=union(await archive(space),notes.facts.map(f=>({kind:'note',text:f.text})));
  return {version:1,space:space.id,records};
}
async function daemonJSON(base,path,body){
  const res=await fetch(new URL(path,base),{redirect:'error',signal:AbortSignal.timeout(20000),
    ...(body?{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(body)}:{})});
  if(!res.ok)throw Error('Rook returned HTTP '+res.status);
  return res.json();
}
async function adopt(space,base,id){
  const entry=(await archive(space)).find(row=>keyOf(row)===id);
  if(!entry)throw Error('Reload the archive');
  const result=await daemonJSON(base,'/api/memory/add',{workspace:space.workspace,text:entry.text,exact_project:true});
  if(result.learned?.learned==='scoped_elsewhere')throw Error('Stored in another scope');
  return result.id;
}
async function publish(space,base,session,seq,confirm){
  spaces.shared(space);
  if(!/^[A-Z0-9]{26}$/.test(session))throw Error('Invalid session');
  const list=await daemonJSON(base,'/api/sessions');
  if(!list.items.some(s=>s.id===session&&s.workspace===space.workspace))throw Error('Wrong project');
  const saved=await daemonJSON(base,'/api/sessions/'+session+'/last-answer');
  if(saved.truncated||!saved.text?.trim()||(seq!=null&&saved.seq!==seq))throw Error('Answer changed or incomplete');
  if(!await confirm(saved.text))return false;
  await merge(space,{space:space.id,version:1,records:[{kind:'answer',text:saved.text}]});
  return true;
}
async function answers(space,base){
  spaces.shared(space);
  const list=await daemonJSON(base,'/api/sessions');
  return list.items.filter(s=>s.workspace===space.workspace).map(({id,title})=>({id,title}));
}
module.exports={answers,union,snapshot,archive,merge,adopt,keyOf,publish};
