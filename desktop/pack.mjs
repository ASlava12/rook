// Windows portable folder. Supply a trusted release bin directory or a
// local Cargo build. Never overwrite an installed app or an existing folder.
import { cp, mkdir, rename, writeFile, access } from 'node:fs/promises';
import { join, resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { execFileSync } from 'node:child_process';
const here=dirname(fileURLToPath(import.meta.url));
const root=resolve(here,'..');
const [bin, destination]=process.argv.slice(2);
if (process.platform!=='win32' || !bin || !destination)
  throw Error('On Windows run node desktop/pack.mjs <bin-directory> <new-directory>');
const dest=resolve(destination);
const bundle=join(dest,'resources');
const app=join(bundle,'app');
const cli=join(resolve(bin),'rook.exe');
const version=execFileSync(cli,['--version'],{encoding:'utf8',windowsHide:true}).trim().split(/\s+/).at(-1);
if(!/^\d+\.\d+\.\d+$/.test(version)) throw Error('Unknown Rook version');
await access(join(bin,'rookd.exe'));
for(const file of ['whisper-cli.exe','ggml-base.bin','whisper.dll','ggml.dll','ggml-base.dll'])
  await access(join(here,'whisper',file)).catch(()=>{throw Error('Run npm --prefix desktop run setup:voice before packaging');});
await mkdir(dest);
async function copy(from,to) {
  await cp(from,to,{recursive:true,force:false,errorOnExist:true});
}
await cp(join(here,'node_modules/electron/dist'),dest,{recursive:true});
await rename(join(dest,'electron.exe'),join(dest,'Rook Desktop.exe'));
for(const binary of ['rook.exe','rookd.exe','rook-rterm.exe'])
  await copy(join(bin,binary),join(bundle,'bin',binary));
await mkdir(app,{recursive:true});
await writeFile(join(app,'package.json'),JSON.stringify({
  name:'rook-desktop',productName:'Rook Desktop',version,main:'desktop/main.cjs'
},null,2));
for(const file of ['web/dist','web/serve.mjs','LICENSE-MIT','LICENSE-APACHE'])
  await copy(join(root,file),join(app,file));
await copy(join(here,'whisper'),join(bundle,'whisper'));
for(const file of ['whisper.cjs','dictation.cjs','recorder.html','recorder.js','pcm.js','recorder-preload.cjs','main.cjs','dock.cjs','settings.cjs','settings-preload.cjs','settings.html','settings.js','settings.css','bridge.cjs','pty.cjs','terminal.html','terminal.js','spaces.cjs','replication.cjs','memory.mjs','worker.cjs','devices.html','devices-preload.cjs','devices.js','devices.cjs','peer-actions.js'])
  await copy(join(here,file),join(app,'desktop',file));
for(const file of ['example-local.json','example-module.json','spaces.example.json','README.md','licenses','Rook Phone.html'])
  await copy(join(here,file),join(dest,file));
for(const dependency of ['@xterm/xterm','@xterm/addon-fit']) {
  const local=join(here,'node_modules',dependency);
  const target=join(app,'desktop/node_modules',dependency);
  const parts=['package.json','lib','LICENSE'];
  if(dependency==='@xterm/xterm')parts.push('css');
  for(const part of parts) await copy(join(local,part),join(target,part));
}
console.log('Portable Rook Desktop',version,dest);

for (const part of ['dist/peerjs.min.js','LICENSE'])
  await copy(join(here,'node_modules/peerjs',part),join(app,'desktop/node_modules/peerjs',part));
