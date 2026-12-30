"""Run from app on Windows with OpenSSH, Docker in Ubuntu WSL and Rterm."""
import os
from pathlib import Path
import subprocess
import tempfile
import time

def docker(*args):
    return subprocess.check_output(['wsl.exe','-d','Ubuntu','--exec','docker',*args]).decode().strip()

docker('build','-q','-t','rook-sshd-test:local','integration/sshd')
with tempfile.TemporaryDirectory(prefix='rook ssh ',dir=Path('../target').resolve()) as tmp:
    root=Path(tmp)
    identity=root/'user'
    subprocess.run([str(Path(os.environ['SystemRoot'])/'System32/OpenSSH/ssh-keygen.exe'),
                    '-q','-t','ed25519','-N','','-f',str(identity)],check=True)
    public=identity.with_suffix('.pub')
    src=subprocess.check_output(['wsl.exe','-d','Ubuntu','--exec','wslpath','-a',public.as_posix()]).decode().strip()
    cid=docker('run','--rm','--pull=never','-d','-p','127.0.0.1::2222',
               '--mount',f'type=bind,src={src},dst=/user.pub,readonly','rook-sshd-test:local')
    try:
        binding=docker('port',cid,'2222/tcp')
        assert binding.startswith('127.0.0.1:')
        port=binding.split(':')[1]
        for i in range(30):
            try:
                host=docker('exec',cid,'cat','/etc/ssh/ssh_host_ed25519_key.pub')
                break
            except subprocess.CalledProcessError:
                if i==29: raise
                time.sleep(.2)
        for file,key in [('known_hosts',host),('wrong_hosts',public.read_text())]:
            (root/file).write_text(f'[127.0.0.1]:{port} {key.strip()}\n',encoding='utf8')
        subprocess.run(['flutter.bat','test','--no-pub','integration/ssh_live_test.dart','-r','expanded'],
                       env=dict(os.environ,ROOK_SSH_TEST=tmp,ROOK_SSH_PORT=port),check=True)
    finally:
        docker('rm','-f',cid)
