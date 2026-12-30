"""Exercise an isolated user service with real rookd. Run with the three binaries' directory."""
import base64
import contextlib
import hashlib
from http.server import ThreadingHTTPServer
from fixture_model import Model
import threading
import io
import json
import os
import runpy
import secrets
import ssl
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
import time
from unittest.mock import patch

if not __debug__:
    raise SystemExit("Run without -O so test checks remain enabled")

BIN = Path(sys.argv[1]).resolve()
TEMPLATE = Path(__file__).resolve().parents[1] / "linux/rook-phone.service"
RUNTIME = Path(os.environ["XDG_RUNTIME_DIR"])


def ctl(*args, check=True):
    return subprocess.run(["systemctl", "--user", *args], check=check, text=True,
                          stdout=subprocess.PIPE).stdout.strip()


def wait_until(fn, timeout=40):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            if value := fn():
                return value
        except (ValueError, OSError):
            pass
        time.sleep(0.25)
    raise RuntimeError(f"timeout waiting for {fn.__name__}")


def receive(sock, size):
    buf = bytearray()
    while len(buf) < size:
        chunk = sock.recv(size - len(buf))
        if not chunk:
            raise ConnectionError("unexpected end of stream")
        buf.extend(chunk)
    return bytes(buf)


def check_qr(unit, address, peer, invite):
    tool = runpy.run_path(str(TEMPLATE.with_name("rook-phone-pair")))
    _, host, port, descriptor = tool["controller"](unit)
    assert (host, port, descriptor) == (address, 9030, peer.decode().split("=", 1)[1])

    class Terminal(io.StringIO):
        def isatty(self):
            return True

    terminal = Terminal()
    with contextlib.redirect_stdout(terminal), patch("shutil.get_terminal_size", return_value=os.terminal_size((180, 90))):
        tool["render"](host, port, descriptor, invite)
    assert len(terminal.getvalue().splitlines()) > 20 and invite not in terminal.getvalue()


def pair(root, link, address, env, unit, peer):
    # Simulate the Android pairing protocol. Only local disposable credentials.
    cert, key = root / "phone.pem", root / "phone.key"
    subprocess.run(["openssl", "req", "-x509", "-nodes", "-newkey", "ec",
                    "-pkeyopt", "ec_paramgen_curve:prime256v1", "-days", "1",
                    "-subj", "/CN=phone", "-addext", "basicConstraints=critical,CA:FALSE",
                    "-keyout", key, "-out", cert], check=True, stderr=subprocess.PIPE)
    der = ssl.PEM_cert_to_DER_cert(cert.read_text())
    fingerprint = hashlib.sha256(der).hexdigest()
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_cert_chain(cert, key)
    ctx.set_alpn_protocols(["rook-pair/2"])
    proc = subprocess.Popen([link, "pair", address + ":9031", "phone"], env=env, cwd=root,
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    try:
        invite = json.loads(proc.stdout.readline())["invite"]
        check_qr(unit, address, peer, invite)
        with socket.create_connection((address, 9031), 5) as raw:
            raw.sendall(len(der).to_bytes(2, "big") + der)
            host = receive(raw, int.from_bytes(receive(raw, 2), "big"))
            assert hashlib.sha256(host).digest() == base64.urlsafe_b64decode(invite.split(":")[2] + "=")
            ctx.load_verify_locations(cadata=host)
            ctx.verify_flags |= ssl.VERIFY_X509_PARTIAL_CHAIN
            with ctx.wrap_socket(raw, server_hostname="controller.rook.invalid") as conn:
                assert conn.getpeercert(binary_form=True) == host
                assert conn.selected_alpn_protocol() == "rook-pair/2"
                conn.sendall(invite.encode())
                assert json.loads(proc.stdout.readline())["fingerprint"] == fingerprint
                proc.stdin.write(f"{fingerprint[-8:]} off\n")
                proc.stdin.flush()
                device = receive(conn, 16)
                conn.sendall(device)
                result = json.loads(proc.stdout.readline())
                assert result == {"registered": device.hex(), "confirmed": True}
        assert proc.wait(timeout=5) == 0
    finally:
        if proc.poll() is None:
            proc.kill()
        proc.wait()

    ctx.set_alpn_protocols(["rook-registered/1"])

    def probe(command=None, body=None):
        with socket.create_connection((address, 9030), 5) as raw:
            with ctx.wrap_socket(raw, server_hostname="controller.rook.invalid") as conn:
                assert conn.getpeercert(binary_form=True) == host
                assert conn.selected_alpn_protocol() == "rook-registered/1"
                conn.sendall(device + bytes([1]))
                assert receive(conn, 1) == bytes([2])
                if command is not None:
                    frame = json.dumps(body).encode()
                    conn.sendall(bytes([command]) + len(frame).to_bytes(4, "big") + frame)
                    size = int.from_bytes(receive(conn, 4), "big")
                    assert 0 < size <= 32768
                    return json.loads(receive(conn, size))
    return device.hex(), probe


def check_listeners(proc, address):
    # The kernel tables cover the network namespace. Select only sockets owned
    # by this exact process, including any listeners on ephemeral ports.
    sockets = set()
    for fd in (proc / "fd").iterdir():
        try:
            target = os.readlink(fd)
        except FileNotFoundError:
            continue
        if target.startswith("socket:["):
            sockets.add(target[8:-1])
    listening = []
    for family in ("tcp", "tcp6"):
        table = proc / "net" / family
        if family == "tcp6" and not table.exists():
            continue
        for line in table.read_text().splitlines()[1:]:
            fields = line.split()
            if fields[9] in sockets and fields[3] == "0A":
                listening.append(fields[1])
    ip = int.from_bytes(socket.inet_aton(address), sys.byteorder)
    assert listening == [f"{ip:08X}:{9030:04X}"], listening
    for line in (proc / "net/unix").read_text().splitlines()[1:]:
        fields = line.split()
        if fields[6] in sockets:
            assert int(fields[3], 16) & 0x10000 == 0, "unexpected local listener"


def run(root, model):
    name = root.name + ".service"
    address = "127.77.0.29"
    with socket.socket() as sock:
        sock.bind((address, 9030))
    profile, work, state = (root / part for part in ["home", "work", "network"])
    for directory in [profile, work, state]:
        directory.mkdir(mode=0o700)
    env = dict(os.environ, HOME=str(profile), ROOK_HOME=str(profile),
               ROOK_CONFIG_DIR=str(profile), STATE_DIRECTORY=str(state))

    def invoke(*args, success=True):
        result = subprocess.run([BIN / args[0], *args[1:]], cwd=work, env=env,
                                capture_output=True, timeout=20)
        if (result.returncode == 0) != success:
            raise RuntimeError(f"{args[0]} unexpected exit {result.returncode}")
        return result.stdout.strip()

    link = BIN / "rook_link"
    if not link.exists():
        link = BIN / "examples/rook_link"
    (profile / "config.toml").write_text(f"""
[agent]
model="fixture"
[models.fixture]
api="openai"
model="test"
url="http://127.0.0.1:{model.server_port}/v1"
proxy="direct"
""")
    subprocess.run([link, "setup", work], env=env, cwd=work, input=secrets.token_hex(32).encode(),
                   check=True, timeout=15)
    for args in [[], ["--bind", "127.0.0.1"], ["--port", "0"], ["--allow-remote"]]:
        required = ["--controller-bind", address + ":9030"] if args else []
        invalid = subprocess.run([BIN / "rookd", "--controller-only", *required, *args],
                                 env=env, cwd=work, capture_output=True, timeout=5)
        assert invalid.returncode == 2, "invalid mode must fail during argument parsing"
    addr_file = profile / "rookd.addr"
    addr_file.write_text("external address marker")
    pin = invoke("rook", "devices", "identity", "--init")
    assert pin and pin == invoke("rook", "devices", "identity")
    endpoint = invoke("rook-bridge", "id")
    assert endpoint and endpoint == invoke("rook-bridge", "id")
    key = state / "endpoint.key"
    key.chmod(0o644)
    invoke("rook-bridge", "id", success=False)
    key.chmod(0o600)
    key.rename(state / "saved")
    key.symlink_to(state / "saved")
    invoke("rook-bridge", "id", success=False)
    key.unlink()
    (state / "saved").rename(key)
    assert endpoint == invoke("rook-bridge", "id")

    # Only use disposable runtime files. Do not install, enable, or read the user's unit/profile.
    unit = RUNTIME / "systemd/user" / name
    unit.parent.mkdir(parents=True, exist_ok=True)
    spec = TEMPLATE.read_text().replace("%h/rook-workspace", str(work))
    spec = spec.replace("%h/.local/bin/rook-bridge", '"' + str(BIN / "rook-bridge") + '"')
    spec = spec.replace("127.0.0.1", address)
    spec = spec.replace("StateDirectory=rook-phone-network", f"Environment=STATE_DIRECTORY={state}")
    spec = spec.replace("StateDirectoryMode=0700", f"Environment=HOME={profile}")
    spec = spec.replace("EnvironmentFile=-%h/.config/rook/phone.env",
                        f"Environment=ROOK_HOME={profile} ROOK_CONFIG_DIR={profile}")
    spec = spec.replace("Environment=ROOK_PHONE_NETWORK=",
                        "Environment=ROOK_PHONE_NETWORK=--relay=https://127.0.0.1:1")
    with unit.open("x") as f:
        f.write(spec)

    def ready(previous=0):
        pid = int(ctl("show", name, "-p", "MainPID", "--value"))
        if not pid or pid == previous:
            return False
        proc = Path("/proc") / str(pid)
        assert (proc / "exe").resolve() == BIN / "rook-bridge"
        children = (proc / f"task/{pid}/children").read_text().split()
        if not children:
            return False
        child = Path("/proc") / children[0]
        assert (child / "exe").resolve() == BIN / "rookd"
        args = (child / "cmdline").read_bytes().split(b"\0")
        assert not any(b"--controller-chat" in x or b"-chats" in x for x in args)
        peer = next(x for x in args if x.startswith(b"--controller-peer="))
        assert peer.endswith(b"@https://127.0.0.1:1")
        assert b"--controller-only" in args
        with socket.create_connection((address, 9030), 2):
            pass
        check_listeners(child, address)
        assert addr_file.read_text() == "external address marker"
        return pid, child, peer

    try:
        subprocess.run(["systemd-analyze", "--user", "verify", unit], check=True)
        ctl("daemon-reload")
        ctl("start", name)
        first, child, peer = wait_until(ready)
        device, probe = pair(root, link, address, env, name, peer)
        probe()
        check_listeners(child, address)
        (work / "fixture.txt").write_text("ROOK_FIXTURE_RESULT\n")
        request = dict(request_id=secrets.token_hex(16), expires_at=int(time.time()) + 120,
                       text="ROOK_FIXTURE_PROMPT: return the contents of fixture.txt")
        try:
            probe(3, request)
        except (ConnectionError, ssl.SSLError):
            pass
        else:
            raise AssertionError("unapproved task admitted")
        invoke("rook", "devices", "tasks", device, "on")
        ack = probe(3, request)
        assert not ack["duplicate"]
        receipt = ack["receipt"]

        def completed():
            task = probe(4, dict(receipt=receipt, action="status"))
            assert task["status"] in [None, "queued", "running", "completed"], task
            return task["status"] == "completed"

        wait_until(completed)
        overview = {"op": "list", "receipts": [receipt]}
        row = probe(6, overview)
        assert not row["enabled"] and row["tasks"] and "items" not in row
        assert row["task_status"][0]["receipt"] == receipt
        assert row["task_status"][0]["status"] == "completed"
        assert row["task_status"][0]["page"] is None
        assert "ROOK_FIXTURE" not in json.dumps(row)
        assert model.tasks == model.verifications == 1
        check_listeners(child, address)
        # Signal only the verified direct child belonging to this temporary unit.
        fd = os.pidfd_open(int(child.name))
        try:
            assert (child / "exe").resolve() == BIN / "rookd"
            assert child.name in Path(f"/proc/{first}/task/{first}/children").read_text().split()
            signal.pidfd_send_signal(fd, signal.SIGKILL)
        finally:
            os.close(fd)
        second, child, again = wait_until(lambda: ready(first))
        assert first != second and peer == again
        assert int(ctl("show", name, "-p", "NRestarts", "--value")) >= 1
        probe()
        check_listeners(child, address)
        assert probe(3, request) == dict(receipt=receipt, duplicate=True)
        page = probe(4, dict(receipt=receipt, action={"result": {"offset": 0, "source": None}}))
        assert page["page"]["text"].strip() == "ROOK_FIXTURE_RESULT", page
        assert model.tasks == model.verifications == 1
        assert probe(6, overview) == row
        invoke("rook", "devices", "tasks", device, "off")
        assert probe(6, overview) == {"enabled": False, "tasks": False}
        invoke("rook", "devices", "revoke", device)
        try:
            probe()
        except (ConnectionError, ssl.SSLError):
            pass
        else:
            raise AssertionError("revoked client still connected")
        ctl("stop", name)
        assert not child.exists() and not Path(f"/proc/{second}").exists()
        assert addr_file.read_text() == "external address marker"
        assert pin == invoke("rook", "devices", "identity")
        print("PASS private keys, isolated service, controller, terminal QR, pairing, no HTTP/ACP listeners, task permissions, task overview, crash recovery, deduplicated replay, result, authenticated reconnect, revocation, stable IDs, stop")
    finally:
        ctl("stop", name, check=False)
        unit.unlink()
        ctl("daemon-reload")


with tempfile.TemporaryDirectory(prefix="rook-smoke-", dir=RUNTIME) as tmp:
    with ThreadingHTTPServer(("127.0.0.1", 0), Model) as model:
        model.tasks = model.verifications = 0
        threading.Thread(target=model.serve_forever, daemon=True).start()
        try:
            run(Path(tmp), model)
        finally:
            model.shutdown()
