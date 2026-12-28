const {BrowserWindow,ipcMain,app,dialog}=require('electron');
const {join,resolve}=require('node:path');
const {pathToFileURL}=require('node:url');
const fs=require('node:fs/promises');
const spaces=require('./spaces.cjs');
const storage=require('./replication.cjs');
const {catalog,worker}=require('./worker.cjs');

module.exports=function devices(daemon,cli,show=true) {
  const dir=app.getPath('userData');
  const file=resolve(process.env.ROOK_SPACES||join(dir,'spaces.json'));
  const page=join(__dirname,'devices.html');
  let window, editing=false;
  const busy=new Set(), snapshots=new Map(), incoming=new Map();
  const valid=fp=>typeof fp==='string' && /^[0-9A-F]{64}$/.test(fp);
  async function config() {
    try{await fs.access(file);}catch(e){if(e.code==='ENOENT')return {spaces:new Map(),workers:new Map()};throw e;}
    return {spaces:await spaces.configuration(file),workers:await catalog(file)};
  }
  async function call(event,action,data={}) {
    if(!window || window.isDestroyed() || event.sender!==window.webContents ||
       event.senderFrame!==window.webContents.mainFrame || event.sender.getURL()!==pathToFileURL(page).href)
      throw Error('Not the device console');
    const configData=await config();
    const shared=[...configData.spaces.values()].filter(s=>s.mode==='peer').map(s=>s.id);
    const routes=[...configData.workers.keys()];
    if(action==='info')return {file,shared,routes,projects:[...configData.spaces.values()].map(s=>({...s,binding:spaces.digest(s)}))};
    // Local console only. Peer operations always enter through 'request'.
    if(action==='create'){
      if(editing || typeof data.id!=='string' || !/^[a-zA-Z0-9_-]{1,48}$/.test(data.id) ||
        !['local','peer'].includes(data.mode))throw Error('Choose a short unique name and a mode');
      editing=true;
      try{
        const pick=async title=>(await dialog.showOpenDialog(window,{title,properties:['openDirectory']})).filePaths[0];
        const workspace=await pick('Select the project folder');
        if(!workspace)return false;
        const directory=await pick('Select a private storage folder outside your projects');
        if(!directory)return false;
        const result=await dialog.showMessageBox(window,{type:'question',buttons:['Cancel','Add space'],
          defaultId:0,cancelId:0,message:data.id+' · '+(data.mode==='peer'?'All project facts can be shared with approved devices':'Local only'),
          detail:workspace+'\nStorage: '+directory+'\nConfiguration: '+file});
        if(result.response!==1)return false;
        const raw=await spaces.readFile(file).catch(e=>{
          if(e.code==='ENOENT')return {spaces:[],workers:[]};
          throw e;
        });
        raw.spaces.push({id:data.id,mode:data.mode,workspace,directory});
        await spaces.bindings(raw);
        await spaces.save(file,raw);
        return true;
      }finally{editing=false;}
    }
    if(action==='notes'||action==='remember'){
      const space=configData.spaces.get(data.id);
      if(!space||spaces.digest(space)!==data.binding)throw Error('Space changed. Reopen Devices.');
      return action==='notes'?spaces.search(space,data.text,cli):spaces.remember(space,data.text);
    }
    if(['archive','adopt','publish','answers'].includes(action)){
      const space=configData.spaces.get(data.id);
      spaces.shared(space);
      if(spaces.digest(space)!==data.binding)throw Error('Project changed');
      if(action==='answers')return storage.answers(space,daemon);
      if(action==='archive')return (await storage.archive(space)).map(row=>({...row,id:storage.keyOf(row)}));
      if(action==='adopt')return storage.adopt(space,daemon,data.key);
      return storage.publish(space,daemon,data.session,data.seq,async text=>
        (await dialog.showMessageBox(window,{type:'warning',buttons:['Cancel','Publish'],defaultId:0,cancelId:0,
          message:'Publish this saved answer to the shared archive for '+space.id+'?',
          detail:'Storage peers may retain and forward it. Check the full text for secrets.\n\n'+text})).response===1);
    }
    const {fp}=data;
    if(!valid(fp))throw Error('Missing device certificate');
    const path=join(dir,'devices',fp+'.json');
    if(action==='forget'){
      await fs.rm(path,{force:true});
      incoming.delete(fp); snapshots.delete(fp);
      return;
    }
    const identity=spaces.digest([[...configData.spaces.values()].filter(s=>s.mode==='peer'),[...configData.workers.values()]]);
    if(action==='approve'){
      const {scope}=data;
      if(!['tasks','memory','storage'].includes(scope))throw Error('Invalid permission');
      const labels=scope==='tasks'?routes:shared;
      if(!labels.length)throw Error('No matching resources in '+file);
      const old=await spaces.readFile(path).catch(()=>null);
      const result=await dialog.showMessageBox(window,{type:'warning',buttons:['Deny','Allow this device'],
        defaultId:0,cancelId:0,message:'Compare this SHA-256 fingerprint on the other device',
        detail:fp+'\n\n'+(scope==='tasks'?'Start, inspect, steer and cancel jobs on ':scope==='storage'?'Read all project notes and published answers, merge incoming records into the archive and share copies with other storage peers in ':'Exchange all project facts and notes in ')+labels.join(', ')+'.\nThe authorization persists until revoked.'});
      if(result.response!==1)return false;
      const grants=new Set(old?.identity===identity?old.scopes:[]);
      grants.add(scope);
      await spaces.save(path,{identity,scopes:[...grants]});
      return true;
    }
    const saved=await spaces.readFile(path).catch(()=>null);
    const scopes=saved?.identity===identity?saved.scopes:[];
    if(action==='grants')return scopes;
    const {op}=data;
    if(!op || busy.has(fp))throw Error('Busy');
    busy.add(fp);
    try {
      if(action==='request' && op.action==='catalog')
        return {workers:scopes.includes('tasks')?routes:[],spaces:scopes.includes('memory')?shared:[],archives:scopes.includes('storage')?shared:[]};
      if(action==='request' && op.worker && scopes.includes('tasks')){
        const route=configData.workers.get(op.worker);
        if(!route)throw Error('Unknown worker');
        return await worker({base:daemon,dir,device:fp,route},op);
      }
      const archive=['archive-pull','archive-push','archive-status'].includes(op.action);
      if(!scopes.includes(archive?'storage':'memory'))throw Error('Access disabled');
      const transfer=archive?'archive':'memory';
      const space=configData.spaces.get(op.space);
      spaces.shared(space);
      if(op.action==='archive-status' && (action==='request'||action==='compare')){
        const current=await storage.snapshot(space,cli);
        const stored=await storage.archive(space);
        return {source:spaces.digest(current.records),saved:spaces.digest(stored)};
      }
      if((action==='request' && ['pull','archive-pull'].includes(op.action)) ||
         (action==='export' && op.action==='archive-push')){
        if(op.offset===0){
          if(!snapshots.has(fp)&&snapshots.size>=8)throw Error('Too many transfers');
          const payload=archive?await storage.snapshot(space,cli):await spaces.snapshot(space,cli);
          if(action==='export')await storage.merge(space,payload);
          snapshots.set(fp,{identity,transfer,space:op.space,text:JSON.stringify(payload),offset:0});
        }
        const item=snapshots.get(fp);
        if(!item||item.transfer!==transfer||item.identity!==identity||item.space!==op.space||item.offset!==op.offset)throw Error('Restart transfer');
        // PeerJS JSON frames must stay under 16,300 encoded bytes, even
        // for escaped controls, non-ASCII text and split surrogate pairs.
        const chunk=item.text.slice(item.offset,item.offset+2048);
        item.offset+=chunk.length;
        const done=item.offset===item.text.length;
        if(done)snapshots.delete(fp);
        return {chunk,done};
      }
      // Published archives merge by set union. Legacy replica replacement stays local-only.
      if(action==='receive'||(action==='request' && op.action==='archive-push')){
        if(op.offset===0){
          if(!incoming.has(fp)&&incoming.size>=8)throw Error('Too many transfers');
          incoming.set(fp,{identity,transfer,space:op.space,text:''});
        }
        const item=incoming.get(fp);
        if(!item || item.transfer!==transfer || item.identity!==identity || item.space!==op.space || item.text.length!==op.offset ||
           typeof op.chunk!=='string'|| !op.chunk.length || op.chunk.length>8192 ||
           op.offset+op.chunk.length>9*1024*1024)throw Error('Invalid page');
        item.text+=op.chunk;
        if(op.done){
          incoming.delete(fp);
          if(archive)return await storage.merge(space,JSON.parse(item.text));
          return await spaces.receive(space,fp,JSON.parse(item.text));
        }
        return null;
      }
      throw Error('Not permitted');
    } finally {busy.delete(fp);}
  }
  ipcMain.handle('devices',call);
  return ()=>{
    if(window && !window.isDestroyed()){window.show();return;}
    window=new BrowserWindow({show,width:720,height:870,title:'Rook devices',autoHideMenuBar:true,
      webPreferences:{sandbox:true,nodeIntegration:false,contextIsolation:true,backgroundThrottling:false,
        partition:'persist:rook-devices',preload:join(__dirname,'devices-preload.cjs')}});
    window.webContents.setWindowOpenHandler(()=>({action:'deny'}));
    window.webContents.on('will-navigate',e=>e.preventDefault());
    window.on('closed',()=>{snapshots.clear();incoming.clear();});
    window.loadFile(page);
  };
};
