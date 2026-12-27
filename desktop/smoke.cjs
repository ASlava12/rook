const {app} = require('electron');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {start} = require('./main.cjs');
const delay = ms => new Promise(resolve=>setTimeout(resolve,ms));
async function until(test) {
  for (let i=0;i<100;i++) {if(await test())return;await delay(100);}
  throw Error('Timed out waiting for '+test.toString());
}
process.env.ROOK_DESKTOP_PORT='0';
app.setPath('userData',fs.mkdtempSync(path.join(os.tmpdir(),'rook-desktop-')));
app.whenReady().then(async()=>{
  const win=await start({show:false,connect:process.env.ROOK_TEST_DAEMON==="1"});
  const run=source=>win.webContents.executeJavaScript(source);
  const capture=async name=>{
    if(!process.env.ROOK_DESKTOP_SHOTS)return;
    await delay(400);
    const frame=await win.webContents.capturePage();
    fs.writeFileSync(path.join(process.env.ROOK_DESKTOP_SHOTS,name+'.png'),frame.toPNG());
  };
  await until(()=>run('!!document.querySelector("#chat-input")'));
  if (process.env.ROOK_TEST_DAEMON==="1") await until(()=>run('document.querySelector("#chat-connection")?.hidden'));
  await capture('home');
  await run('document.querySelector("#devices-open").click()');
  const devices=require('electron').BrowserWindow.getAllWindows().find(w=>w!==win);
  assert.ok(devices);
  await until(async()=>!devices.webContents.isLoading() && devices.webContents.executeJavaScript(
    "document.querySelector('#config')?.textContent.includes('spaces.json')"));
  devices.close();
  assert.equal(await run('typeof window.localShell'),'undefined');
  await run('document.querySelector("#modules-open").click()');
  await capture('modules');
  await run('document.querySelector(".tile").click()');
  const draft=await run(`(()=>{
    const input=document.querySelector('textarea[aria-label="Input"]');
    input.value='{"ok":true}';input.dispatchEvent(new Event('input'));
    document.querySelector('.studio section button').click();
    document.querySelector('.studio .primary').click();
    return document.querySelector('#chat-input').value;
  })()`);
  assert.deepEqual(JSON.parse(draft),{ok:true});
  await run('document.querySelector("#modules-open").click()');
  const example = fs.readFileSync(path.join(__dirname,'example-local.json'),'utf8');
  await run(`(async()=>{
    const file=document.querySelector('.studio input[type=file]');
    const dt=new DataTransfer();
    dt.items.add(new File([${JSON.stringify(example)}],'local.json',{type:'application/json'}));
    file.files=dt.files;
    await file.onchange();
  })()`);
  assert.ok(await run('document.querySelector(".studio").textContent.includes("Extract IDs")'));
  await run('document.querySelector(".studio").close()');
  await run('document.querySelector("#local-terminal").click()');
  const term=win.contentView.children.find(v=>v.webContents!==win.webContents).webContents;
  const local=source=>term.executeJavaScript(source);
  await until(()=>local("running"));
  await delay(1200);
  await local('window.localShell.send("input","echo rook-test-9241\\r")');
  const contents=()=>local('Array.from({length:term.buffer.active.length},(_,i)=>term.buffer.active.getLine(i).translateToString(true)).join("\\n")');
  await until(async()=> (await contents()).split('\n').some(line=>line.trim()==='rook-test-9241'));
  await capture('dock');
  await local("term.select(0,0,Math.min(term.cols,50))");
  await local("document.querySelector('#ask').click()");
  await until(()=>run('document.querySelector("#chat-input").value.includes("Explain this terminal output")'));
  await run('document.querySelector("#local-terminal").click()');
  await until(()=>run('document.querySelector("#local-terminal").getAttribute("aria-pressed")==="true"'));
  await local('window.localShell.send("input","exit\\r")');
  await until(()=>local("!running"));
  await local('document.querySelector("#hide").click()');
  await until(()=>run('document.querySelector("#local-terminal").getAttribute("aria-pressed")==="false"'));
  console.log('Desktop draft, isolation, PTY I/O and dock OK');
  win.close();
}).catch(e=>{console.error(e);app.exit(1);});
