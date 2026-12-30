"""Isolated Git/CLI handoff. Models are local deterministic HTTP fixtures."""
import json
import os
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

root = Path(__file__).resolve().parents[2]
bin_dir = Path(os.environ.get("ROOK_TEST_BIN", root / "target/debug")).resolve()
cli = bin_dir / ("rook.exe" if os.name == "nt" else "rook")
actions = {}
seen = []


class Model(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        model = request["model"]
        seen.append((model, request["messages"]))
        content = {"role": "assistant", "content": f"{model} complete"}
        stop = "stop"
        if "Classify whether an assistant" in json.dumps(request["messages"][:1]):
            content["content"] = '{"action":"finish"}'
        elif actions.get(model):
            tool, args = actions[model].pop(0)
            content = {"role": "assistant", "tool_calls": [{
                "index": 0, "id": f"tool-{len(seen)}", "type": "function",
                "function": {"name": tool, "arguments": json.dumps(args)},
            }]}
            stop = "tool_calls"
        stream = request.get("stream")
        key = "delta" if stream else "message"
        body = json.dumps({"model": model, "choices": [{
            "index": 0, "finish_reason": stop, key: content,
        }]})
        if stream:
            body = f"data: {body}\n\ndata: [DONE]\n\n"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream" if stream else "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body.encode())


def check(home, port):
    project = home / "repo"
    project.mkdir()
    env = dict(os.environ, ROOK_HOME=str(home), ROOK_CONFIG_DIR=str(home), NO_PROXY="127.0.0.1")
    for key in ["GIT_DIR", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_WORK_TREE"]:
        env.pop(key, None)

    def git(*args, folder=project):
        return subprocess.check_output(["git", "-c", "core.hooksPath=/dev/null", *args],
                                       cwd=folder, env=env, text=True, timeout=15)

    git("init", "-q")
    git("config", "core.autocrlf", "false")
    (project / "version.txt").write_bytes(b"old\n")
    (project / "obsolete.txt").write_bytes(b"old\n")
    (project / ".gitignore").write_bytes(b"ignored.txt\n")
    (project / "check.py").write_text("""
from pathlib import Path
from addition import add
assert add(19,23)==42
assert Path('version.txt').read_text().strip()=='candidate'
assert not any(Path(f).exists() for f in ('obsolete.txt','private.txt','ignored.txt'))
print('HANDOFF_TEST_OK')
""", encoding="utf-8")
    git("add", ".")
    git("-c", "commit.gpgsign=false", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.org", "commit", "-qm", "base")
    base = git("rev-parse", "HEAD")
    config = '[agent]\nmodel="lead"\n[sandbox]\nstance="autonomous"\n'
    for name, tool in [("lead", None), ("developer", "write_file"),
                       ("reviewer", "read_file"), ("tester", "run_command")]:
        config += f"""
[models.{name}]
api="openai"
model="{name}"
url="http://127.0.0.1:{port}/v1"
proxy="direct"
"""
        if tool:
            config += f"""
[agent.team_roles.{name}]
model="{name}"
tools=["{tool}"]
worktree=true
max_steps=6
max_tokens=90000
"""
    (home / "config.toml").write_text(config, encoding="utf-8")

    def run(*args):
        p = subprocess.run([cli, "--json", "run", *args], env=env, cwd=project, input="",
                           capture_output=True, encoding="utf-8", errors="replace", timeout=90)
        assert p.returncode == 0, (p.returncode, p.stdout[-1200:], p.stderr[-1200:])
        return json.loads(p.stdout)

    actions["developer"] = [("write_file", {"path": "addition.py",
                                            "content": "def add(a,b): return a+b\n"})]
    result = run("--team", "build", "--role", "developer", "Implement addition")
    parent = result["session"]
    source_id, = result["outcome"]["delegated"]
    trees = project / ".git/rook-worktrees"
    source = trees / source_id
    assert (source / "addition.py").is_file(), result
    (source / "obsolete.txt").unlink()
    (source / "version.txt").write_bytes(b"candidate\n")
    git("add", "version.txt", folder=source)
    (source / "private.txt").write_bytes(b"not selected\n")
    (source / "ignored.txt").write_bytes(b"ignored\n")
    before = git("status", "--porcelain", folder=source)
    tasks = [{"task": "Review addition.py", "role": "reviewer"},
             {"task": "Run the checks", "role": "tester"}]
    paths = ["version.txt", "addition.py", "obsolete.txt"]

    def delegate(board, files):
        seen.clear()
        actions["lead"] = [("delegate", {"isolation": "worktree", "tasks": tasks,
                                        "handoff": {"session": source_id, "paths": files}})]
        return run("--team", board, "--session", parent, "Coordinate independent review and tests")

    for board, files in [("another", paths), ("build", ["../outside"]), ("build", ["ignored.txt"])]:
        invalid = delegate(board, files)
        assert "delegate" in invalid["outcome"]["tools_called"], invalid
        # The goal checker can have a child session without a worktree.
        assert list(trees.iterdir()) == [source]
        assert all(m == "lead" for m, _ in seen)
    actions["tester"] = [("run_command", {"command": "python -B check.py"})]
    actions["reviewer"] = [("read_file", {"path": "addition.py"})]
    result = delegate("build", paths)
    children = [sid for sid in result["outcome"]["delegated"] if (trees / sid).is_dir()]
    assert len(set(children)) == 2, (result, str(seen[-1])[-1800:])
    for name, proof in [("reviewer", "def add"), ("tester", "HANDOFF_TEST_OK")]:
        replies = [msg["content"] for model, messages in seen if model == name
                   for msg in messages if msg["role"] == "tool"]
        assert proof in str(replies), (name, replies)
    for child in children:
        target = trees / child
        assert target != source
        for path in paths[:2]:
            assert (target / path).read_bytes() == (source / path).read_bytes()
        assert not (target / "obsolete.txt").exists()
        assert not (target / "private.txt").exists()
        assert not (target / "ignored.txt").exists()
    (trees / children[0] / "addition.py").write_bytes(b"independent")
    assert (trees / children[1] / "addition.py").read_bytes() == (source / "addition.py").read_bytes()
    assert git("status", "--porcelain", folder=source) == before
    assert git("status", "--porcelain") == "" and git("rev-parse", "HEAD") == base
    print("Separate worktrees, actual test and review, selected paths and unchanged parent verified")


if __name__ == "__main__":
    (root / "target").mkdir(exist_ok=True)
    with ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory(dir=root / "target", prefix="handoff-") as tmp:
                check(Path(tmp), server.server_port)
        finally:
            server.shutdown()
