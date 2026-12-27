const {contextBridge,ipcRenderer}=require('electron');
contextBridge.exposeInMainWorld('deviceHost',{call:(action,data)=>ipcRenderer.invoke('devices',action,data)});
