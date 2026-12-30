"""Isolated daemon restart after a successful tool and a rejected provider request."""
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
from urllib.request import build_opener, ProxyHandler, Request

ROOT = Path(__file__).resolve().parents[2]
BIN = Path(os.environ.get("ROOK_TEST_BIN", ROOT / "target/debug")).resolve()
DAEMON = BIN / ("rookd.exe" if os.name == "nt" else "rookd")
HTTP = build_opener(ProxyHandler({}))
GOAL = "RECOVERY_5351 Run python -B effect.py exactly once. Inspect marker and report its contents."


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        stream = req.get("stream")
        model = req["model"]
        messages = req["messages"]
        system = messages[0]["content"]
        prompt = json.dumps(messages)
        reply = {"role": "assistant"}
        reason = "stop"
        if system.startswith("You are compacting"):
            self.server.compactions += 1
            reply["content"] = "One operation completed. Inspect the recorded result."
        elif "Classify whether" in system:
            reply["content"] = '{"action":"finish"}'
        elif "VERDICT:" in prompt:
            if messages[-1]["role"] == "tool":
                assert "X" in messages[-1]["content"]
                reply["content"] = "EVIDENCE: X\nVERDICT: holds"
            else:
                reply["tool_calls"] = [{"index": 0, "id": "verify-marker", "type": "function",
                                         "function": {"name": "read_file", "arguments": '{"path":"marker"}'}}]
                reason = "tool_calls"
        else:
            turns = self.server.turns.setdefault(model, [])
            if model == "after" and not self.server.overflow:
                self.server.overflow = prompt
                return self.respond(400, "application/json", json.dumps({
                    "error": {"code": "context_length_exceeded",
                              "message": "This model's maximum context length is 16384 tokens"}
                }))
            turns.append(prompt)
            if model == "before" and len(turns) > 1:
                return self.respond(400, "application/json", json.dumps({
                    "error": {"message": "fixture provider unavailable after confirmed effect"}
                }))
            if len(turns) <= 2:
                name, args = ("run_command", {"command": "python -B effect.py"}) if len(turns) == 1 else (
                    "read_file", {"path": "marker"})
                reply["tool_calls"] = [{"index": 0, "id": f"{model}-{len(turns)}", "type": "function",
                                        "function": {"name": name, "arguments": json.dumps(args)}}]
                reason = "tool_calls"
            else:
                reply["content"] = "The marker contains one X. The command ran once."
        data = json.dumps({"model": model, "choices": [{
            "index": 0, "finish_reason": reason, "delta" if stream else "message": reply}],
            "usage": {"prompt_tokens": 64, "completion_tokens": 12}})
        if stream:
            return self.respond(200, "text/event-stream", f"data: {data}\n\ndata: [DONE]\n\n")
        self.respond(200, "application/json", data)

    def respond(self, status, content_type, data):
        data = data.encode()
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


@contextmanager
def daemon(home, server, model):
    addr = home / "rookd.addr"
    addr.unlink(missing_ok=True)
    (home / "config.toml").write_text(f"""
[agent]
model="fixture"
tool_cycle_guard=false
install_servers=false
[models.fixture]
api="openai"
model="{model}"
url="http://127.0.0.1:{server.server_port}/v1"
proxy="direct"
[work]
retry_initial_secs=6
retry_max_secs=6
""", encoding="utf-8")
    env = dict(os.environ, ROOK_HOME=str(home), ROOK_CONFIG_DIR=str(home), NO_PROXY="127.0.0.1")
    child = subprocess.Popen([DAEMON, "--port", "0"], env=env, cwd=home / "repo",
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
    try:
        for _ in range(250):
            assert child.poll() is None
            if addr.exists() and addr.read_text().strip().startswith("http://127.0.0.1:"):
                break
            time.sleep(.1)
        else:
            raise TimeoutError("daemon startup")
        origin = addr.read_text().strip()

        def api(path, body=None):
            data = None if body is None else json.dumps(body).encode()
            request = Request(f"{origin}/api/{path}", data,
                              {"Content-Type": "application/json", "X-Rook-Api": "1"})
            with HTTP.open(request, timeout=10) as response:
                return json.load(response)
        yield api
    finally:
        if child.poll() is None:
            child.kill()
        child.wait(timeout=15)


def settled(api, task):
    for _ in range(300):
        run = api("work/" + task)
        if run["status"] not in ("queued", "running", "retry_wait"):
            return run
        if run["status"] == "retry_wait" and run["consecutive_failures"] == 1:
            return run
        time.sleep(.1)
    raise AssertionError((run["status"], run.get("reason")))


def verify(home, server):
    project = home / "repo"
    project.mkdir()
    (project / "effect.py").write_text(
        "with open('marker', 'a') as f:\n    f.write('X')\nprint('MARKER_COMMITTED')\n", encoding="utf-8")
    marker = project / "marker"
    with daemon(home, server, "before") as api:
        task = api("work", {"goal": GOAL, "workspace": str(project), "autonomous": True,
                            "max_iterations": 2, "max_seconds": 120, "max_tokens": 100000})["id"]
        first = settled(api, task)
        assert first["status"] == "retry_wait", first
        assert "fixture provider unavailable" in first["reason"], first["reason"]
        assert "MARKER_COMMITTED" in server.turns["before"][1], server.turns["before"][1][-700:]
        assert marker.read_bytes() == b"X"
        for state in api(f"sessions/{first['session']}/recovery"):
            assert not state["unknown"] and not state["background"] and not state["pending"], state
    with daemon(home, server, "after") as api:
        for state in api(f"sessions/{first['session']}/recovery"):
            assert not state["unknown"] and not state["background"] and not state["pending"], state
        for _ in range(150):
            if server.turns.get("after"):
                break
            time.sleep(.1)
        last = settled(api, task)
        assert last["status"] == "completed", (last["status"], last["reason"])
        assert last["session"] == first["session"] and last["generation"] == first["generation"]
        assert last["tokens"] > first["tokens"] > 0
        assert marker.read_bytes() == b"X"
        resumed = server.turns["after"]
        assert GOAL in server.overflow and "MARKER_COMMITTED" in server.overflow
        assert GOAL in resumed[0] and "MARKER_COMMITTED" in resumed[0], resumed[0][-640:]
        print("Context refusal recovered. Compactions:", server.compactions)
        assert "It was not repeated" in resumed[1]
        assert len(resumed) >= 3
        assert not any(row["unknown"] for row in api(f"sessions/{last['session']}/recovery"))
        print("OK: goal, session, generation and tool result retained after provider outage and model switch")
        print("OK: different call ID, one physical append, new read and completed verification")


if __name__ == "__main__":
    if not __debug__:
        sys.exit("Run with assertions enabled")
    with tempfile.TemporaryDirectory(dir=ROOT / "target", prefix="provider-recovery-") as tmp, \
            ThreadingHTTPServer(("127.0.0.1", 0), Provider) as provider:
        provider.turns = {}
        provider.compactions = 0
        provider.overflow = None
        threading.Thread(target=provider.serve_forever, daemon=True).start()
        try:
            verify(Path(tmp), provider)
        finally:
            provider.shutdown()
