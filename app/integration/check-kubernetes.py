"""Run in app with Windows, Ubuntu WSL, OpenSSL and preloaded Kubernetes images."""
import json
import os
from pathlib import Path
import secrets
import ssl
import subprocess
import tempfile
import time
import urllib.request

def linux(*args, **kwargs):
    return subprocess.check_output(['wsl.exe', '-d', 'Ubuntu', '--exec', *args], **kwargs).decode().strip()

def docker(*args):
    return linux('docker', *args)

api = 'registry.k8s.io/kube-apiserver:v1.34.3'
etcd = 'registry.k8s.io/etcd:3.6.5-0'
run = ['run', '--pull=never', '-d']
containers = []
with tempfile.TemporaryDirectory(dir=Path('../target').resolve()) as tmp:
    root = Path(tmp)
    directory = linux('wslpath', '-a', root.as_posix())
    linux('openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
          '-subj', '/CN=localhost', '-addext', 'subjectAltName=IP:127.0.0.1',
          '-keyout', directory + '/tls.key', '-out', directory + '/tls.crt', stderr=subprocess.PIPE)
    admin, reader = secrets.token_hex(32), secrets.token_hex(32)
    (root/'tokens.csv').write_text(f'{admin},setup,1,system:masters\n{reader},rook,2\n', encoding='ascii')
    try:
        # Only the HTTPS port is published. etcd listens inside the shared namespace.
        db = docker(*run,'-p','127.0.0.1::6443','--tmpfs','/data:rw,size=512m',etcd,
                    'etcd','--data-dir=/data','--advertise-client-urls=http://127.0.0.1:2379','--listen-client-urls=http://127.0.0.1:2379')
        containers.append(db)
        if docker('inspect','--format','{{.State.Running}}',db)!='true':
            raise RuntimeError('etcd startup failed')
        server = docker(*run,'--network','container:'+db,
            '--mount',f'type=bind,src={directory},dst=/fixture,readonly',api,
            'kube-apiserver','--etcd-servers=http://127.0.0.1:2379',
            '--tls-cert-file=/fixture/tls.crt','--tls-private-key-file=/fixture/tls.key',
            '--service-account-key-file=/fixture/tls.key','--service-account-signing-key-file=/fixture/tls.key',
            '--service-account-issuer=https://kubernetes.default.svc',
            '--service-cluster-ip-range=10.96.0.0/16','--authorization-mode=RBAC',
            '--anonymous-auth=false','--token-auth-file=/fixture/tokens.csv')
        containers.append(server)
        binding = docker('port',db,'6443/tcp')
        assert binding.startswith('127.0.0.1:')
        client = urllib.request.build_opener(urllib.request.ProxyHandler({}),
            urllib.request.HTTPSHandler(context=ssl.create_default_context(cafile=str(root/'tls.crt'))))
        def request(path, data=None):
            req = urllib.request.Request('https://'+binding+path,
                data=json.dumps(data).encode() if data else None,
                headers={'Authorization':'Bearer '+admin,'Content-Type':'application/json'})
            with client.open(req, timeout=3) as response:
                return response.read()
        for attempt in range(40):
            try:
                request('/readyz')
                request('/api/v1/namespaces/default')
                break
            except OSError:
                if attempt==39 or docker('inspect','--format','{{.State.Running}}',server)!='true':
                    print(docker('logs', '--tail','5',server))
                    raise
                time.sleep(.5)
        rbac='rbac.authorization.k8s.io'
        prefix='/apis/'+rbac+'/v1/namespaces/default/'
        request(prefix+'roles',dict(apiVersion=rbac+'/v1',kind='Role',metadata={'name':'reader'},
            rules=[dict(apiGroups=['apps'],resources=['deployments'],verbs=['list'])]))
        request(prefix+'rolebindings',dict(apiVersion=rbac+'/v1',kind='RoleBinding',metadata={'name':'reader'},
            roleRef=dict(apiGroup=rbac,kind='Role',name='reader'),
            subjects=[dict(apiGroup=rbac,kind='User',name='rook')]))
        def verify(expected):
            settings=dict(os.environ,ROOK_EXPECT_ROWS=str(expected),ROOK_KUBE_PORT=binding.split(':')[1],ROOK_KUBE_TOKEN=reader,
                          ROOK_KUBE_CA=str(root/'tls.crt'))
            subprocess.run(['flutter.bat','test','--no-pub','integration/kubernetes_live_test.dart','-r','expanded'],
                           env=settings,check=True)
        verify(0)
        # No worker nodes or controllers. The two requested replicas cannot be ready.
        request('/apis/apps/v1/namespaces/default/deployments',dict(apiVersion='apps/v1',
            kind='Deployment',metadata={'name':'api-test'},spec=dict(replicas=2,
            selector={'matchLabels':{'app':'fixture'}},template=dict(metadata={'labels':{'app':'fixture'}},
            spec={'containers':[dict(name='test',image='example.invalid/fixture:1')]}))))
        verify(1)
    finally:
        for cid in reversed(containers):
            subprocess.run(['wsl.exe','-d','Ubuntu','--exec','docker','rm','-f',cid],check=False)
