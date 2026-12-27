const term = new Terminal({
  cursorBlink:true, fontSize:14, fontFamily:'Cascadia Mono, Consolas, monospace', scrollback:4000,
  theme:{background:'#15191f',foreground:'#e0e7f2',cursor:'#89dfc4'}
});
const fit = new FitAddon.FitAddon();
const area = document.querySelector('#console'), shell = document.querySelector('#shell');
term.loadAddon(fit);
term.open(area);
const {send,on} = window.localShell;
let running = false;
function resize() {
  if (!area.clientHeight) return;
  fit.fit();
  if (running) send('size',{cols:term.cols,rows:term.rows});
}
new ResizeObserver(resize).observe(area);
on('started',cwd=>{
  running = true;
  shell.textContent = 'Stop shell';
  document.querySelector('#where').textContent = cwd;
  resize();
  term.focus();
});
on('output',text=>term.write(text));
on('stopped',message=>{
  running = false;
  shell.textContent = 'Start shell';
  document.querySelector('#where').textContent = message;
});
term.onData(data=>{
  if (running) for (let i=0;i<data.length;i+=32768) send('input', data.slice(i,i+32768));
});
shell.onclick=()=>send(running?'stop':'start');
document.querySelector('#clear').onclick=()=>{term.clear();term.focus();};
for(const id of ['hide','expand']) document.getElementById(id).onclick=()=>send(id);
window.addEventListener('keydown',e=>{if(e.ctrlKey && e.code==='Backquote'){e.preventDefault();send('hide');}});
send('start');

const ask=document.getElementById('ask');
term.onSelectionChange(()=>{
  const text=term.getSelection();
  ask.disabled=!text.trim() || text.length>12000;
  ask.title = text.length>12000 ? 'Select at most 12,000 characters' : 'Add selection to an unsent chat draft';
});
ask.onmousedown=e=>e.preventDefault();
ask.onclick=()=>send('ask',term.getSelection());
