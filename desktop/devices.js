/* global Peer, controls */
const $=id=>document.getElementById(id);
function note(text){$('notice').textContent=text;}
function ui(tag,text){const node=document.createElement(tag);if(text!==undefined)node.textContent=text;return node;}
function attempt(fn){return async()=>{try{await fn();}catch(e){note(e.message);}};}
function button(title,fn,cls=''){const b=ui('button',title);b.className=cls;b.onclick=attempt(fn);return b;}
const host=window.deviceHost;
let peer,until=0,certificate;
const open=new Map();
const known=()=>JSON.parse(localStorage.getItem('approved')||'[]');
const fingerprint=cert=>cert.getFingerprints().find(x=>x.algorithm==='sha-256').value.replaceAll(':','').toUpperCase();
async function remoteFingerprint(conn) {
  // Check the actual certificate on the established DTLS transport.
  const cert=conn.peerConnection.sctp.transport.getRemoteCertificates()[0];
  if(!cert)throw Error('Missing WebRTC certificate');
  const hash=await crypto.subtle.digest('SHA-256',cert);
  return Array.from(new Uint8Array(hash),n=>n.toString(16).padStart(2,'0')).join('').toUpperCase();
}
async function identity(){
  const db=await new Promise((ok,no)=>{
    const req=indexedDB.open('rook-rtc',1);
    req.onupgradeneeded=()=>req.result.createObjectStore('certs');
    req.onerror=()=>no(req.error);req.onsuccess=()=>ok(req.result);
  });
  const store=()=>db.transaction('certs','readwrite').objectStore('certs');
  const read=req=>new Promise((ok,no)=>{req.onsuccess=()=>ok(req.result);req.onerror=()=>no(req.error);});
  let cert=await read(store().get('identity'));
  if(!cert || cert.expires<Date.now()+60000){
    cert=await RTCPeerConnection.generateCertificate({name:'ECDSA',namedCurve:'P-256',expires:Date.now()+31536000000});
    await read(store().put(cert,'identity'));
  }
  db.close();
  return cert;
}
function remember(id,fp) {
  localStorage.setItem('approved',JSON.stringify([{id,fp},...known().filter(x=>x.fp!==fp && x.id!==id)].slice(0,32)));
  drawKnown();
}
function drawKnown(){
  $('known').replaceChildren();
  for(const item of known()){
    const row=ui('details');
    row.append(ui('summary',item.id),ui('code',item.fp),button('Reconnect',()=>dial(item.id)),
      button('Forget',async()=>{
        if(host)await host.call('forget',{fp:item.fp});
        localStorage.setItem('approved',JSON.stringify(known().filter(x=>x.fp!==item.fp)));
        open.get(item.fp)?.close();drawKnown();
      }));
    $('known').append(row);
  }
}
function dial(id){
  if(!/^[a-zA-Z0-9_-]{1,80}$/.test(id))throw Error('Invalid device ID');
  attach(peer.connect(id,{reliable:true,serialization:'json'}),true);
}
function attach(conn,outbound) {
  if(!conn)return;
  conn.on('error',e=>note(e.message));
  const deadline=setTimeout(()=>conn.close(),30000);
  conn.on('open',async()=>{
    clearTimeout(deadline);
    try {
      const fp=await remoteFingerprint(conn);
      if(!conn.open)return;
      const saved=known().find(x=>x.id===conn.peer);
      if(conn.peer!=='rook-'+fp.slice(0,22).toLowerCase() || (saved && saved.fp!==fp))throw Error('Device certificate changed. Verify again before pairing.');
      if(!saved && !outbound && Date.now()>until)throw Error('Pairing is closed');
      if(open.has(fp))throw Error('Device already connected');
      open.set(fp,conn);
      const box=ui('section'),actions=ui('div'),jobs=ui('div');
      box.append(ui('h2',conn.peer),ui('small','Compare all digits with the other screen before trusting this device.'),ui('code',fp),actions,jobs);
      $('devices').prepend(box);
      let trusted=!!saved, pending=null, tail=Promise.resolve(), reading=false;
      const send=data=>{if(conn.open)conn.send(data);};
      const rpc=op=>{
        const perform=()=>new Promise((ok,no)=>{
          if(!conn.open || !trusted)return no(Error('Verify this device first'));
          const id=crypto.randomUUID();
          const timer=setTimeout(()=>{pending=null;no(Error('No reply. Retry the original request.'));},30000);
          pending={id,finish:(v,error)=>{clearTimeout(timer);pending=null;error?no(Error(error)):ok(v);}};
          send({id,op});
        });
        tail=tail.then(perform,perform);
        return tail;
      };
      async function pull(space){
        if(!host || reading)return;
        reading=true;
        try{
          let offset=0;
          while(conn.open){
            const page=await rpc({action:'pull',space,offset});
            const count=await host.call('receive',{fp,op:{space,offset,chunk:page.chunk,done:page.done===true}});
            if(page.done){note('Updated '+space+' · '+count+' facts');return;}
            offset+=page.chunk.length;
          }
        }finally{reading=false;}
      }
      async function refresh(){
        const remote=await rpc({action:'catalog'});
        const valid=(list,max)=>Array.isArray(list) && list.length<=max &&
          list.every(s=>typeof s==='string' && /^[a-zA-Z0-9_-]{1,48}$/.test(s));
        if(!valid(remote?.spaces,32)||!valid(remote.workers,16))throw Error('Invalid peer catalog');
        jobs.replaceChildren();
        const local=host?await host.call('info'):{shared:[]};
        for(const space of remote.spaces.filter(s=>local.shared.includes(s)))
          jobs.append(button('Sync '+space,()=>pull(space)));
        for(const worker of remote.workers)await controls(jobs,rpc,worker);
        if(!jobs.childElementCount)jobs.append(ui('p','No shared routes available. Check access on the other device.'));
      }
      const draw=()=>{
        actions.replaceChildren();
        if(!trusted)actions.append(button('Fingerprints match',()=>{
          remember(conn.peer,fp);trusted=true;draw();send({ready:true});
        },'primary'));
        if(trusted){
          actions.append(button('Show jobs & spaces',refresh,'primary'));
          if(host)for(const scope of ['tasks','memory']){
            actions.append(button('Grant '+scope,async()=>{
              if(await host.call('approve',{fp,scope})){note('Granted '+scope);send({ready:true});}
            }));
          }
        }
        actions.append(button('Disconnect',()=>conn.close()));
      };
      draw();
      conn.on('data',async data=>{
        if(!trusted || !conn.open || !data)return;
        if(data.ready===true){note('Peer updated. Select Show jobs & spaces.');return;}
        if(typeof data.id!=='string'||data.id.length>64)return;
        if(data.op && host){
          try{send({id:data.id,value:await host.call('request',{fp,op:data.op})});}
          catch {send({id:data.id,error:'Request refused or unavailable. Check permissions and worker status.'});}
        }else if(pending?.id===data.id)pending.finish(data.value,data.error);
      });
      conn.on('close',()=>{open.delete(fp);box.remove();pending?.finish(null,'Disconnected');});
      if(trusted)send({ready:true});
    }catch(error){note(error.message);conn.close();}
  });
}
$('connect').onclick=attempt(()=>dial($('target').value.trim()));
$('enroll').onclick=()=>{until=Date.now()+120000;note('Pairing open for two minutes. Verify both fingerprints.');};
$('online').onclick=attempt(async()=>{
  if(peer){location.reload();return;}
  if(!window.isSecureContext)throw Error('Use HTTPS or a trusted local copy.');
  certificate=await identity();
  const id='rook-'+fingerprint(certificate).slice(0,22).toLowerCase();
  const signal=$('signal').value.trim(),port=Number($('port').value||443);
  const stun=$('stun').value.trim()||'stun:stun.l.google.com:19302';
  if(!/^stun:[a-z0-9.-]+:[0-9]+$/i.test(stun))throw Error('Invalid STUN address');
  const opts={config:{certificates:[certificate],iceServers:[{urls:stun}]}};
  if(signal)Object.assign(opts,{host:signal,port,secure:signal!=='127.0.0.1'});
  peer=new Peer(id,opts);
  $('online').textContent='Go offline';
  note('Connecting…');
  peer.on('open',()=>{
    $('mine').hidden=false;$('mine').textContent=id;
    $('identity').textContent='Your certificate · '+fingerprint(certificate);
    $('join').hidden=false;$('enroll').hidden=false;
    note('Online · pairing closed');drawKnown();
  });
  peer.on('connection',conn=>{
    if(!known().some(x=>x.id===conn.peer)&&Date.now()>until){conn.close();return;}
    attach(conn,false);
  });
  peer.on('error',e=>note(e.message));
  peer.on('disconnected',()=>note('Signaling disconnected. Go offline and reconnect.'));
});
async function renderSpaces(){
  const info=await host.call('info');
  $('memory').hidden=false;
  $('projects').replaceChildren();
  for(const {id,mode,workspace,directory,binding} of info.projects){
    const row=ui('details'),input=ui('textarea'),results=ui('div');
    input.maxLength=65536;
    input.placeholder='Search project memory or write a new note';
    const invoke=action=>host.call(action,{id,binding,text:input.value});
    row.append(ui('summary',id+' · '+(mode==='local'?'Local only':'Shared with approved peers')),
      ui('p',workspace),ui('small',directory),input,button('Search',async()=>{
        if(input.value.length>1000)throw Error('Search accepts up to 1000 characters');
        const hits=await invoke('notes');
        results.replaceChildren(...hits.map(h=>ui('pre',h.origin+' · '+h.text+(h.truncated?'…':''))));
        if(!hits.length)results.append(ui('p','No matches'));
      }),button('Save note',async()=>{
        if(!input.value.trim())throw Error('Enter a note');
        await invoke('remember');
        input.value='';results.replaceChildren(ui('p','Saved in '+id));
      }),results);
    $('projects').append(row);
  }
  for(const [key,mode] of [['personal','local'],['shared','peer']]){
    $(key).onclick=attempt(async()=>{
      if(await host.call('create',{id:$('space-name').value.trim(),mode})){
        $('space-name').value='';
        await renderSpaces();note('Space created. Restart the MCP server to load the new binding.');
      }
    });
  }
  $('config').textContent='Workers: '+(info.routes.join(', ')||'none')+' · Shared spaces: '+(info.shared.join(', ')||'none')+' · '+info.file;
}
if(host)renderSpaces().catch(e=>note(e.message));
