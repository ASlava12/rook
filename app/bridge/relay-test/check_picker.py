"""Flutter + Android DocumentsUI + live Windows daemon. Disposable read-only RookInbox AVD only."""
import argparse
import hashlib
import select
import socket
import socketserver
import threading
from contextlib import ExitStack
from pathlib import Path
import re
import secrets
import subprocess
import tempfile
import time
from xml.etree import ElementTree

from check_android import TARGET, adb, bridge, check, emulator, instrument

SERIAL = "emulator-5586"
PACKAGE = "dev.rook.rook_app.debug"


def shell(*args):
    return adb(SERIAL, "shell", *args).strip()


def require_disposable():
    processes = subprocess.check_output([
        "powershell.exe", "-NoProfile", "-Command",
        "Get-CimInstance Win32_Process -Filter \"name='qemu-system-x86_64-headless.exe'\" | "
        "Select-Object -ExpandProperty CommandLine",
    ], text=True)
    if (not re.search(r" -avd RookInbox -port 5586 -read-only ", processes)
            or not emulator(SERIAL) or adb(SERIAL, "emu", "avd", "name").splitlines()[0] != "RookInbox"):
        raise RuntimeError("Requires the throwaway RookInbox emulator on 5586 in read-only mode")


def screen():
    path = "/data/local/tmp/rook-picker.xml"
    if "dumped to:" not in shell("uiautomator", "dump", path):
        return []
    return list(ElementTree.fromstring(shell("cat", path)).iter("node"))


def label(node):
    return node.get("text") or node.get("content-desc", "")


def find(expected, tap=False, attempts=5):
    for _ in range(attempts):
        time.sleep(.45)
        nodes = screen()
        for node in nodes:
            if expected in label(node):
                if tap:
                    x, y, right, bottom = map(int, re.findall(r"\d+", node.get("bounds")))
                    shell("input", "tap", str((x + right)//2), str((y + bottom)//2))
                return nodes
    raise AssertionError((expected, [label(n)[:55] for n in nodes if label(n)][:16]))


def unlock(pin):
    nodes = find("Открыть Rook", True)
    assert not any("RookNote" in label(n) or "RookImage" in label(n) for n in nodes)
    prompt = find("Открыть Rook")
    assert any(n.get("resource-id") == "com.android.systemui:id/lockPassword" for n in prompt)
    require_disposable()
    shell("input", "text", pin)
    shell("input", "keyevent", "ENTER")


class Loopback(socketserver.ThreadingTCPServer):
    daemon_threads = True
    allow_reuse_address = True


def exercise(serial, root, home, registration, host_pin, address, port, *, handoff):
    dropped = threading.Event()

    class Forward(socketserver.BaseRequestHandler):
        def handle(self):
            # Forward opaque TLS. Disconnect before returning the first durable ACK.
            with socket.create_connection(("127.0.0.1", port), timeout=10) as upstream:
                client = self.request
                while True:
                    ready, _, _ = select.select([client, upstream], [], [], 15)
                    if not ready:
                        return
                    for src in ready:
                        data = src.recv(65536)
                        if not data:
                            return
                        if src is upstream and not dropped.is_set():
                            part = next((home / "phone-inbox").glob("*/000.part"), None)
                            if part and part.stat().st_size == 4608:
                                self.server.shutdown()
                                self.server.server_close()
                                dropped.set()
                                return
                        (client if src is upstream else upstream).sendall(data)

    with ExitStack() as stack:
        def listen(local_port):
            server = stack.enter_context(Loopback(("127.0.0.1", local_port), Forward))
            threading.Thread(target=server.serve_forever, args=(.02,), daemon=True).start()
            stack.callback(server.shutdown)
            return server.server_address[1]

        extra = stack.enter_context(bridge(home, address, handoff))
        lan = listen(0) if handoff else port
        instrument(serial, "ControllerTest#pickerProfile", hostPin=host_pin,
                   registration=registration, controllerPort=lan, emulator="yes", **extra)
        def verify(index, nodes):
            if not handoff:
                return
            labels = " ".join(label(n) for n in nodes)
            assert dropped.is_set()
            if index == 0:
                assert "LAN → Прямой P2P" in labels and "Докачка с отметки 4608 байт" in labels, labels
                listen(lan)
                print("OK: dropped LAN ACK, resumed over direct P2P from 4608", flush=True)
            else:
                assert "LAN" in labels and "P2P" not in labels, labels
                print("OK: LAN restored", flush=True)
        documents(serial, root, home, registration, verify)


def documents(serial, root, home, registration, verify):
    require_disposable()
    assert shell("locksettings", "get-disabled") == "true"
    pin = str(secrets.randbelow(900000) + 100000)
    shell("locksettings", "set-pin", pin)
    assert shell("locksettings", "get-disabled") == "false"
    samples = {
        "RookNote.txt": b"Rook test document\n" * 7400,
        "RookImage.png": (TARGET.parent / "app/android/app/src/main/res/mipmap-hdpi/ic_launcher.png").read_bytes(),
        "RookLarge.txt": b"a" * (8*1024*1024 + 1),
    }
    for name, data in samples.items():
        src = root / name
        src.write_bytes(data)
        dst = "/sdcard/Download/" + name
        adb(serial, "push", str(src), dst)
        shell("am", "broadcast", "-a", "android.intent.action.MEDIA_SCANNER_SCAN_FILE", "-d", "file://" + dst)
    shell("am", "start", "-n", PACKAGE + "/dev.rook.rook_app.MainActivity")
    time.sleep(2)
    unlock(pin)
    find("RookInboxPC", True)
    find("Отправить файл на ПК", True)
    inbox = home / "phone-inbox"
    for index, (name, data) in enumerate(samples.items()):
        find("Выбрать файл", True)
        find(name, True)
        unlock(pin)
        if name == "RookLarge.txt":
            find("Максимальный размер")
        else:
            find(name)
        assert not shell("run-as", PACKAGE, "find", "cache", "-name", name)
        assert len(list(inbox.glob("*"))) == index
        if name == "RookLarge.txt":
            print("OK: oversized picker input rejected without staging", flush=True)
            break
        find("Отправить на ПК", True)
        verify(index, find("ПК подтвердил размер", attempts=22))
        digest = hashlib.sha256(data).hexdigest()
        saved = inbox / f"{registration}-{digest}-{len(data)}" / "received.bin"
        assert saved.read_bytes() == data
        assert not shell("run-as", PACKAGE, "find", "cache", "-name", name)
        print(f"OK: {name}, {len(data)} bytes after unlock and explicit send", flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run with Python assertions enabled")
    parser = argparse.ArgumentParser()
    parser.add_argument("--handoff", action="store_true")
    options = parser.parse_args()
    require_disposable()
    instrument(SERIAL, "ControllerTest#boundedDocument")
    print("OK: bounded input without size metadata, cancellation and exact limit", flush=True)
    with tempfile.TemporaryDirectory(dir=TARGET) as folder:
        check(SERIAL, Path(folder), picker=lambda *args: exercise(*args, handoff=options.handoff))
