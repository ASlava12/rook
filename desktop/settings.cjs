const { BrowserWindow, ipcMain, dialog } = require('electron');
const { execFile } = require('node:child_process');
const { join } = require('node:path');
const { pathToFileURL } = require('node:url');

function form(cli, draft) {
  return new Promise((resolve, reject) => {
    const child = execFile(cli, ['config', 'desktop-form'],
      { cwd: __dirname, windowsHide: true, timeout: 30000, maxBuffer: 32 << 20 },
      (error, stdout, stderr) => {
        if (error) return reject(new Error(stderr.trim() || 'Unable to load Rook settings.'));
        try { resolve(JSON.parse(stdout)); }
        catch { reject(new Error('Invalid settings response.')); }
      });
    child.stdin.on('error', reject);
    child.stdin.end(JSON.stringify(draft));
  });
}

module.exports = ({win,chat,url,cli,mainFrame,lock,show}) => {
  let panel, dirty = false;
  const file = join(__dirname, 'settings.html');
  const trusted = event => mainFrame(event, panel?.webContents) &&
    event.sender.getURL() === pathToFileURL(file).href;
  ipcMain.handle('local-settings', async (event,draft) => {
    if (!trusted(event)) throw Error('Local settings window required.');
    try { return await form(cli,draft); }
    catch (error) { return {error:error.message}; }
  });
  ipcMain.on('close-settings',event => { if (trusted(event)) panel.close(); });
  ipcMain.on('settings-dirty',(event,value) => { if (trusted(event)) dirty = !!value; });
  ipcMain.on('show-settings',(event,section) => {
    if (!mainFrame(event,chat) || new URL(chat.getURL()).origin !== url) return;
    if (panel) return panel.focus();
    panel = new BrowserWindow({ parent:win, modal:true, show:false, width:980, height:760,
      minWidth:680, minHeight:480, autoHideMenuBar:true, backgroundColor:'#1e211e',
      webPreferences:{sandbox:true, contextIsolation:true, nodeIntegration:false,
        additionalArguments:section==='memory'?['--rook-memory']:[],
        partition:'rook-settings', preload:join(__dirname,'settings-preload.cjs')} });
    lock(panel.webContents);
    panel.on('close',event => {
      if (dirty && dialog.showMessageBoxSync(panel,{message:'Discard unsaved settings?',
        buttons:['Keep editing','Discard'],defaultId:0,cancelId:0}) !== 1) event.preventDefault();
    });
    panel.on('closed',() => { panel = null; dirty = false;
      if (!chat.isDestroyed() && new URL(chat.getURL()).origin === url) chat.send('settings-closed'); });
    panel.once('ready-to-show',() => { if (show) panel?.show(); });
    panel.loadFile(file);
  });
  win.once('closed',() => ipcMain.removeHandler('local-settings'));
};
