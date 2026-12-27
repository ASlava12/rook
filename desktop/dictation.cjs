const {app,BrowserWindow,ipcMain}=require('electron');
const {join}=require('node:path');
const {pathToFileURL}=require('node:url');
const {existsSync}=require('node:fs');
const {transcribe}=require('./whisper.cjs');

module.exports=function install(parent,origin,show){
  const dir=app.isPackaged?join(process.resourcesPath,'whisper'):join(__dirname,'whisper');
  const file=join(__dirname,'recorder.html');
  const url=pathToFileURL(file).href;
  let active;
  const owns=e=>active && e.sender===active.win.webContents && e.senderFrame===e.sender.mainFrame &&
    e.sender.getURL()===url;
  ipcMain.handle('dictate',async e=>{
    if(active || e.sender!==parent.webContents || e.senderFrame!==e.sender.mainFrame ||
        new URL(e.sender.getURL()).origin!==origin)return '';
    if(!['whisper-cli.exe','ggml-base.bin'].every(f=>existsSync(join(dir,f))))
      throw Error('Whisper Base не установлена. Выполните npm --prefix desktop run setup:voice');
    const win=new BrowserWindow({parent,modal:true,show:false,width:440,height:310,resizable:false,
      autoHideMenuBar:true,title:'Rook · Whisper Base',backgroundColor:'#f6f7f5',
      webPreferences:{partition:'rook-recorder',preload:join(__dirname,'recorder-preload.cjs'),
        sandbox:true,nodeIntegration:false,contextIsolation:true,backgroundThrottling:false}});
    const wc=win.webContents;
    wc.setWindowOpenHandler(()=>({action:'deny'}));
    wc.on('will-navigate',event=>event.preventDefault());
    const session=wc.session;
    const valid=(source,permission)=>source===wc && !wc.isDestroyed() && wc.getURL()===url && permission==='media';
    session.setPermissionCheckHandler((source,permission,_,details)=>
      valid(source,permission) && details.mediaType==='audio');
    session.setPermissionRequestHandler((source,permission,reply,details)=>
      reply(valid(source,permission) && details.isMainFrame && details.mediaTypes?.length===1 && details.mediaTypes[0]==='audio'));
    const recording=active={win,controller:new AbortController(),busy:false,text:''};
    return new Promise((resolve,reject)=>{
      win.on('closed',()=>{
        recording.controller.abort();
        session.setPermissionRequestHandler((_w,_p,reply)=>reply(false));
        session.setPermissionCheckHandler(()=>false);
        active=null;
        resolve(recording.text);
      });
      wc.on('render-process-gone',()=>win.close());
      win.once('ready-to-show',()=>{if(show)win.show();});
      win.loadFile(file).catch(error=>{reject(error);if(!win.isDestroyed())win.close();});
    });
  });
  ipcMain.on('cancel-recording',e=>{if(owns(e))active.win.close();});
  ipcMain.handle('recognize',async(e,samples,language)=>{
    if(!owns(e)||active.busy)return;
    const recording=active;
    recording.busy=true;
    try{
      recording.text=await transcribe(dir,samples,language,recording.controller.signal);
      if(active===recording)recording.win.close();
    }catch(error){recording.busy=false;return error.message;}
  });
};
