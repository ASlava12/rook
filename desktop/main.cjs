const { app, BrowserWindow, WebContentsView, ipcMain } = require('electron');
const { realpathSync, statSync } = require('node:fs');
const { join, resolve } = require('node:path');
const { pathToFileURL } = require('node:url');
const { spawn } = require('node:child_process');

const localFile = join(__dirname, 'terminal.html');
const terminalUrl = pathToFileURL(localFile).href;
const mainFrame = (event, contents) => contents && !contents.isDestroyed() &&
  event.sender === contents && event.senderFrame === contents.mainFrame;

function lock(contents) {
  contents.setWindowOpenHandler(() => ({ action: 'deny' }));
  contents.on('will-navigate', event => event.preventDefault());
  contents.on('will-redirect', event => event.preventDefault());
  contents.session.setPermissionRequestHandler((_wc, _permission, callback) => callback(false));
}

const cli = process.env.ROOK_CLI || (app.isPackaged ? join(process.resourcesPath,'bin','rook.exe') : 'rook');
async function connectDaemon(cwd) {
  const exec = require('node:util').promisify(require('node:child_process').execFile);

  const options = {windowsHide:true,timeout:30000,cwd:__dirname};
  await exec(cli,['-C',cwd,'daemon','start'],options);
  const {stdout} = await exec(cli,['-C',cwd,'--json','daemon','status'],options);
  const {base,health} = JSON.parse(stdout);
  if (!health?.ok || !base) throw Error('Rook daemon is unavailable');
  return base;
}

async function start({show=true,connect=true}={}) {
  const { startWeb } = await import('../web/serve.mjs');
  const cwd = realpathSync(process.env.ROOK_DESKTOP_ROOT || (app.isPackaged ? app.getPath('documents') : process.env.INIT_CWD || resolve(__dirname,'..')));
  if (!statSync(cwd).isDirectory()) throw Error('ROOK_DESKTOP_ROOT must be a directory');
  const daemon = connect ? await connectDaemon(cwd) : undefined;
  const server = await startWeb({ daemon, port: Number(process.env.ROOK_DESKTOP_PORT || 37841) });
  const url = 'http://127.0.0.1:' + server.address().port;
  const settings = name => ({ sandbox:true, contextIsolation:true, nodeIntegration:false,
    preload:join(__dirname, name + '.cjs'), partition: name === 'bridge' ? 'persist:rook-workspace' : 'rook-terminal' });
  const win = new BrowserWindow({ show, width:1360, height:880, minWidth:760, minHeight:560,
    title:'Rook', autoHideMenuBar:true, backgroundColor:'#f8f9fb', webPreferences:settings('bridge') });
  const chat = win.webContents;
  chat.on('console-message',details=>{ if(!show && details.level==='error') console.error(details.message); });
  lock(chat);
  require('./dictation.cjs')(win,url,show);
  const devices=require('./devices.cjs')(daemon,cli,show);
  ipcMain.on('show-devices',event=>{
    if (mainFrame(event,chat) && new URL(chat.getURL()).origin===url)devices();
  });
  let panel, shell, visible = false, expanded = false;
  function fit() {
    if (win.isDestroyed()) return;
    const [width,height] = win.getContentSize();
    const h = visible ? Math.floor(height * (expanded ? .75 : .38)) : 0;
    panel?.setBounds({ x:0, y:height-h, width, height:h });
    chat.send('dock-height', h);
  }
  function stop() {
    const old = shell;
    shell = undefined;
    old?.stdin.end();
  }
  function toggle() {
    if (!panel) {
      panel = new WebContentsView({ webPreferences:settings('pty') });
      lock(panel.webContents);
      win.contentView.addChildView(panel);
      panel.webContents.on('render-process-gone', stop);
      panel.webContents.on('destroyed', stop);
      panel.webContents.loadFile(localFile);
    }
    visible = !visible;
    panel.setVisible(visible);
    fit();
    (visible ? panel.webContents : chat).focus();
  }
  ipcMain.on('dock-toggle', event => {
    if (mainFrame(event,chat) && new URL(chat.getURL()).origin === url) toggle();
  });
  // Only the bundled terminal page can send PTY input. The loopback server
  // has no shell route and no bridge to this channel.
  ipcMain.on('local-pty', (event, action, arg) => {
    const owner = panel?.webContents;
    if (!mainFrame(event,owner) || owner.getURL() !== terminalUrl) return;
    if (action === 'ask' && visible && typeof arg === 'string' && arg.trim() && arg.length<=12000) {
      chat.send('terminal-selection',arg);
      return toggle();
    }
    if (action === 'hide' && visible) return toggle();
    if (action === 'expand') { expanded = !expanded; return fit(); }
    if (action === 'stop') { stop(); return owner.send('stopped', 'Shell closed'); }
    if (action === 'start' && !shell && visible) {
      const file = process.platform === 'win32' ? join(process.env.SystemRoot,'System32','WindowsPowerShell','v1.0','powershell.exe') : process.env.SHELL || '/bin/sh';
      try {
        const name = process.platform==='win32'?'rook-rterm.exe':'rook-rterm';
        const bridge = app.isPackaged ? join(process.resourcesPath,'bin',name) :
          process.env.ROOK_RTERM || join(__dirname,'rterm','target','release',name);
        const child = spawn(bridge,[file,...(process.platform==='win32'?['-NoLogo','-NoProfile']:[])],
          {cwd,windowsHide:true,stdio:'pipe'});
        shell = child;
        child.once('spawn',()=>{ if (child===shell) owner.send('started',cwd); });
        child.stdout.setEncoding('utf8');
        child.stdout.on('data',data=>{if(shell===child) owner.send('output',data);});
        child.stderr.setEncoding('utf8');
        child.stderr.on('data',data=>{if(shell===child) owner.send('output',data);});
        child.stdin.on('error',()=>{ /* shutdown races with pending input */ });
        child.once('error',e=>{
          if(shell===child){shell=undefined;owner.send('stopped',e.message);}
        });
        child.on('close',exitCode=>{
          if (shell !== child) return;
          shell = undefined;
          owner.send('stopped','Shell exited (' + exitCode + ')');
        });
      } catch (e) { owner.send('stopped',e.message); }
    }
    if (action === 'input' && visible && typeof arg === 'string' && arg.length <= 65536) shell?.stdin.write(JSON.stringify({input:arg})+'\n');
    if (action === 'size' && [arg?.cols,arg?.rows].every(n=>Number.isInteger(n) && n>0 && n<=1000))
      shell?.stdin.write(JSON.stringify({cols:arg.cols,rows:arg.rows})+'\n');
  });
  win.on('resize', fit);
  chat.on('did-finish-load',fit);
  win.on('closed', () => {
    stop();
    panel?.webContents.close();
    server.close();
    server.closeAllConnections();
    app.quit();
  });
  await win.loadURL(url + '/#chat?' + new URLSearchParams({workspace:cwd}));
  return win;
}
module.exports = { start };
if (require.main === module) app.whenReady().then(async()=>{
  if (!process.argv.includes('--smoke')) return start();
  const win=await start({show:false});
  for(let i=0;i<100;i++){
    const ready=await win.webContents.executeJavaScript("!!document.querySelector('#devices-open') && !!document.querySelector('#chat-input') && !!document.querySelector('#dictate')");
    if(ready)return app.exit(0);
    await new Promise(resolve=>setTimeout(resolve,100));
  }
  app.exit(2);
}).catch(error=>{
  if (process.argv.includes('--smoke')) {console.error(error.message);app.exit(1);return;}
  require('electron').dialog.showErrorBox('Rook could not start',error.message);
  app.exit(1);
});
