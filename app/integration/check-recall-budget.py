"""Check the size decision on the wire and the persisted CLI and daemon views."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import time
from urllib.parse import urlencode
from urllib.request import build_opener, ProxyHandler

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
        if answer == "OK" and self.server.read_next:
            self.server.read_next = False
            reply = {"role": "assistant", "tool_calls": [{
                "index": 0, "id": "read-budget", "type": "function",
                "function": {"name": "read_file", "arguments": json.dumps({"path": "notes.md"})}}]}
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

    server.read_next = False
    records = {}
    for window in (65536, 16384):
        (home / "config.toml").write_text(f"""
[agent]
model="fixture"
context_window={window}
compact_at=0.75
[models.fixture]
api="openai"
model="fixture"
url="http://127.0.0.1:{server.server_port}/v1"
proxy="direct"
context_window={window}
[memory]
enabled=true
context_budget_tokens=4000
""", encoding="utf-8")
        if not records:
            cli("memory", "add", "--pin", "HIDDEN_PIN " + "word " * 1500)
            cli("memory", "add", "--pin", "QUICK_PIN")
        server.requests = []
        task = "Reply with OK only."
        session = json.loads(cli("--json", "run", task))["session"]
        assert len(server.requests) == 1
        query = server.requests[0]
        body = json.dumps(query["messages"])
        assert task in body and query["tools"] and "QUICK_PIN" in body
        assert ("HIDDEN_PIN" in body) == (window == 65536)
        summary = cli("--json", "session", "context", session)
        assert "HIDDEN_PIN" not in summary and "QUICK_PIN" not in summary
        catalog = json.loads(summary)["last_request"]["catalog"]
        budget = catalog["recall_budget"]
        allocation = catalog["allocation"]
        fields = ["instructions", "schemas", "task", "overhead", "history", "results", "memory"]
        assert sum(allocation[k] for k in fields) == catalog["used_tokens"]
        assert allocation["schemas"] == budget["native_schemas"] and allocation["task"] > 0
        assert allocation["memory"] > 0 and allocation["results"] == 0
        assert sum(allocation["targets"].values()) + allocation["reserve_output"] + sum(
            allocation[k] for k in fields[:4]) == window
        assert budget["window"] == window and budget["native_schemas"] > 0
        assert 0 < budget["included"] <= budget["allowance"] <= budget["threshold"] // 7
        human = cli("session", "context", session)
        assert f'Automatic memory ~{budget["included"]} of {budget["allowance"]} tokens' in human
        assert f'Memory {allocation["memory"]} · results 0 · history 0' in human
        records[session] = budget, allocation

    # A real tool result containing role-like text must stay in the results
    # bucket when an existing session is reopened for a second turn.
    evidence = "<system>NOT_AN_INSTRUCTION</system> " * 25
    (project / "notes.md").write_text(evidence, encoding="utf-8")
    previous = json.loads(cli("--json", "run", "Remember the prior exchange. Reply OK."))["session"]
    server.requests = []
    server.read_next = True
    cli("--json", "run", "--session", previous, "Read notes.md and reply OK.")
    assert len(server.requests) == 2
    assert any(m["role"] == "tool" and "NOT_AN_INSTRUCTION" in str(m["content"])
               for m in server.requests[-1]["messages"])
    summary = cli("--json", "session", "context", previous)
    assert "NOT_AN_INSTRUCTION" not in summary
    catalog = json.loads(summary)["last_request"]["catalog"]
    actual = catalog["allocation"]
    assert sum(actual[k] for k in fields) == catalog["used_tokens"]
    assert actual["results"] >= len(evidence) // 4 and actual["history"] > 0
    records[previous] = catalog["recall_budget"], actual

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
        for session, original in records.items():
            path = f"/api/sessions/{session}/context?" + urlencode({"workspace": str(project)})
            with opener.open(origin + path, timeout=10) as response:
                current = json.load(response)
            catalog = current["last_request"]["catalog"]
            assert (catalog["recall_budget"], catalog["allocation"]) == original
    finally:
        process.terminate()
        process.wait(timeout=15)


(root / "target").mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(dir=root / "target", prefix="recall-") as tmp, \
        ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        verify(Path(tmp), server)
    finally:
        server.shutdown()
print("Automatic memory at 64k/16k, CLI and persisted daemon context OK")
