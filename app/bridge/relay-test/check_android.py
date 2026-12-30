"""Check the real Android controller against an isolated Windows daemon using an emulator or adb reverse."""
import contextlib
import hashlib
import time
import http.client
from concurrent.futures import ThreadPoolExecutor
import json
import re
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
from threading import Timer
from pathlib import Path

from check_revocation import TARGET, child, devices, environment, wait_ready


def adb(serial, *args, timeout=90):
    result = subprocess.run(["adb", "-s", serial, *args], capture_output=True, timeout=timeout)
    if result.returncode:
        raise RuntimeError(result.stderr.decode(errors="replace")[-500:])
    return result.stdout.decode(errors="replace")


def instrument(serial, test, **params):
    extra = [word for key, value in params.items() for word in ("-e", key, str(value))]
    out = adb(serial, "shell", "am", "instrument", "-w", "-r", "-e", "fixture", "rook",
              "-e", "class", "dev.rook.rook_app." + test, *extra,
              "dev.rook.rook_app.debug.test/androidx.test.runner.AndroidJUnitRunner",
              timeout=300 if params.get("stage") == "limits" else 90)
    if "OK (1 test)" not in out:
        raise RuntimeError(out[-1400:])
    return out


def emulator(serial):
    return serial.startswith(("emulator-", "127.0.0.1:")) and adb(
        serial, "shell", "getprop", "ro.kernel.qemu").strip() == "1"


@contextlib.contextmanager
def reverse(serial):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    if emulator(serial):
        yield f"127.0.0.1:{port}", port
        return
    incoming = int(adb(serial, "reverse", "tcp:0", f"tcp:{port}").strip())
    try:
        yield f"127.0.0.1:{port}", incoming
    finally:
        adb(serial, "reverse", "--remove", f"tcp:{incoming}")


@contextlib.contextmanager
def bridge(home, address, direct):
    if not direct:
        yield {}
        return
    binary = "emulator_host.exe"
    source = Path(__file__).resolve().parents[1] / "target/release/examples" / binary
    shutil.copyfile(source, home.parent / binary)
    with child(home, binary, address) as (proc, log):
        wait_ready(proc, log, lambda: b"\n" in log.read_bytes())
        peer = log.read_text().splitlines()[0]
        if not re.fullmatch(r"[a-f0-9]{64}@emulator:[0-9]{1,5}", peer):
            raise RuntimeError("Invalid local bridge descriptor")
        yield {"directPeer": peer}


def check(serial, root, direct=False, model=None, files=False, picker=None):
    if (files or picker) and not emulator(serial):
        raise RuntimeError('File fixture requires emulator')
    if direct and not emulator(serial):
        raise RuntimeError("Use the disposable Android emulator for the direct fixture")
    instrument(serial, "HistoryTest")
    output = instrument(serial, "ControllerTest#publicPin")
    phone = re.search(r"phonePin=([0-9a-f]{64})", output)[1]
    print("OK: encrypted history and phone identity", flush=True)
    for name in ("rook.exe", "rookd.exe"):
        shutil.copyfile(TARGET / "debug" / name, root / name)
    link = TARGET / "debug/examples/rook_link.exe"
    home = root / "host"
    home.mkdir()
    workspace = root / "project"
    workspace.mkdir()
    config = ""
    if model:
        assert emulator(serial)
        (workspace / "fixture.txt").write_text("ROOK_FIXTURE_RESULT")
        config = f"""
[agent]
model="fixture"
[models.fixture]
api="openai"
model="test"
url="http://127.0.0.1:{model.server_port}/v1"
proxy="direct"
"""
    (home / "config.toml").write_text(config)
    env = environment(home)
    subprocess.run([link, "setup", workspace], input=secrets.token_hex(32) + "\n",
                   text=True, cwd=home, env=env, timeout=15, check=True)
    pin = devices(home, "identity", "--init", "--export-cert", home / "pub.der")["pin"]
    use_emulator = "yes" if emulator(serial) else "no"
    with reverse(serial) as (address, port), reverse(serial) as (endpoint, remote), \
         child(home, "rookd.exe", "--port", "0", "--controller-bind", address) as (daemon, log):
        wait_ready(daemon, log, lambda: b"rook controller:" in log.read_bytes())
        with bridge(home, address, direct) as extra, subprocess.Popen(
                [link, "pair", endpoint, "phone"], text=True, cwd=home,
                env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as pair:
            timer = Timer(45, pair.kill)
            timer.start()
            try:
                invite = json.loads(pair.stdout.readline())["invite"]
                with ThreadPoolExecutor(max_workers=1) as pool:
                    worker = pool.submit(instrument, serial, "ControllerTest#registeredLookup",
                                         hostPin=pin, emulator=use_emulator, alerts="yes" if model else "no",
                                         invite=invite, pairPort=remote, controllerPort=port, **extra)
                    if json.loads(pair.stdout.readline())["fingerprint"] != phone:
                        pair.kill()
                        raise RuntimeError("Incorrect test device")
                    tail, _ = pair.communicate(phone[-8:] + " on\n", timeout=15)
                    assert pair.returncode == 0
                    receipt = json.loads(tail)
                    assert receipt["confirmed"] is True, "Phone did not acknowledge the registration"
                    registered = receipt["registered"]
                    print("OK: confirmed pinned pairing", flush=True)
                    try:
                        output = worker.result(timeout=90)
                        if model:
                            assert model.tasks == model.verifications == 1
                            print("OK: one verified task and a status-only scheduled notification")
                        if direct:
                            samples = re.findall(r"routeSample=(direct|lan) (\d+)", output)
                            assert [r for r, _ in samples] == ["direct", "lan", "direct"], samples
                            print("OK: " + ", ".join(f"{r} {ms}ms" for r, ms in samples) +
                                  ", incorrect host pin rejected")
                    except Exception:
                        print(log.read_text(errors="replace")[-450:])
                        raise
                assert [row["id"] for row in devices(home, "list")["devices"]] == [registered]
            finally:
                timer.cancel()
                if pair.poll() is None:
                    pair.kill()
    if picker:
        with reverse(serial) as (address, port), child(
                home, "rookd.exe", "-C", workspace, "--port", "0", "--controller-bind", address,
                "--controller-file-device", registered) as (daemon, log):
            wait_ready(daemon, log, lambda: b"rook controller:" in log.read_bytes())
            picker(serial, root, home, registered, pin, address, port)
        return
    if files:
        page = 4608 * 24
        content = bytes(i % 251 for i in range(3 * page + 351))
        digest = hashlib.sha256(content).hexdigest()
        folder = home / "phone-inbox" / f"{registered}-{digest}-{len(content)}"
        for stage in ("start", "resume", "limits", "revoke"):
            with reverse(serial) as (address, port), child(
                    home, "rookd.exe", "-C", workspace, "--port", "0", "--controller-bind", address,
                    "--controller-file-device", registered) as (daemon, log):
                wait_ready(daemon, log, lambda: b"rook controller:" in log.read_bytes())
                with ThreadPoolExecutor(max_workers=1) as pool:
                    worker = pool.submit(instrument, serial, "ControllerTest#inbox", hostPin=pin,
                                         registration=registered, controllerPort=port, emulator="yes", stage=stage)
                    if stage == "start":
                        deadline = time.monotonic() + 70
                        part = folder / "002.part"
                        while not part.exists():
                            if worker.done():
                                print("early termination", log.read_text(errors="replace")[-350:], flush=True)
                                raise RuntimeError(worker.result()[-300:])
                            assert time.monotonic() < deadline, "missing partial file"
                            time.sleep(.01)
                        daemon.kill()
                        daemon.wait(10)
                        assert not (folder / "received.bin").exists()
                        n = part.stat().st_size
                        assert 0 < n < page
                        print(f"OK: daemon killed after {2*page+n} bytes", flush=True)
                    if stage == "revoke":
                        part = root_inbox / f"{registered}-{key}-65536" / "000.part"
                        deadline = time.monotonic() + 40
                        while part.stat().st_size == 1:
                            if worker.done():
                                raise RuntimeError(worker.result()[-300:])
                            assert time.monotonic() < deadline
                            time.sleep(.01)
                        devices(home, "revoke", registered)
                        stopped = part.stat().st_size
                        assert 1 < stopped < 65536
                    try:
                        output = worker.result(timeout=310 if stage == "limits" else 90)
                    except Exception:
                        parts = list((home / "phone-inbox").glob("*/*.part"))
                        print(stage, "partial bytes", sum(part.stat().st_size for part in parts), flush=True)
                        print(log.read_text(errors="replace")[-350:],flush=True)
                        raise
                    if stage == "start":
                        sample = re.search(r"fileSample=(\d+) (\d+)", output)
                        print(f"OK: {page} bytes, 24 TLS connections {sample[1]} ms, one TLS {sample[2]} ms")
                    if stage == "revoke":
                        assert part.stat().st_size == stopped
                        assert not (part.parent / "received.bin").exists()
                        assert devices(home, "list")["devices"] == []
                        print(f"OK: revoked during active batch, stopped at {stopped} bytes")
                    if stage == "limits":
                        elapsed = int(re.search(r"fileLimitMs=(\d+)", output)[1])
                        expected = bytes([255]) * (8 * 1024 * 1024)
                        key = hashlib.sha256(expected).hexdigest()
                        root_inbox = home / "phone-inbox"
                        full = root_inbox / f"{registered}-{key}-{len(expected)}"
                        assert (full / "received.bin").read_bytes() == expected
                        assert len(list(root_inbox.iterdir())) == 8
                        assert len(list(root_inbox.glob("*/received.bin"))) == 2
                        print(f"OK: verified 8 MiB in {elapsed} ms, oversized and ninth transfer refused")
        assert list(folder.iterdir()) == [folder / "received.bin"]
        assert (folder / "received.bin").read_bytes() == content
        print(f"OK: resumed and verified {len(content)} bytes after restart")
    if model:
        # Node 22+ provides WebSocket without installing a package.
        with reverse(serial) as (address, port), child(
                home, "rookd.exe", "-C", workspace, "--port", "0", "--controller-bind", address,
                "--controller-chat-device", registered, "--controller-chat-approvals") as (daemon, log):
            admin = home / "rookd.addr"
            wait_ready(daemon, log, lambda: admin.exists() and b"rook controller:" in log.read_bytes())
            script = """
                const ws = new WebSocket(process.argv[1]);
                ws.onopen = () => ws.send(JSON.stringify({type:"prompt",session:null,text:"ROOK_TEST_APPROVAL_ALERT"}));
                ws.onmessage = e => {
                    if (JSON.parse(e.data).type === "approval") console.log("ready");
                };
                setTimeout(()=>process.exit(1),45000);
            """
            url = admin.read_text().strip().replace("http://127.0.0.1:", "ws://127.0.0.1:") + "/api/chat"
            assert re.fullmatch(r"ws://127[.]0[.]0[.]1:[0-9]+/api/chat", url)
            def post(path, value):
                with contextlib.closing(http.client.HTTPConnection(
                        "127.0.0.1", int(url.split(":")[2].split("/")[0]), timeout=10)) as conn:
                    conn.request("POST", "/api/tasks" + path, json.dumps(value),
                                 {"Content-Type": "application/json", "X-Rook-Api": "1"})
                    response = conn.getresponse()
                    result = response.read()
                    assert response.status == 200, result[:250]
                    return json.loads(result)

            schedule = "01" + "A" * 24
            post("", {"id": schedule, "spec": {
                "goal": "Read fixture.txt and return ROOK_FIXTURE_PROMPT result",
                "workspace": str(workspace), "timing": "every 1d", "timezone": "Europe/Moscow",
                "stance": "readonly", "max_seconds": 120, "max_tokens": 65536, "max_iterations": 2}})
            post(f"/{schedule}/control", "disable")
            session = post(f"/{schedule}/control", "run_now")["pending"]
            try:
                instrument(serial, "ControllerTest#scheduledReport", hostPin=pin, registration=registered,
                           controllerPort=port, emulator="yes", session=session)
            except Exception:
                print("daemon", daemon.poll(), "calls", model.tasks, model.verifications, log.read_text(errors="replace")[-800:])
                raise
            print("OK: scheduled run, status-only Android job, notification and foreground report")
            with subprocess.Popen(["node","-e",script,url], cwd=home, stdout=subprocess.PIPE,
                                  text=True, creationflags=subprocess.CREATE_NO_WINDOW) as prompt:
                try:
                    assert prompt.stdout.readline().strip() == "ready", log.read_text()[-500:]
                    instrument(serial,"ControllerTest#approvalAlert",hostPin=pin,registration=registered,
                               controllerPort=port, emulator="yes")
                    assert not (workspace / "never.txt").exists()
                    print("OK: background approval notification without execution")
                finally:
                    prompt.kill()
    print("OK: pinned pairing, registered TLS, task permission, receipt lookup and local denial")


if __name__ == "__main__":
    if not __debug__ or len(sys.argv) not in (2, 3) or sys.argv[2:] not in ([], ["--direct"], ["--alerts"], ["--files"]):
        raise SystemExit("Usage: python check_android.py SERIAL [--direct|--alerts|--files] (requires Python assertions)")
    with tempfile.TemporaryDirectory(dir=TARGET) as folder:
        if "--alerts" in sys.argv[2:]:
            from http.server import ThreadingHTTPServer
            from threading import Thread
            import runpy
            fixture = Path(__file__).resolve().parents[2] / "integration/fixture_model.py"
            with ThreadingHTTPServer(("127.0.0.1", 0), runpy.run_path(str(fixture))["Model"]) as model:
                model.tasks = model.verifications = 0
                Thread(target=model.serve_forever, daemon=True).start()
                try:
                    check(sys.argv[1], Path(folder), model=model)
                finally:
                    model.shutdown()
        else:
            check(sys.argv[1], Path(folder), direct="--direct" in sys.argv[2:], files="--files" in sys.argv[2:])
