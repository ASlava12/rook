const { ipcRenderer, contextBridge } = require('electron');
contextBridge.exposeInMainWorld('settingsAPI', {
  section: process.argv.includes('--rook-memory') ? 'memory' : 'agent',
  close: () => ipcRenderer.send('close-settings'),
  form: draft => ipcRenderer.invoke('local-settings',draft),
  dirty: value => ipcRenderer.send('settings-dirty',value),
});
