// Run with a local 16 kHz WAV fixture containing Russian speech.
const {app}=require('electron');
const {start}=require('./main.cjs');
const {setTimeout:wait}=require('node:timers/promises');
const fs=require('node:fs'),path=require('node:path');
const assert=require('node:assert/strict');
const wav=fs.realpathSync(process.argv[2]);
app.commandLine.appendSwitch('use-fake-device-for-media-stream');
app.commandLine.appendSwitch('use-file-for-fake-audio-capture',wav+'%noloop');
app.setPath('userData',fs.mkdtempSync(path.join(require('node:os').tmpdir(),'rook-voice-test-')));
process.env.ROOK_DESKTOP_PORT='0';
async function until(test){
  for(let i=0;i<200;i++){if(await test())return;await wait(100);}
  throw Error('Timed out: '+test);
}
app.whenReady().then(async()=>{
  const win=await start({show:false,connect:false});
  const run=expr=>win.webContents.executeJavaScript(expr);
  await until(()=>run("!!document.querySelector('#dictate')"));
  await run("const draft=document.querySelector('#chat-input');draft.value='Начало конец';draft.setSelectionRange(6,6);draft.dispatchEvent(new Event('input'))");
  async function record(){
    await run("document.querySelector('#dictate').click()");
    await until(()=>win.getChildWindows().length);
    const child=win.getChildWindows()[0];
    const local=expr=>child.webContents.executeJavaScript(expr);
    await until(()=>!child.webContents.isLoading() && local("!!document.getElementById('finish')"));
    await wait(1800);
    const state=await local('document.body.innerText');
    assert.match(state,/Говорите/,state);
    return local;
  }
  let mic=await record();
  await mic("document.querySelector('#cancel').click()");
  await until(()=>!win.getChildWindows().length);
  assert.equal(await run('draft.value'),'Начало конец');
  mic=await record();
  await wait(5400);
  await mic("document.querySelector('#finish').click()");
  await until(()=>!win.getChildWindows().length);
  await until(()=>run("!document.querySelector('#dictate').disabled"));
  const text=await run('draft.value');
  assert.match(text,/^Начало .+[а-яё].+ конец$/i);
  console.log('Dictation into existing draft OK',text);
  app.exit(0);
}).catch(error=>{console.error(error);app.exit(1);});
