// Windows x64, CPU build. No downloads occur at application startup.
import {createHash} from 'node:crypto';
import {execFileSync} from 'node:child_process';
import {mkdtemp,readFile,readdir,copyFile,mkdir,rm} from 'node:fs/promises';
import {join} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
if(process.platform!=='win32'||process.arch!=='x64')throw Error('Requires Windows x64');
const dest=fileURLToPath(new URL('./whisper/',import.meta.url));
const temp=await mkdtemp(join(tmpdir(),'rook-voice-'));
const assets=[
  ['w.zip','https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-x64.zip',
    'ecca07b277d943e9b9f4712856a144b857271a6b333104e511e1988e80db582b'],
  ['ggml-base.bin','https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin',
    '60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe'],
  ['LICENSE-whisper.cpp','https://raw.githubusercontent.com/ggml-org/whisper.cpp/b5907/LICENSE',
    '94f29bbed6a22c35b992c5c6ebf0e7c92f13b836b90f36f461c9cf2f0f1d010d'],
  ['LICENSE-whisper','https://raw.githubusercontent.com/openai/whisper/main/LICENSE',
    'b5d65a59060e68c4ff940e1eddfa6f94b2d68fdf58ed7f4dd57721c997e35e9d']
];
try{
  for(const [name,url,hash] of assets){
    const path=join(temp,name);
    execFileSync('curl.exe',['-fsSL','--retry','2','-o',path,url],{windowsHide:true});
    if(createHash('sha256').update(await readFile(path)).digest('hex')!==hash)
      throw Error('Invalid SHA-256 for '+name);
  }
  execFileSync('tar.exe',['-xf','w.zip'],{cwd:temp,windowsHide:true});
  await mkdir(dest,{recursive:true});
  for(const name of await readdir(join(temp,'Release'))){
    if(/^(whisper-cli\.exe|whisper\.dll|ggml[-a-z0-9]*\.dll)$/i.test(name))
      await copyFile(join(temp,'Release',name),join(dest,name));
  }
  for(const [name] of assets.slice(1))await copyFile(join(temp,name),join(dest,name));
  execFileSync(join(dest,'whisper-cli.exe'),['--help'],{cwd:dest,windowsHide:true,stdio:'ignore'});
  console.log('Whisper Base ready:',dest);
}finally{await rm(temp,{recursive:true,force:true});}
