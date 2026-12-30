"""Exercise real Rook binaries via a forced private relay in two disposable Windows homes."""
import contextlib
import http.client
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile
import time

TARGET = Path(__file__).resolve().parents[3] / "target"


def environment(home):
    return dict(os.environ, ROOK_HOME=str(home), ROOK_CONFIG_DIR=str(home))


def devices(home, *args):
    out = subprocess.run(
        [home.parent / "rook.exe", "--json", "devices", *args],
        cwd=home, env=environment(home), capture_output=True, check=True,
        creationflags=subprocess.CREATE_NO_WINDOW, timeout=45,
    )
    return json.loads(out.stdout)


def seed(home, registration):
    home.mkdir()
    identity = devices(home, "identity", "--init", "--export-cert", home / "pub.der")
    # These synthetic registrations let the test verify which ID was removed.
    # No real phone or administrative service credentials are used.
    records = [
        dict(host=identity["pin"], phone=phone * 64, route="home", policy="a" * 64,
             id=identifier * 32, tasks=False)
        for phone, identifier in [("b", registration), ("c", "3")]
    ]
    (home / "controllers" / "devices.json").write_text(json.dumps(records))
    return identity["pin"]


def wait_ready(process, log, ready):
    for _ in range(150):
        if process.poll() is not None:
            break
        if ready():
            return
        time.sleep(0.1)
    raise RuntimeError(log.read_bytes()[-500:])


@contextlib.contextmanager
def child(home, binary, *args):
    log = home / (binary + ".log")
    with log.open("wb") as out:
        process = subprocess.Popen(
            [home.parent / binary, *args], cwd=home, env=environment(home),
            stdout=out, stderr=out, creationflags=subprocess.CREATE_NO_WINDOW,
        )
        try:
            yield process, log
        finally:
            if process.poll() is None:
                process.kill()
            process.wait(10)


@contextlib.contextmanager
def controller(home, address, descriptor):
    with child(home, "rookd.exe", "--port", "0", "--controller-bind", address,
               "--controller-peer=" + descriptor) as (process, log):
        admin = home / "rookd.addr"
        wait_ready(process, log, lambda: admin.exists() and b"rook controller:" in log.read_bytes())
        try:
            yield
        finally:
            endpoint = admin.read_text().strip().removeprefix("http://")
            assert endpoint.startswith("127.0.0.1:")
            connection = http.client.HTTPConnection(endpoint, timeout=5)
            try:
                connection.request("POST", "/api/shutdown", '{"force":true}',
                                   {"Content-Type": "application/json"})
                assert connection.getresponse().status == 200
            finally:
                connection.close()
            process.wait(12)


def check(root):
    for name in ("rook.exe", "rookd.exe"):
        shutil.copyfile(TARGET / "debug" / name, root / name)
    # The fixture uses the same pipe implementation as the shipping helper.
    # It alone trusts the test CA and disables every direct IP transport.
    fixture = TARGET / "private-relay/release/examples/revocation_fixture.exe"
    shutil.copyfile(fixture, root / "rook-bridge.exe")
    first, second = root / "first", root / "second"
    pins = {first: seed(first, "1"), second: seed(second, "2")}
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        destination = "127.0.0.1:" + str(sock.getsockname()[1])

    with child(second, "rook-bridge.exe", "serve", destination) as (relay, log):
        wait_ready(relay, log, lambda: b"\n" in log.read_bytes())
        descriptor = log.read_text().splitlines()[0]
        assert "@https://127.0.0.1" in descriptor
        for src, dst in [(first, second), (second, first)]:
            devices(src, "trust-revoker", "--pin", pins[dst], "--cert", dst / "pub.der",
                    "--address", "iroh:" + descriptor)
        devices(first, "revoke", "1" * 32)
        # The relay is online but the receiving controller is not.
        before = time.monotonic()
        assert devices(first, "sync-revocations")["pending"] == 1
        elapsed = time.monotonic() - before
        print(f"Offline acknowledgement withheld after {elapsed:.2f} s")
        assert elapsed < 20, "closed tunnel kept the bridge blocked on stdin"
        assert len(devices(second, "list")["devices"]) == 2
        with controller(second, destination, descriptor), controller(first, "127.0.0.1:0", descriptor):
            for _ in range(100):
                if devices(first, "revokers")["peers"][0]["pending"] == 0:
                    break
                time.sleep(0.2)
            else:
                raise RuntimeError("no acknowledgement")
            assert [d["id"] for d in devices(second, "list")["devices"]] == ["3" * 32]
            assert devices(second, "revokers")["peers"][0]["pending"] == 0
            assert any(row["action"] == "peer_revoke" and row["device"] == "2" * 32
                       for row in devices(second, "activity")["activity"])


if __name__ == "__main__":
    if not __debug__ or os.name != "nt":
        raise RuntimeError("Run on Windows without Python optimization flags")
    with tempfile.TemporaryDirectory(dir=TARGET) as folder:
        check(Path(folder))
    print("OK: offline queue, forced HTTPS relay, mutual TLS, acknowledgement and audit")
