// Only scoped Rook Agent API operations are exposed. A device never receives
// the worker token, a daemon URL, general session history or shell access.
const fs=require('node:fs/promises');
const path=require('node:path');
const {digest,save,readFile}=require('./spaces.cjs');
const name=/^[A-Za-z0-9_-]{1,48}$/;
const writes=new Set(['submit','message','cancel']);
async function catalog(file) {
  const {workers=[]}=await readFile(file);
  if(!Array.isArray(workers)||workers.length>16)throw Error('Invalid worker list');
  const map=new Map();
  for(const w of workers){
    if(![w.id,w.route].every(k=>typeof k==='string' && name.test(k))||map.has(w.id)||!path.isAbsolute(w.tokenFile))
      throw Error('Invalid worker');
    map.set(w.id,w);
  }
  return map;
}
async function load(file) {
  try{return await readFile(file);}catch(e){if(e.code==='ENOENT')return [];throw e;}
}
async function worker({base,dir,device,route},op) {
  const {action,id,request,text,source,offset}=op;
  const file=path.join(dir,'receipts',digest([device,route.id,route.route,route.tokenFile])+'.json');
  const ids=await load(file);
  if(action==='list')return ids;
  if(!['submit','status','message','cancel','result'].includes(action))throw Error('Unsupported action');
  if(action!=='submit'&&!ids.includes(id))throw Error('Unknown task');
  const operation={action};
  if(action!=='submit')operation.id=id;
  if(action==='submit'||action==='message'){
    if(typeof text!=='string'||!text.trim()||text.length>8000)throw Error('Invalid message');
    operation.text=text;
  }
  if(action==='result' && offset){
    if(typeof source!=='string'||!Number.isSafeInteger(offset)||offset<0) throw Error('Invalid page');
    Object.assign(operation,{offset,source});
  }
  const body={operation};
  if(writes.has(action)){
    if(typeof request!=='string'||!name.test(request))throw Error('Invalid request');
    body.request=digest([device,request]);
  }
  const token=(await fs.readFile(route.tokenFile,'utf8')).trim();
  if(!token) throw Error('Missing credential');
  const response=await fetch(new URL('/api/agent/'+route.route,base),{
    method:'POST',redirect:'error',signal:AbortSignal.timeout(20000),
    headers:{'Content-Type':'application/json','Authorization':'Bearer '+token},
    body:JSON.stringify(body)
  });
  if(!response.ok)throw Error('Worker returned HTTP '+response.status);
  const answer=await response.json();
  if(answer.protocol!=='rook-agent-api-v1'||!answer.result)throw Error('Invalid worker response');
  if(action==='submit'){
    if(typeof answer.result.id!=='string')throw Error('Missing receipt');
    const latest=await load(file);
    await save(file,[answer.result.id,...latest.filter(x=>x!==answer.result.id)].slice(0,100));
  }
  return answer.result;
}
module.exports={worker,catalog};
