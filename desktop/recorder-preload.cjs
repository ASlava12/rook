const {ipcRenderer,contextBridge}=require('electron');
contextBridge.exposeInMainWorld('recorder',{
  cancel:()=>ipcRenderer.send('cancel-recording'),
  recognize:(samples,language)=>ipcRenderer.invoke('recognize',samples,language)
});
