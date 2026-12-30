"""Kill an isolated CLI between a side effect and its receipt, then inspect with rookd."""
from urllib.error import HTTPError
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import time
from urllib.request import build_opener, ProxyHandler, Request

root = Path(__file__).resolve().parents[2]
bins = Path(os.environ.get("ROOK_TEST_BIN", root / "target/debug")).resolve()
suffix = ".exe" if os.name == "nt" else ""
opener = build_opener(ProxyHandler({}))


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = request["messages"]
        if "Classify whether" in messages[0]["content"]:
            answer = '{"action":"finish"}'
        else:
            self.server.requests.append(request)
            answer = "OK"
        stream = request.get("stream")
        reply = {"role": "assistant", "content": answer}
        stop = "stop"
        if answer == "OK" and self.server.run_next:
            self.server.run_next = False
            reply = {"role": "assistant", "tool_calls": [{
                "index": 0, "id": "write-marker", "type": "function",
                "function": {"name": "run_command", "arguments": json.dumps({"command": "python -B effect.py"})}}]}
            stop = "tool_calls"
        data = json.dumps({"model": "fixture", "choices": [{
            "index": 0, "finish_reason": stop, "delta" if stream else "message": reply}]})
        if stream:
            data = f"data: {data}\n\ndata: [DONE]\n\n"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream" if stream else "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data.encode())


def verify(home, server):
    project = home / "repo & context"
    project.mkdir()
    env = dict(os.environ, ROOK_HOME=str(home), ROOK_CONFIG_DIR=str(home), NO_PROXY="127.0.0.1")

    def cli(*args):
        result = subprocess.run([bins / ("rook" + suffix), *args], env=env, cwd=project,
                                capture_output=True, input="", text=True, encoding="utf-8", timeout=40)
        assert result.returncode == 0, result.stderr[-500:]
        return result.stdout

    (home / "config.toml").write_text(f"""
[agent]
install_servers=false
model="fixture"
[models.fixture]
api="openai"
model="fixture"
url="http://127.0.0.1:{server.server_port}/v1"
proxy="direct"
""", encoding="utf-8")
    (project / "effect.py").write_text("""
from pathlib import Path
import time
with open('marker', 'a') as f:
    f.write('X')
for _ in range(150):
    if Path('release').exists():
        break
    time.sleep(.1)
""", encoding="utf-8")
    server.run_next = False
    server.requests = []
    session = json.loads(cli("--json", "run", "Reply OK."))["session"]
    server.run_next = True
    args = [bins / ("rook" + suffix), "--json", "-y", "run", "--session", session,
            "Run python -B effect.py exactly once."]
    marker = project / "marker"
    child = subprocess.Popen(args, cwd=project, env=env, stdin=subprocess.DEVNULL,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        for _ in range(300):
            if marker.exists() and marker.stat().st_size:
                break
            if child.poll() is not None:
                raise AssertionError(child.communicate())
            time.sleep(.1)
        else:
            raise TimeoutError("test command did not start")
    finally:
        if child.poll() is None:
            child.kill()
        (project / "release").touch()
        child.communicate(timeout=20)
    assert marker.read_bytes() == b"X"
    # Reopen autonomously with the same tool call before a human has reviewed
    # the effect. The provider tries to repeat it despite the recovery warning.
    server.run_next = True
    server.requests = []
    retry = subprocess.run(args, cwd=project, env=env, input="", capture_output=True,
                           encoding="utf-8", timeout=40)
    assert not server.run_next
    assert retry.returncode == 2, (retry.returncode, retry.stdout[-500:], retry.stderr[-500:])
    assert "recovery" in retry.stdout, retry.stdout[-500:]
    assert any("unknown results" in str(m.get("content")) for q in server.requests
               for m in q["messages"] if m["role"] == "tool")
    assert marker.read_bytes() == b"X"
    addr = home / "rookd.addr"
    process = subprocess.Popen([bins / ("rookd" + suffix), "--port", "0"], env=env, cwd=project,
                               stdout=subprocess.DEVNULL)
    try:
        for _ in range(250):
            assert process.poll() is None
            if addr.exists() and addr.read_text().strip().startswith("http://127.0.0.1:"):
                break
            time.sleep(.1)
        else:
            raise TimeoutError("rookd startup timeout")
        origin = addr.read_text().strip()
        url = f"{origin}/api/sessions/{session}/recovery"

        def report(query=""):
            with opener.open(url + query, timeout=10) as response:
                return json.load(response)

        states = report()
        owner = next(row for row in states if row["session"] == session)
        assert len(owner["unknown"]) == 1, (owner["status"], owner["pending"])
        op, = owner["unknown"]
        assert op["session"] == session and op["tool"] == "run_command"

        # Flutter requests the projected family page, while older clients
        # and CLI use the full execution records at the unqualified URL.
        page = report("?family=true")
        assert page["root"] == session and page["next"] is None
        row, = page["owners"]
        assert set(row) == {"session", "workspace", "status", "unknown"}
        assert row["session"] == session and row["unknown"] == [op]
        assert row["workspace"].endswith(project.name)
        assert not report(f"?family=true&after={session}")["owners"]

        def review(note):
            data = json.dumps({"operation": op["id"], "note": note}).encode()
            request = Request(url, data, {"Content-Type": "application/json", "X-Rook-Api": "1"})
            with opener.open(request, timeout=10) as response:
                return json.load(response)

        def rejected(note, status):
            try:
                review(note)
            except HTTPError as exc:
                assert exc.code == status, exc.code
            else:
                raise AssertionError("invalid review accepted")

        rejected("  ", 400)
        rejected("я" * 2049, 400)
        assert report()[0]["unknown"] == [op]
        note = "Checked marker on disk, one X"
        assert review(note) == {"acknowledged": op["id"]}
        rejected(note, 409)
        assert report()[0]["unknown"] == []
        assert report("?family=true") == {"root": session, "owners": [], "next": None}
        assert marker.read_bytes() == b"X"
    finally:
        process.terminate()
        process.wait(timeout=15)
    reopened = json.loads(cli("--json", "session", "recovery", session, "--family"))
    assert next(row for row in reopened if row["session"] == session)["unknown"] == []
    history = json.loads(cli("--json", "session", "history", session))
    assert json.dumps(history).count(note) == 1
    assert marker.read_bytes() == b"X"


(root / "target").mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(dir=root / "target", prefix="recovery-") as tmp, \
        ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        verify(Path(tmp), server)
    finally:
        server.shutdown()
print("Crash review verified")
