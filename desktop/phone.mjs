// Produce one static page; the phone never needs an operator token or Node.
import { readFile,writeFile } from 'node:fs/promises';
import { createHash } from 'node:crypto';
const file=name=>new URL(name,import.meta.url);
let html=await readFile(file('devices.html'),'utf8');
const hashes=[];
for(const name of ['node_modules/peerjs/dist/peerjs.min.js','peer-actions.js','devices.js']){
  const text=(await readFile(file(name),'utf8')).replace(/\r\n/g,'\n').replace(/<\/script/gi,'<\\/script');
  hashes.push("'sha256-"+createHash('sha256').update(text).digest('base64')+"'");
  html=html.replace('<script src="'+name+'"></script>',()=>'<script>'+text+'</script>');
}
html=html.replace("script-src 'self'","script-src "+hashes.join(' '));
html+='\n<!--\n'+await readFile(file('node_modules/peerjs/LICENSE'),'utf8')+'\n-->';
await writeFile(file('Rook Phone.html'),html);
