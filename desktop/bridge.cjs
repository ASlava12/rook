const { ipcRenderer, contextBridge } = require('electron');
contextBridge.exposeInMainWorld('rookDesktop', { dictate:()=>ipcRenderer.invoke('dictate'), devices:()=>ipcRenderer.send('show-devices'), toggle:()=>ipcRenderer.send('dock-toggle'),
  onSelection:fn=>ipcRenderer.on('terminal-selection',(_,text)=>fn(text)) });
ipcRenderer.on('dock-height',(_,height)=>{
  document.documentElement.style.setProperty('--dock-height',height+'px');
  document.querySelector('#local-terminal')?.setAttribute('aria-pressed',String(height>0));
});
