const { app, BrowserWindow, ipcMain } = require('electron');
const { realpathSync, statSync } = require('node:fs');
const { join, resolve } = require('node:path');



const localFile = join(__dirname, 'terminal.html');

const mainFrame = (event, contents) => contents && !contents.isDestroyed() &&
  event.sender === contents && event.senderFrame === contents.mainFrame;

function lock(contents) {
  contents.setWindowOpenHandler(() => ({ action: 'deny' }));
  contents.on('will-navigate', event => event.preventDefault());
  contents.on('will-redirect', event => event.preventDefault());
  contents.session.setPermissionRequestHandler((_wc, _permission, callback) => callback(false));
}

const cli = process.env.ROOK_CLI || (app.isPackaged ? join(process.resourcesPath,'bin',process.platform==='win32'?'rook.exe':'rook') : 'rook');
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
  require('./settings.cjs')({win,chat,url,cli,mainFrame,lock,show});
  const dispose = require('./dock.cjs')({win,chat,url,cwd,settings,lock,localFile,mainFrame});
  win.on('closed', () => {
    dispose();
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
