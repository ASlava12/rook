// Local CPU inference. Only PCM samples cross the recorder IPC boundary.
const {execFile}=require('node:child_process');
const {join}=require('node:path');
const rate=16000;
function wave(samples){
  if(!(samples instanceof Int16Array) || samples.length<rate/3 || samples.length>120*rate)
    throw Error('Запишите от 1 до 120 секунд речи.');
  const bytes=samples.byteLength;
  const header=Buffer.alloc(44);
  header.write('RIFF'); header.writeUInt32LE(36+bytes,4);
  header.write('WAVEfmt ',8); header.writeUInt32LE(16,16);
  header.writeUInt16LE(1,20); header.writeUInt16LE(1,22);
  header.writeUInt32LE(rate,24); header.writeUInt32LE(rate*2,28);
  header.writeUInt16LE(2,32); header.writeUInt16LE(16,34);
  header.write('data',36); header.writeUInt32LE(bytes,40);
  return Buffer.concat([header,Buffer.from(samples.buffer,samples.byteOffset,bytes)]);
}
async function transcribe(dir,samples,language,signal){
  if(!['ru','auto','en'].includes(language))throw Error('Неизвестный язык');
  const audio=wave(samples);
  if(!samples.some(n=>Math.abs(n)>100))throw Error('Микрофон не уловил звук. Проверьте уровень записи.');
  const args=['-m','ggml-base.bin','-l',language,'-nt','-np','-otxt','-of','-','-f','-'];
  return new Promise((resolve,reject)=>{
    const child=execFile(join(dir,'whisper-cli.exe'),args,
      {cwd:dir,signal,timeout:180000,windowsHide:true,maxBuffer:512*1024,encoding:'utf8'},
      (error,out)=>{
        if(error)return reject(Error(error.killed?'Превышено время распознавания.':'Не удалось запустить Whisper Base. Проверьте установку модели.'));
        const text=out.trim().replace(/\s*\r?\n\s*/g,' ');
        if(!text)return reject(Error('Речь не распознана. Попробуйте ещё раз.'));
        resolve(text);
      });
    child.stdin?.on('error',()=>{}); // execFile reports failed launches and early exits.
    child.stdin?.end(audio);
  });
}
module.exports={wave,transcribe};
