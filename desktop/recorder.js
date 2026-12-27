const pick=id=>document.getElementById(id);
const finish=pick('finish'),statusLine=pick('status'),level=pick('level'),lang=pick('lang');
const samples=new Int16Array(16000*120);
let stream,context,source,node,count=0,stopped=false;
function release(){
  stopped=true;
  if(node)node.port.onmessage=null;
  source?.disconnect();node?.disconnect();
  stream?.getTracks().forEach(track=>track.stop());
  context?.close().catch(()=>{});
}
function fail(message){
  release();
  level.value=0;
  statusLine.textContent=message;
  finish.disabled=false;
  finish.textContent='Повторить';
  finish.onclick=()=>location.reload();
}
async function complete(){
  if(stopped || finish.disabled)return;
  release();
  finish.disabled=lang.disabled=true;
  statusLine.textContent='Распознаю речь на этом компьютере…';
  level.removeAttribute('value');
  try{
    const error=await window.recorder.recognize(samples.slice(0,count),lang.value);
    if(error)fail(error);
  }catch{fail('Не удалось распознать речь.');}
}
finish.onclick=complete;
pick('cancel').onclick=()=>{release();window.recorder.cancel();};
window.addEventListener('pagehide',release);
window.addEventListener('keydown',e=>{
  if(e.key==='Escape')pick('cancel').click();
});
async function start(){
  stream=await navigator.mediaDevices.getUserMedia({audio:{channelCount:1},video:false});
  if(stopped)return release();
  stream.getAudioTracks()[0].onended=()=>{if(!stopped)fail('Микрофон отключён.');};
  context=new AudioContext({sampleRate:16000});
  await context.audioWorklet.addModule('pcm.js');
  await context.resume();
  if(stopped)return;
  source=context.createMediaStreamSource(stream);
  node=new AudioWorkletNode(context,'rook-pcm',{numberOfOutputs:0});
  statusLine.textContent='Говорите. Текст появится в черновике чата.';
  node.port.onmessage=({data})=>{
    if(stopped)return;
    let peak=0;
    for(const value of data){
      if(count===samples.length)break;
      peak=Math.max(peak,Math.abs(value));
      samples[count++]=Math.max(-32768,Math.min(32767,Math.round(value*32768)));
    }
    level.value=Math.max(level.value*.97,Math.min(1,peak*4));
    const seconds=Math.floor(count/16000);
    if(seconds>0)finish.disabled=false;
    document.querySelector('time').textContent=Math.floor(seconds/60)+':'+String(seconds%60).padStart(2,'0')+' / 2:00';
    if(count===samples.length)complete();
  };
  source.connect(node);
}
start().catch(e=>fail(e.name==='NotAllowedError'?'Разрешите доступ к микрофону в настройках конфиденциальности Windows.':
  e.name==='NotFoundError'?'Микрофон не найден. Подключите устройство и повторите.':'Не удалось начать запись ('+e.name+').'));
