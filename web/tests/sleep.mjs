import test from 'node:test';
import assert from 'node:assert/strict';
import {groups} from '../dist/sleep.js';
test('age never marks a note for removal, use and review postpone it',()=>{
  const note=(id,extra={})=>({fact:{id,created_at:1},...extra});
  const now=10000000;
  const g=groups({now,rows:[note('a'),note('b',{last_used:now}),note('c',{reviewed:now}),
    note('d',{proposal:{decision:'delete'}}),note('e',{proposal:{decision:'keep'}}),
    note('f',{fact:{id:'f',created_at:1,pinned:true}})]},30);
  assert.deepEqual(Object.fromEntries(Object.entries(g).map(([k,v])=>[k,v.map(x=>x.fact.id)])),
    {ready:['a'],review:['e'],delete:['d'],pinned:['f'],recent:['c','b']});
});
