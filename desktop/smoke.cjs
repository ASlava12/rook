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
  if(process.env.ROOK_DESKTOP_SHOTS)win.showInactive();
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
  await until(()=>win.contentView.children.some(v=>v.webContents!==win.webContents));
  const term=win.contentView.children.find(v=>v.webContents!==win.webContents).webContents;
  const local=source=>term.executeJavaScript(source);
  await until(()=>local("current?.running"));
  await delay(1200);
  await local('current.term.input("echo rook-test-9241\\r")');
  const contents=()=>local('Array.from({length:current.term.buffer.active.length},(_,i)=>current.term.buffer.active.getLine(i).translateToString(true)).join("\\n")');
  await until(async()=> (await contents()).split('\n').some(line=>line.trim()==='rook-test-9241'));
  await capture('dock');
  await local("current.term.selectAll()");
  await local("document.querySelector('#ask').click()");
  await until(()=>run('!!document.querySelector("#terminal-clips details")'));
  assert.ok(await run('document.querySelector("#terminal-clips pre").textContent.includes("rook-test-9241")'));
  assert.equal(await run('document.querySelector("#chat-input").value'),draft);
  const dock=mode=>until(()=>run('document.querySelector("#view").dataset.dock==="'+mode+'"'));
  await dock('right');
  const box=()=>run('document.querySelector(".composer-card").offsetHeight');
  const height=await box();
  await run('document.querySelector(".composer-more").click()');
  await delay(120);
  assert.equal(await box(),height);
  assert.ok(await run('document.querySelector("#composer-options").matches(":popover-open")'));
  await capture('options');
  await run('document.querySelector("#composer-options").hidePopover()');
  await local("command('new')");
  await until(()=>local("tabs.length===2 && current.running"));
  assert.ok(!(await contents()).includes('rook-test-9241'));
  await local("command('prev')");
  assert.ok((await contents()).includes('rook-test-9241'));
  async function checkDetails() {
    await run('document.querySelector("#inspector-toggle").click()');
    await until(()=>run('document.querySelector("#view").dataset.dock!=="maximized"'));
    for(const wide of [false,true]){
      if(wide)await run(`document.querySelector('[aria-label="Expand session details"]').click()`);
      const [x,y,w,h,top,right,bottom,visible]=await run(`(()=>{
        const view=document.querySelector('#view').getBoundingClientRect();
        const panel=document.querySelector('.inspector');
        const rect=panel.getBoundingClientRect();
        return [rect.left,rect.top,rect.width,rect.height,view.top,view.right,view.bottom,panel.checkVisibility()];
      })()`);
      assert.ok(visible&&w>0&&h>0&&y>=top&&x+w<=right+1&&y+h<=bottom+1,
        'Session details outside chat '+JSON.stringify({x,y,w,h,top,right,bottom}));
    }
    await capture('details-'+await run('document.querySelector("#view").dataset.dock'));
    await run(`document.querySelector('[aria-label="Close session details"]').click()`);
  }
  await checkDetails();
  const raw='whether the goal was met could not be settled: '+('[TOOL_CALLS]read_result[ARGS]{"limit":1024}').repeat(6);
  const check=await run(`(async()=>{
    const {checkSummary,disclosure,turnDetails}=await import('./turn-summary.js');
    const text=${JSON.stringify(raw)};
    const row=disclosure(checkSummary(text),text);
    const files=turnDetails({steps:4,files_changed:['a','b','c','d','e','f'],input_tokens:1234,output_tokens:42});
    document.querySelector('#stream').append(row,files);
    const hidden=!row.open&&!files.open;
    row.querySelector('summary').click();files.querySelector('summary').click();
    const result=[hidden,row.open,files.open,row.querySelector('summary').textContent,row.querySelector('pre').textContent,files.querySelector('pre').textContent];
    row.remove();files.remove();
    return result;
  })()`);
  assert.deepEqual(check.slice(0,5),[true,true,true,'Goal unverified · 6 read_result requests',raw]);
  assert.ok(check[5].includes('f\n1234 tokens in · 42 out'));
  for(const mode of ['bottom','maximized','right']){
    await local('command("'+mode+'")');
    await dock(mode);
    await capture(mode);
    if(mode!=='right')await checkDetails();
    if(process.env.ROOK_DESKTOP_SHOTS)fs.writeFileSync(path.join(process.env.ROOK_DESKTOP_SHOTS,mode+'-pty.png'),(await term.capturePage()).toPNG());
  }
  await local("command('hide')");
  await dock('hidden');
  await run('document.querySelector("#local-terminal").click()');
  await dock('right');
  assert.ok((await contents()).includes('rook-test-9241'));
  // Changing conversation in the same folder must never reuse the other PTY.
  const hash=await run('location.hash');
  await run("location.hash='#chat?session=01ARZ3NDEKTSV4RRFFQ69G5FAV&workspace='+encodeURIComponent(document.querySelector('#workspace-location').title)");
  await dock('hidden');
  await until(()=>run('!!document.querySelector("#chat-input") && !document.querySelector("#terminal-clips details")'));
  assert.equal(win.contentView.children.filter(v=>v.webContents!==win.webContents).length,1);
  await run('document.querySelector("#local-terminal").click()');
  await dock('right');
  const other=win.contentView.children.find(v=>v.webContents!==win.webContents&&v.webContents!==term).webContents;
  await until(()=>other.executeJavaScript('current?.running'));
  assert.equal(await other.executeJavaScript('tabs.length'),1);
  await run('location.hash='+JSON.stringify(hash));
  await until(()=>run('!!document.querySelector("#terminal-clips details")'));
  await dock('right');
  assert.ok((await contents()).includes('rook-test-9241'));
  if(process.platform!=='win32'){
    await delay(250);
    await local('current.term.input("stty size\\r")');
    await until(async()=> (await contents()).split('\n').includes(await local('current.term.rows+" "+current.term.cols')));
  }
  if(process.env.ROOK_TERMINAL_STRESS){
    await local("command('auto')");
    for(const [w,h] of [[800,600],[1024,768],[1280,800],[1440,900],[1512,982],[1920,1080],[2048,1182],[2560,1440],[3440,1440],[3840,2160]]){
      win.setContentSize(w,h);
      await delay(240);
      const measured=await run(`(()=>{
        const rect=s=>document.querySelector(s).getBoundingClientRect();
        return [innerWidth,innerHeight,rect('#view').width,rect('#view').height,rect('#send').right<=rect('#view').right,rect('#send').bottom<=rect('#view').bottom,document.querySelector('#view').dataset.dock];
      })()`);
      console.log('Layout',JSON.stringify(measured));
      assert.ok(measured[4]&&measured[5]);
    }
    win.setContentSize(1360,880);
    await delay(300);
    await local("for(let i=0;i<8;i++)create()");
    await until(()=>local('tabs.length===10&&tabs.every(t=>t.running)'));
    await local('current.term.input("seq -f %.0f 1 1000000\\r")');
    await local("command('prev');command('bottom');command('hide')");
    await dock('hidden');
    await run('document.querySelector("#local-terminal").click()');
    await local("command('next');command('right')");
    for(let i=0;i<120&&!((await contents()).includes('\n1000000\n'));i++)await delay(250);
    assert.ok((await contents()).includes('\n1000000\n'));
    const rows=await local('current.term.buffer.active.length');
    assert.ok(rows<=10000+await local('current.term.rows'));
    console.log('Stress OK',rows,'rows, renderer KiB',app.getAppMetrics().find(m=>m.pid===term.getOSProcessId())?.memory.workingSetSize);
    await local('select(tabs[0])');
  }
  await local('current.term.input("exit\\r")');
  await until(()=>local("!current.running"));
  await local('command("close")');
  await until(()=>local("tabs.length>=1 && current.running"));
  await local('command("hide")');
  await dock('hidden');
  console.log('Desktop draft, isolation, PTY I/O and dock OK');
  win.close();
}).catch(e=>{console.error(e);app.exit(1);});
