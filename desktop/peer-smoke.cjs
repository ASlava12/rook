// Two independent Chromium profiles over real WebRTC and a local PeerServer.
const {app,BrowserWindow}=require('electron');
const {PeerServer}=require('peer');
const path=require('node:path');
const fs=require('node:fs');
const assert=require('node:assert/strict');
const {setTimeout:wait}=require('node:timers/promises');
app.setPath('userData',fs.mkdtempSync(path.join(require('node:os').tmpdir(),'rook-peer-')));
const js=(win,code)=>win.webContents.executeJavaScript(code);
async function until(win,expr) {
  for(let i=0;i<180;i++){if(await js(win,expr))return;await wait(100);}
  throw Error(expr+' • '+await js(win,'document.body.innerText.slice(0,600)'));
}
async function run(){
  const server=await new Promise(ok=>PeerServer({host:'127.0.0.1',port:0},ok));
  const port=server.address().port;
  const windows=[];
  const dir=app.getPath('userData');
  const base=process.env.ROOK_TEST_API;
  if(base)assert.match(base,/^http:\/\/127\.0\.0\.1:\d+$/);
  process.env.ROOK_SPACES=path.join(dir,'spaces.json');
  fs.writeFileSync(process.env.ROOK_SPACES,JSON.stringify({
    workers:[{id:'demo',route:'phone',tokenFile:base?path.join(process.env.ROOK_HOME,'phone.txt'):path.join(dir,'absent')}],
    spaces:[{id:'private',mode:'local',directory:path.dirname(dir),workspace:dir}]
  }));
  require('./devices.cjs')(base,'unused',false)();
  const desktop=BrowserWindow.getAllWindows()[0];
  const phone=new BrowserWindow({show:false,webPreferences:{partition:'isolated-phone',backgroundThrottling:false}});
  await phone.loadFile(path.join(__dirname,'Rook Phone.html'));
  await until(desktop,"document.querySelector('#config')?.textContent.includes('demo')");
  for(const w of [desktop,phone]){
    w.webContents.on('console-message',e=>{if(e.level==='error')console.error(e.message.slice(0,220));});

    await js(w,"$('signal').value='127.0.0.1';$('port').value='"+port+"';$('stun').value='stun:127.0.0.1:9';$('online').click()");
    await until(w,'!document.getElementById("mine").hidden');
    windows.push(w);
  }
  const [a,b]=windows;
  const dialog=require('electron').dialog;
  const local=fs.mkdtempSync(path.join(require('node:os').tmpdir(),'rook-private-'));
  const storage=fs.mkdtempSync(path.join(require('node:os').tmpdir(),'rook-data-'));
  const picks=[local,storage];
  dialog.showOpenDialog=async()=>({filePaths:[picks.shift()]});
  dialog.showMessageBox=async()=>({response:1});
  await js(a,"$('space-name').value='personal';$('personal').click()");
  await until(a,"$('projects').textContent.includes('personal')");
  await js(a,"const row=$('projects').lastChild;row.querySelector('textarea').value='Local test note';row.querySelectorAll('button')[1].click()");
  await until(a,"$('projects').textContent.includes('Saved in personal')");
  const saved=await require('./spaces.cjs').configuration(process.env.ROOK_SPACES);
  assert.equal(fs.readdirSync(path.join(saved.get('personal').directory,'notes')).length,1);
  const id=await js(a,"$('enroll').click(); $('mine').textContent");
  await js(b,"$('target').value='"+id+"';$('connect').click()");
  for(const w of windows)await until(w,'document.querySelector("#devices article, #devices section")');
  assert.equal(await js(a,'[...open.keys()][0]'),await js(b,'fingerprint(certificate)'));
  assert.equal(await js(b,'[...open.keys()][0]'),await js(a,'fingerprint(certificate)'));
  for(const w of windows)await js(w,"document.querySelector('#devices button.primary').click()");
  await js(b,"document.querySelector('#devices button.primary').click()");
  await until(b,'document.body.innerText.includes("No shared routes available")');
  const fp=await js(b,'fingerprint(certificate)');
  const host=code=>js(a,"window.deviceHost.call("+code+")");
  await assert.rejects(host("'approve',{scope:'memory',fp:'"+fp+"'}"));
  await js(a,"[...document.querySelectorAll('#devices button')].find(x=>x.textContent==='Grant tasks').click()");
  await until(a,"window.deviceHost.call('grants',{fp:'"+fp+"'}).then(g=>g.includes('tasks'))");
  await js(b,"document.querySelector('#devices button.primary').click()");
  await until(b,'document.body.innerText.includes("No jobs from this device.")');
  if(base){
    await js(b,"document.querySelector('#devices textarea').value='Give a short answer';[...document.querySelectorAll('button')].find(x=>x.textContent==='Start task').click()");
    await until(b,"[...document.querySelectorAll('button')].some(x=>x.textContent==='Status')");
    for(let i=0;i<20;i++){
      await js(b,"[...document.querySelectorAll('button')].find(x=>x.textContent==='Status').click()");
      await wait(400);
      if(await js(b,"document.querySelector('#devices pre').textContent.includes('Test result')"))break;
    }
    const info=await js(b,"document.querySelector('#devices pre').textContent");
    if(!info.includes('Test result'))throw Error(info.slice(0,1000));
    await js(b,"[...document.querySelectorAll('button')].find(x=>x.textContent==='Result').click()");
    await until(b,"document.querySelector('#devices pre').textContent.trim()==='Test result'");
    console.log('Phone -> WebRTC -> scoped rookd task -> result OK');
  }
  await js(a,"[...document.querySelectorAll('#known button')].find(x=>x.textContent==='Forget').click()");
  await until(b,'open.size===0');
  assert.deepEqual(await host("'grants',{fp:'"+fp+"'}"),[]);
  await windows[0].webContents.reload();
  await wait(1000);
  await js(a,"$('signal').value='127.0.0.1';$('port').value='"+port+"';$('stun').value='stun:127.0.0.1:9';$('online').click()");
  await until(a,"!$('mine').hidden");
  assert.equal(await js(a,"$('mine').textContent"),id);
  console.log('Direct WebRTC certificate binding, catalog and device restart OK');
  app.exit(0);
}
app.whenReady().then(run).catch(e=>{console.error(e);app.exit(1);});
