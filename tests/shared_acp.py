"""Integration check for sibling rook and rookd binaries. No real model or SSH server."""
import concurrent.futures
import http.server
import json
import os
from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import threading

rook = Path(sys.argv[1] if len(sys.argv) > 1 else 'target/debug/rook').resolve()
started = {key: threading.Event() for key in ["CLIENT_ONE", "CLIENT_TWO"]}
release = threading.Event()


class Model(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers['content-length'])))
        if data.get("stream"):
            body = str(data["messages"])
            key = next(k for k in started if k in body)
            assert all(other not in body for other in started if other != key)
            names = [tool["function"]["name"] for tool in data.get("tools", [])]
            if "compacting an agent" in body:
                assert not names
            elif key == "CLIENT_TWO":
                assert "ssh_workspace" in names and "read_file" not in names, names
            else:
                assert "read_file" in names and "ssh_workspace" not in names, names
            started[key].set()
            assert release.wait(50)
            response = {"choices": [{"index": 0, "delta": {"content": "reply " + key},
                                     "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 8, "completion_tokens": 3}}
            result = ("data: " + json.dumps(response) + "\n\ndata: [DONE]\n\n").encode()
            kind = "text/event-stream"
        else:
            result = json.dumps({"data": [], "choices": [{"message": {"role": "assistant",
                                 "content": '{"action":"finish"}'}, "finish_reason": "stop"}]}).encode()
            kind = "application/json"
        try:
            self.send_response(200)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(result)))
            self.end_headers()
            self.wfile.write(result)
        except (BrokenPipeError, ConnectionResetError):
            pass  # The cancelled peer closes its provider stream.


class Editor:
    def __init__(self, flags, cwd, env):
        self.p = subprocess.Popen([rook, "acp", "--shared", *flags], stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, text=True, cwd=cwd, env=env)
        self.frames = queue.Queue()
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.p.stdout:
            self.frames.put(json.loads(line))
        self.frames.put(None)

    def send(self, method, ident=None, **params):
        message = dict(jsonrpc="2.0", method=method, params=params)
        if ident is not None:
            message["id"] = ident
        self.p.stdin.write(json.dumps(message) + "\n")
        self.p.stdin.flush()

    def wait(self, ident):
        updates = []
        while True:
            frame = self.frames.get(timeout=20)
            assert frame is not None, "ACP exited early"
            if frame.get("id") == ident:
                return frame, str(updates)
            updates.append(frame)

    def open(self, cwd, key, session=None):
        self.send("initialize", 1, protocolVersion=1, clientCapabilities={})
        assert self.wait(1)[0]["result"]["protocolVersion"] == 1
        if session:
            self.send("session/resume", 2, cwd=str(cwd), mcpServers=[], sessionId=session)
            assert "result" in self.wait(2)[0]
        else:
            self.send("session/new", 2, cwd=str(cwd), mcpServers=[])
            frame, _ = self.wait(2)
            assert "result" in frame, frame
            session = frame["result"]["sessionId"]
        self.send("session/prompt", 3, sessionId=session, prompt=[dict(type="text", text=key)])
        return session

    def close(self):
        self.p.stdin.close()
        try:
            self.p.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.p.kill()
            self.p.wait()
            raise


def run(home, model):
    env = dict(os.environ, ROOK_HOME=str(home), ROOK_CONFIG_DIR=str(home), ROOK_LOG="error")
    cwd = home / "local"
    cwd.mkdir()
    (home / "config.toml").write_text(f"""
[agent]
model = "local"
install_servers = false
one_script = false
plan_first = false
[memory]
enabled = false
[web]
enabled = false
[execution_environment.profiles.lab]
kind = "ssh"
host = "fixture.invalid"
program = "no-ssh-in-this-test"
remote_workspace = "/srv/test"
[models.local]
api = "openai"
model = "fixture"
url = "http://127.0.0.1:{model.server_port}/v1"
context_window = 128000
parallel = 2
[models.local.compaction]
keep_recent_tokens = 1
""")
    profile = json.loads(subprocess.check_output([rook, "acp", "--ssh-profiles"], env=env))[0]
    local = ["--local-workspace"]
    remote = ["--ssh-profile", "lab", "--profile-id", profile["id"]]
    peers = []
    try:
        a = Editor(local, cwd, env)
        peers.append(a)
        b = Editor(remote, cwd, env)
        peers.append(b)
        with concurrent.futures.ThreadPoolExecutor(2) as pool:
            one = pool.submit(a.open, cwd, "CLIENT_ONE")
            two = pool.submit(b.open, profile["cwd"], "CLIENT_TWO")
            sid = one.result()
            remote_sid = two.result()
            assert sid != remote_sid
        for key, event in started.items():
            assert event.wait(24), (key, list(a.frames.queue), list(b.frames.queue))
        c = Editor(local, cwd, env)
        peers.append(c)
        c.open(cwd, "CLIENT_ONE", sid)
        assert "active turn" in c.wait(3)[0]["error"]["message"]
        a.send("session/cancel", sessionId=sid)
        assert a.wait(3)[0]["result"]["stopReason"] == "cancelled"
        release.set()
        result, updates = b.wait(3)
        assert result["result"]["stopReason"] == "end_turn", result
        assert "reply CLIENT_TWO" in updates and "CLIENT_ONE" not in updates, updates
        c.send("session/prompt", 4, sessionId=sid, prompt=[dict(type="text", text="CLIENT_ONE")])
        result, updates = c.wait(4)
        assert result["result"]["stopReason"] == "end_turn", result
        assert "reply CLIENT_ONE" in updates and "CLIENT_TWO" not in updates, updates
        def project(client, ident, action, **args):
            client.send("_rook/project", ident, action=action, **args)
            return client.wait(ident)[0]
        diff = json.loads(subprocess.check_output([rook, "session", "diff", sid, "--json"],
                                                  cwd=cwd, env=env, timeout=10))
        assert isinstance(diff["files"], list)
        assert project(b, 9, "context", sessionId=remote_sid)["result"]["live"] > 0
        note = "Local development instructions"
        rows = project(a, 10, "remember", text=note)["result"]["notes"]
        assert rows[0]["text"] == note
        assert project(b, 11, "memory")["result"]["notes"] == []
        assert "error" in project(b, 12, "forget", text=rows[0]["id"])
        assert "error" in project(b, 13, "context", sessionId=sid)
        assert project(c, 14, "memory", text="DEVELOP")["result"]["notes"] == rows
        assert project(c, 15, "forget", text=rows[0]["id"])["result"]["notes"] == []
        assert project(a, 16, "context", sessionId=sid)["result"]["live"] > 0
        for step in range(3):
            a.send("session/prompt", 20+step, sessionId=sid, prompt=[dict(type="text", text="CLIENT_ONE")])
            assert a.wait(20+step)[0]["result"]["stopReason"] == "end_turn"
        a.send("_rook/project", 24, sessionId=sid, action="compact")
        result, updates = a.wait(24)
        assert result["result"]["compacted"] and "completed" in updates, (result, updates)
        assert project(c, 25, "context", sessionId=sid)["result"]["count"] == 1
        config = home / "config.toml"
        config.write_text(config.read_text().replace("fixture.invalid", "changed.invalid"))
        stale = subprocess.run([rook, "acp", "--shared", *remote], env=env, input="",
                               capture_output=True, text=True, timeout=10)
        assert stale.returncode and "profile changed" in stale.stderr, stale.stderr
        print("Concurrent projects, duplicate rejection, cancellation, retry and stale profile passed")
    finally:
        release.set()
        for editor in peers:
            editor.close()
        subprocess.run([rook, "daemon", "stop"], env=env, timeout=15, check=True)


if __name__ == "__main__":
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model) as model:
        threading.Thread(target=model.serve_forever, daemon=True).start()
        with tempfile.TemporaryDirectory() as folder:
            run(Path(folder).resolve(), model)
