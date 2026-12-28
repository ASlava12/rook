const test=require('node:test');
const assert=require('node:assert/strict');
const fs=require('node:fs/promises');
const {join}=require('node:path');
const {tmpdir}=require('node:os');
const {merge,archive,union}=require('./replication.cjs');
const note=text=>({kind:'note',text});
const pack=(...records)=>({version:1,space:'demo',records});
test('archive union is commutative, idempotent and preserves divergent versions',()=>{
  const a=[note('port 80'),note('shared')],b=[note('shared'),note('port 8080')];
  assert.deepEqual(union(a,b,a),union(b,a));
  assert.equal(union(a,b).length,3);
  assert.deepEqual(union([{...note('hello'),pinned:true,scope:'global'}]),[note('hello')]);
  assert.throws(()=>union([{kind:'command',text:'not a note'}]));
});
test('overlapping peer transfers preserve both writers, reject partial data and isolate projects',async t=>{
  const directory=await fs.mkdtemp(join(tmpdir(),'archive-'));
  t.after(()=>fs.rm(directory,{recursive:true,force:true}));
  const space={directory,id:'demo',mode:'peer'};
  await Promise.all(['one','two','three'].map(text=>merge(space,pack(note(text)))));
  assert.equal(await merge(space,pack(note('two'))),0);
  await assert.rejects(merge(space,{...pack(note('foreign')),space:'other'}));
  await assert.rejects(merge({...space,mode:'local'},pack(note('no'))));
  await assert.rejects(merge(space,pack(note('partial'),note('x'.repeat(65537)))));
  assert.equal((await archive(space)).length,3);
});
