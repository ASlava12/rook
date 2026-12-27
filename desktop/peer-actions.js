// The only mutable requests use stable names. On an uncertain reply the
// operator can resend exactly that action without creating a second task.
function controls(parent,call,worker) {
  const box=ui('section'), heading=ui('h2',worker), text=ui('textarea'), list=ui('div');
  text.placeholder='Describe the task or a correction…';
  text.maxLength=8000;
  let pending=null, loading=false;
  const retry=button('Retry last request',()=>mutate(pending));
  retry.hidden=true;
  const submit=button('Start task',()=>mutate({action:'submit',text:text.value}),'primary');
  box.append(heading,text,submit,button('Refresh',refresh),retry,list);
  parent.append(box);
  async function mutate(op) {
    if(pending && pending!==op)throw Error('Retry the pending operation first.');
    if(!op || ('text' in op && !op.text.trim()))throw Error('Enter a message.');
    op.request ||= crypto.randomUUID();
    pending=op; retry.disabled=submit.disabled=true;
    try {
      await call({...op,worker});
      if(text.value===op.text)text.value='';
      pending=null;
      note('Request accepted');
    }finally{
      retry.hidden=!pending;retry.disabled=submit.disabled=false;
    }
    await refresh();
  }
  async function result(id,out) {
    let source,offset=0;
    out.textContent='';
    for(let i=0;i<128;i++){
      const page=await call({worker,action:'result',id,offset,source});
      if(typeof page.text!=='string'||(source && page.source!==source))throw Error('Result changed');
      out.textContent+=page.text;
      if(page.next_offset==null)return;
      offset=page.next_offset;source=page.source;
    }
    out.append('… open the full result on the worker');
  }
  async function refresh() {
    if(loading)return;
    loading=true;
    try{
      const ids=await call({worker,action:'list'});
      list.replaceChildren();
      if(!ids.length)list.append(ui('p','No jobs from this device.'));
      for(const id of ids.slice(0,20)){
        const row=ui('article'),label=ui('strong','Checking…'),out=ui('pre');
        row.append(label,ui('small',' · '+id),out);
        list.append(row);
        let timer;
        const show=button('Result',()=>result(id,out));
        const message=button('Message',()=>mutate({action:'message',id,text:text.value}));
        const cancel=button('Cancel',()=>{if(confirm('Cancel this task?'))return mutate({action:'cancel',id});});
        show.disabled=message.disabled=cancel.disabled=true;
        const reason=ui('p');
        row.insertBefore(reason,out);
        const update=async(auto=false)=>{
          clearTimeout(timer);
          if(!row.isConnected)return;
          const r=await call({worker,action:'status',id});
          label.textContent=String(r.work?.status||r.state||r.status||'pending');
          reason.textContent=String(r.work?.reason||r.error||r.work_error||'');
          message.disabled=cancel.disabled=!r.work;
          show.disabled=!r.work?.reply && !r.work?.verification;
          if(!auto)out.textContent=JSON.stringify(r.work||r,null,2).slice(0,12000);
          if(/^(queued|running|pending|starting|waiting|retry_wait)$/i.test(label.textContent))
            timer=setTimeout(()=>update(true).catch(()=>{label.textContent='Refresh status'}),15000);
        };
        row.append(button('Status',()=>update()),message,show,cancel);
        try{await update();}catch(e){label.textContent='Unavailable';out.textContent=e.message;}
      }
    }finally{loading=false;}
  }
  return refresh();
}
