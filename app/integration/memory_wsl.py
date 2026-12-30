"""Run from the repo root on Windows with WSL Ubuntu and both bridges built.
Synthetic data, isolated identities, local WSL network, no public relay or DHT.
"""
import base64
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
WIN = ROOT / "app/bridge/target/release/rook-bridge.exe"
WSL = ["wsl.exe", "-d", "Ubuntu", "--cd", str(ROOT), "--", "python3", "-c"]
HOST = """
import base64, ipaddress, json, os, socket, subprocess, sys, tempfile
binary = 'target/linux/debug/rook-bridge'
scope, peer, space, mode = sys.argv[1:]
with tempfile.TemporaryDirectory(dir='/dev/shm') as state:
    os.environ['STATE_DIRECTORY'] = state
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        ip = subprocess.check_output(['hostname', '-I'], text=True).split()[0]
        assert ipaddress.ip_address(ip).is_private
        sock.bind((ip,0))
        route = '--lan=%s:%d' % sock.getsockname()
    identity = subprocess.check_output([binary,'memory-id',scope],text=True).strip()
    print(json.dumps([identity,route]),flush=True)
    data = base64.b64decode(sys.stdin.buffer.readline())
    operation = 'memory-host' if mode == 'duplex' else 'memory-offer'
    with subprocess.Popen([binary,operation,scope,space,peer,route],stdin=subprocess.PIPE,stdout=subprocess.PIPE) as bridge:
        assert bridge.stdout.readline().strip()==b'READY'
        print('READY',flush=True)
        assert bridge.stdout.readline().strip()==b'REQUEST'
        received, _ = bridge.communicate(len(data).to_bytes(4,'big')+data, timeout=60)
        if mode == 'duplex':
            assert received == b'DATA ' + data.replace(b'WSL', b'Windows') + bytes([10])
        assert bridge.returncode==0
"""

def verify(mode):
    scope, other, space = [secrets.token_hex(32) for _ in range(3)]
    payload = json.dumps({'version':1,'space':'test','sequence':1,'facts':[
        {'text':f'Проверка WSL {n} ' + 'x'*1024,'tags':[]} for n in range(1024)
    ]},ensure_ascii=False).encode()
    with tempfile.TemporaryDirectory(dir=ROOT/'target') as profile:
        env = dict(os.environ,ROOK_CONFIG_DIR=profile)
        peer = subprocess.check_output([WIN,'memory-id',scope],env=env,text=True).strip()
        with subprocess.Popen(WSL+[HOST,other,peer,space,mode],stdin=subprocess.PIPE,stdout=subprocess.PIPE) as host:
            try:
                identity, route = json.loads(host.stdout.readline())
                host.stdin.write(base64.b64encode(payload)+b'\n')
                host.stdin.close()
                assert host.stdout.readline().strip()==b'READY'
                if mode == 'duplex':
                    outgoing = payload.replace(b'WSL', b'Windows')
                    with subprocess.Popen([WIN,'memory-join',scope,space,identity,route],env=env,
                                          stdin=subprocess.PIPE,stdout=subprocess.PIPE) as client:
                        assert client.stdout.readline().strip() == b'READY'
                        assert client.stdout.readline().strip() == b'REQUEST'
                        reply, _ = client.communicate(len(outgoing).to_bytes(4,'big')+outgoing,timeout=50)
                        assert client.returncode == 0
                        assert reply == b'DATA ' + payload + bytes([10])
                else:
                    reply = subprocess.check_output([WIN,'memory-pull',scope,space,identity,route],env=env,timeout=50)
                    assert payload==reply
                assert host.wait(timeout=10)==0
                print(f'{mode} WSL to Windows OK ({len(payload)} bytes)')
                if mode == 'duplex':
                    print(f'Windows to WSL OK ({len(outgoing)} bytes)')
            finally:
                if host.poll() is None:
                    host.kill()

if __name__=='__main__':
    verify('direct')
    verify('duplex')
