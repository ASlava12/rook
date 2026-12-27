const test=require('node:test');
const assert=require('node:assert/strict');
const {wave,transcribe}=require('./whisper.cjs');
test('Whisper receives 16 kHz mono PCM, without adjacent samples',()=>{
  const data=new Int16Array(16002);
  data.set([123,456],0);
  const bytes=wave(data.subarray(1,16001));
  assert.equal(bytes.length,32044);
  assert.equal(bytes.toString('ascii',0,4),'RIFF');
  assert.equal(bytes.readUInt32LE(24),16000);
  assert.equal(bytes.readUInt16LE(22),1);
  assert.equal(bytes.readUInt16LE(34),16);
  assert.equal(bytes.readUInt32LE(40),32000);
  assert.equal(bytes.readInt16LE(44),456);
});
test('Reject empty, excessive or silent captures before invoking Whisper',async()=>{
  for(const sample of [null,[],new Int16Array(0),new Int16Array(16000*120+1)])
    assert.throws(()=>wave(sample));
  await assert.rejects(transcribe('',new Int16Array(16000),'ru'),/Микрофон/);
  await assert.rejects(transcribe('',new Int16Array(16000),'--help'),/язык/);
});
