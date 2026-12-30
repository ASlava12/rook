"""Verify admission at actual HTTP boundaries using local CLI and mock models."""
import json
import os
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

root = Path(__file__).resolve().parents[2]
bin_dir = Path(os.environ.get("ROOK_TEST_BIN", root / "target/debug")).resolve()
cli = bin_dir / ("rook.exe" if os.name == "nt" else "rook")
requests = []
mode = ""


class Endpoint(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        requests.append(data)
        model = data["model"]
        if mode == "retry":
            self.send_error(503, "provider busy")
            return
        answer = {"role": "assistant", "content": "work verified"}
        finish = "stop"
        if model == "worker":
            time.sleep(.25)
        if "Classify whether an assistant" in json.dumps(data["messages"][:1]):
            answer["content"] = '{"action":"finish"}'
        elif model == "lead" and mode == "parallel" and len(requests) == 1:
            args = {"tasks": [{"role": "qa", "task": "check alpha"},
                              {"role": "review", "task": "review beta"}]}
            answer = {"role": "assistant", "tool_calls": [{
                "id": "delegate-1", "index": 0, "type": "function",
                "function": {"name": "delegate", "arguments": json.dumps(args)}
            }]}
            finish = "tool_calls"
        stream = data.get("stream")
        key = "delta" if stream else "message"
        reply = {"model": model, "choices": [{"index": 0, key: answer, "finish_reason": finish}]}
        if mode != "parallel":
            reply["usage"] = {"prompt_tokens": 20, "completion_tokens": 4, "total_tokens": 24}
        body = json.dumps(reply)
        if stream:
            body = f"data: {body}\n\ndata: [DONE]\n\n"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream" if stream else "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body.encode())


def check(home, port):
    global mode
    workspace = home / "repo"
    workspace.mkdir()
    env = dict(os.environ, ROOK_HOME=str(home), ROOK_CONFIG_DIR=str(home), NO_PROXY="127.0.0.1")

    def run(case, limit, *args):
        global mode
        mode = case
        requests.clear()
        config = f'[agent]\nmodel="lead"\nteam_budget_usd={limit}\n[sandbox]\nstance="autonomous"\n'
        for role in ["qa", "review"]:
            config += f"""
[agent.team_roles.{role}]
model="worker"
max_steps=4
max_tokens=60000
tools=["read_file"]
"""
        for name in ["lead", "worker"]:
            config += f"""
[models.{name}]
api="openai"
model="{name}"
url="http://127.0.0.1:{port}/v1"
context_window=32768
proxy="direct"
"""
            if case != "unpriced":
                config += f"""
input_usd_per_million={0.0 if name == 'lead' and case == 'parallel' else 1.0}
output_usd_per_million=0.0
cache_read_usd_per_million=0.0
cache_write_usd_per_million=0.0
"""
        (home / "config.toml").write_text(config, encoding="utf-8")
        return subprocess.run([cli, "--json", "run", *args, "Verify this task"],
                              cwd=workspace, env=env, input="", capture_output=True,
                              encoding="utf-8", errors="replace", timeout=45)

    team = ["--team", "build"]
    for case, limit in [("unpriced", 1.0), ("low", .01), ("zero", 0.0)]:
        result = run(case, limit, *team)
        assert not requests and result.returncode != 0, (case, result, len(requests))
        assert "team budget" in result.stdout + result.stderr, result
    result = run("parallel", .033, *team)
    assert sum(r["model"] == "worker" for r in requests) == 1, (result, [r["model"] for r in requests])
    assert "team budget" in json.dumps(requests), result
    result = run("retry", .033, *team)
    assert len(requests) == 1 and "team budget" in result.stdout + result.stderr, result
    result = run("settle", .033, *team, "--role", "review")
    assert result.returncode == 0 and len(requests) >= 2, (result, len(requests))
    assert all(r["model"] == "worker" for r in requests)
    result = run("unpriced", 0.0)
    assert result.returncode == 0 and requests, result
    print("Team budget: admission, concurrency, retry, usage settlement and ordinary turn OK")


if __name__ == "__main__":
    (root / "target").mkdir(exist_ok=True)
    with ThreadingHTTPServer(("127.0.0.1", 0), Endpoint) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory(dir=root / "target", prefix="cost-") as tmp:
                check(Path(tmp), server.server_port)
        finally:
            server.shutdown()
