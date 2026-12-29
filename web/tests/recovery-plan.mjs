import test from 'node:test';
import assert from 'node:assert/strict';
import {parsePlan,reviewKey,reviewQuestion} from '../dist/recovery-plan.js';
const receipts=['delegate','run_command'].map((tool,i)=>({
  session:String(i),status:'interrupted',task:'тест'.repeat(1000),background:[],
  unknown:[{tool,id:String(i),arguments:'∑'.repeat(2048)}]
}));
const reply=rows=>({status:'complete',answer:JSON.stringify(rows)});
const rows=[0,1].map(index=>({index,action:'recheck',reason:'No saved result'}));
test('recovery bounds evidence and requires a choice for opaque commands',()=>{
  assert.ok(Buffer.byteLength(reviewQuestion(receipts))<=8192);
  assert.deepEqual(parsePlan(reply(rows),receipts).map(r=>[r.owner,r.action]),[['0','recheck'],['1','ask']]);
  assert.notEqual(reviewKey(receipts),reviewKey(receipts.toReversed()));
});
test('failed or ambiguous review cannot authorize a continuation',()=>{
  for(const r of [{status:'failed'},reply([]),reply([rows[0],rows[0]]),reply([{...rows[0],action:'execute'},rows[1]])])
    assert.throws(()=>parsePlan(r,receipts));
});
