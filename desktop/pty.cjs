const { ipcRenderer, contextBridge } = require('electron');
contextBridge.exposeInMainWorld('localShell',{
  send:(action,arg)=>ipcRenderer.send('local-pty',action,arg),
  on:(channel,fn)=>{
    if (['started','stopped','output'].includes(channel)) ipcRenderer.on(channel,(_,data)=>fn(data));
  }
});
