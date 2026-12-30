"""Run in app on Windows with Ubuntu WSL, OpenSSL and preloaded Docker images."""
import os
from pathlib import Path
import secrets
import subprocess
import tempfile

def linux(*args, **kwargs):
    return subprocess.check_output(['wsl.exe', '-d', 'Ubuntu', '--exec', *args], **kwargs).decode().strip()

def docker(*args):
    return linux('docker', *args)

name = 'rook-zbx-' + secrets.token_hex(8)
web = 'zabbix/zabbix-web-nginx-pgsql:alpine-7.0-latest'
server = 'zabbix/zabbix-server-pgsql:alpine-7.0-latest'
env = ['-e', 'POSTGRES_USER=zabbix', '-e', 'POSTGRES_DB=zabbix',
       '-e', 'POSTGRES_PASSWORD=' + secrets.token_hex(16)]
run = ['run', '--pull=never', '--rm', '-d', '--network', name]
containers = []
with tempfile.TemporaryDirectory(dir=Path('../target').resolve()) as tmp:
    cert = linux('wslpath', '-a', Path(tmp).as_posix())
    linux('openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
          '-subj', '/CN=localhost', '-addext', 'subjectAltName=IP:127.0.0.1',
          '-keyout', cert + '/ssl.key', '-out', cert + '/ssl.crt', stderr=subprocess.PIPE)
    linux('openssl','genpkey','-genparam','-algorithm','DH','-pkeyopt','group:ffdhe2048',
          '-out',cert+'/dhparam.pem')
    token = secrets.token_hex(32)
    docker('network', 'create', name)
    try:
        db = docker(*run, '--network-alias', 'db', *env, '--tmpfs',
                    '/var/lib/postgresql/data:rw,size=384m', 'postgres:17-bookworm')
        containers.append(db)
        linux('bash', '-ec', r'''
set -o pipefail
for i in {1..40}; do
  docker exec "$1" pg_isready -h 127.0.0.1 -U zabbix >/dev/null && break
  sleep .5
done
sql(){ docker exec -i "$1" psql -v ON_ERROR_STOP=1 -U zabbix -q; }
docker run --network none --rm --pull=never --entrypoint zcat "$2" /usr/share/doc/zabbix-server-postgresql/create.sql.gz | sql "$1"
sql "$1" <<SQL
UPDATE users SET passwd='' WHERE userid=1;
INSERT INTO events(eventid,objectid,value) VALUES(1,111,1),(2,112,1),(3,113,1),(4,113,0);
INSERT INTO problem(eventid,objectid,r_eventid) VALUES(1,111,NULL),(2,112,NULL),(3,113,4);
INSERT INTO token(tokenid,name,userid,token) VALUES(10,'fixture',1,encode(sha512('$3'::bytea),'hex'));
SQL
''', 'fixture', db, server, token)
        frontend = docker(*run, *env, '-e','DB_SERVER_HOST=db','-p','127.0.0.1::8443',
                          '--mount',f'type=bind,src={cert},dst=/etc/ssl/nginx,readonly',web)
        containers.append(frontend)
        binding = docker('port',frontend,'8443/tcp')
        assert binding.startswith('127.0.0.1:')
        settings = dict(os.environ,ROOK_ZBX_PORT=binding.split(':')[1],
                        ROOK_ZBX_CERT=str(Path(tmp)/'ssl.crt'), ROOK_ZBX_TOKEN=token)
        subprocess.run(['flutter.bat','test','--no-pub','integration/zabbix_live_test.dart','-r','expanded'],
                       env=settings,check=True)
    finally:
        for cid in reversed(containers):
            subprocess.run(['wsl.exe','-d','Ubuntu','--exec','docker','rm','-f',cid],check=False)
        docker('network','rm',name)
