"""Local-only fixture. Pass an extracted Ubuntu MySQL prefix and keep stdin open."""
from pathlib import Path
import contextlib, json, os, secrets, socket, subprocess as sp, sys, tempfile, time


def docker(*args, **kwargs):
    return sp.check_output(['docker', *args], text=True, **kwargs).strip()


def wait_until(check):
    for _ in range(120):
        if check():
            return
        time.sleep(.25)
    raise RuntimeError('Database fixture did not start')


def serve(root, prefix):
    def openssl(*args):
        sp.run(['openssl',*args],cwd=root,check=True,stdout=sp.DEVNULL,stderr=sp.DEVNULL)
    openssl('req','-x509','-newkey','rsa:2048','-nodes','-days','1','-subj','/CN=Rook fixture CA','-keyout','ca.key','-out','ca.pem')
    openssl('req','-new','-newkey','rsa:2048','-nodes','-subj','/CN=localhost','-keyout','server.key','-out','csr')
    (root/'ext').write_text('subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n')
    openssl('x509','-req','-in','csr','-CA','ca.pem','-CAkey','ca.key','-CAcreateserial','-extfile','ext','-days','1','-out','server.crt')
    password = secrets.token_hex(18)
    admin = secrets.token_hex(20)
    seed = "CREATE TABLE widgets (id integer primary key, title varchar(60)); INSERT INTO widgets VALUES(1,'fixture-private-text');"
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    sql = root/'init.sql'
    sql.write_text(f"""ALTER USER 'root'@'localhost' IDENTIFIED BY '{admin}';
CREATE DATABASE fixture;
USE fixture;
{seed.replace('; ', ';'+chr(10))}
CREATE USER 'reader'@'127.0.0.1' IDENTIFIED BY '{password}';
GRANT SELECT ON fixture.* TO 'reader'@'127.0.0.1';
""")
    env = dict(os.environ, LD_LIBRARY_PATH=str(prefix/'lib/x86_64-linux-gnu'))
    mysqld = [str(prefix/'sbin/mysqld'), '--no-defaults', f'--basedir={prefix}',
              f'--datadir={root}/data', f'--socket={root}/mysql.sock',
              f'--pid-file={root}/mysql.pid', f'--tmpdir={root}', '--mysqlx=OFF',
              '--secure-file-priv=NULL', '--skip-log-bin', '--skip-name-resolve',
              '--bind-address=127.0.0.1', f'--port={port}']
    sp.run([*mysqld, '--initialize-insecure'], env=env, check=True, stdout=sys.stderr)
    with contextlib.ExitStack() as cleanup:
        db = sp.Popen([*mysqld, f'--init-file={sql}',f'--ssl-ca={root}/ca.pem',f'--ssl-cert={root}/server.crt',f'--ssl-key={root}/server.key','--require-secure-transport=ON'], env=env, stdout=sys.stderr)
        def stop():
            db.terminate()
            try:
                db.wait(timeout=12)
            except sp.TimeoutExpired:
                db.kill()
                db.wait()
        cleanup.callback(stop)
        wait_until(lambda: (root/'mysql.sock').exists() or db.poll() is not None)
        if db.poll() is not None:
            raise RuntimeError('MySQL exited')
        cid = docker('run','--rm','--pull=never','-d','--tmpfs','/var/lib/postgresql/data',
                     '-p','127.0.0.1::5432','-e','POSTGRES_PASSWORD','-e','POSTGRES_DB=fixture',
                     'postgres:17-bookworm',env=dict(os.environ,POSTGRES_PASSWORD=admin))
        cleanup.callback(docker,'stop','--timeout','3',cid)
        wait_until(lambda: sp.run(['docker','exec',cid,'pg_isready','-h','127.0.0.1','-U','postgres','-d','fixture'],stdout=sp.DEVNULL).returncode==0)
        for name in ['server.crt','server.key']:
            dest='/var/lib/postgresql/data/'+name
            docker('exec','-u','postgres','-i',cid,'tee',dest,input=(root/name).read_text())
            docker('exec',cid,'chmod','600',dest)
        docker('exec','-i',cid,'psql' ,'-v','ON_ERROR_STOP=1','-U','postgres','-d','fixture',
               input="ALTER SYSTEM SET ssl=on; SELECT pg_reload_conf();"+seed+f"CREATE ROLE reader LOGIN PASSWORD '{password}'; GRANT SELECT ON widgets TO reader;")
        pg=int(docker('port',cid,'5432/tcp').split(':')[-1])
        print(json.dumps(dict(postgres=pg,mysql=port,password=password,ca=(root/'ca.pem').read_text())),flush=True)
        sys.stdin.readline()


if __name__=='__main__':
    with tempfile.TemporaryDirectory(dir='/dev/shm') as tmp:
        serve(Path(tmp),Path(sys.argv[1]).resolve())
