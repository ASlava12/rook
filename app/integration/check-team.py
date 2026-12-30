"""Run after cargo build -p rook-cli -p rookd. No external model requests."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
import subprocess
import tempfile
import threading
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

root = Path(__file__).resolve().parents[2]
bin_dir = Path(os.environ.get("ROOK_TEST_BIN", root / "target/debug")).resolve()
suffix = ".exe" if os.name == "nt" else ""
requests = []
waiting = threading.Event()
release = threading.Event()


class Model(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        requests.append(data)
        if "hold-for-concurrent-test" in json.dumps(data):
            waiting.set()
            assert release.wait(25)
        answer = "verified specialist"
        if "Classify whether an assistant" in json.dumps(data):
            answer = '{"action":"finish"}'
        stream = data.get("stream")
        key = "delta" if stream else "message"
        body = json.dumps({"model": data["model"], "choices": [{
            "index": 0, "finish_reason": "stop",
            key: {"role": "assistant", "content": answer},
        }]})
        if stream:
            body = f"data: {body}\n\ndata: [DONE]\n\n"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream" if stream else "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body.encode())


def check(home, port):
    project = home / "project"
    project.mkdir()
    env = dict(os.environ, ROOK_HOME=str(home), ROOK_CONFIG_DIR=str(home), NO_PROXY="127.0.0.1")
    (home / "config.toml").write_text(f"""
[agent]
team_budget_usd=1.0
model="lead"
[sandbox]
stance="autonomous"
[agent.team_roles.reviewer]
model="review"
max_steps=4
max_tokens=30000
tools=["read_file"]
[models.lead]
api="openai"
model="coordinator"
url="http://127.0.0.1:{port}/v1"
proxy="direct"
context_window=32768
input_usd_per_million=1
output_usd_per_million=0
cache_read_usd_per_million=0
cache_write_usd_per_million=0
[models.review]
api="openai"
model="qa"
url="http://127.0.0.1:{port}/v1"
proxy="direct"
context_window=32768
input_usd_per_million=1
output_usd_per_million=0
cache_read_usd_per_million=0
cache_write_usd_per_million=0
""", encoding="utf-8")

    def run(*args, ok=True):
        p = subprocess.run([bin_dir / ("rook" + suffix), "--json", "run", *args],
                           env=env, cwd=project, input="", capture_output=True,
                           encoding="utf-8", errors="replace", timeout=35)
        assert (p.returncode == 0) == ok, (p.returncode, p.stdout[-800:], p.stderr[-800:])
        return p

    run("--role", "reviewer", "bad", ok=False)
    run("--team", "../bad", "bad", ok=False)
    run("--team", "release", "--role", "unknown", "bad", ok=False)
    assert not requests
    direct = ["--team", "release", "--role", "reviewer"]
    first = json.loads(run(*direct, "check marker-one").stdout)
    assert "verified specialist" in first["outcome"]["reply"], first
    session = first["session"]
    assert requests and all(req["model"] == "qa" for req in requests)
    requests.clear()
    addr = home / "rookd.addr"
    process = subprocess.Popen([bin_dir / ("rookd" + suffix), "--port", "0"],
                               env=env, cwd=project, stdout=subprocess.DEVNULL,
                               stderr=subprocess.PIPE)
    try:
        for _ in range(150):
            if addr.exists() and addr.read_text().strip().startswith("http://127.0.0.1:"):
                break
            if process.poll() is not None:
                raise RuntimeError(process.stderr.read())
            time.sleep(.1)
        origin = addr.read_text().strip()
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

        def get(route):
            with opener.open(origin + "/api/" + route, timeout=5) as response:
                return json.load(response)

        assert get("team-roles")["roles"]["reviewer"]["model"] == "review"
        route = f"sessions/{session}/teams"
        assert len(get(route)["boards"]["release"]["roles"]["reviewer"]) == 1
        result = run("--session", session, *direct, "check marker-two")
        assert "verified specialist" in result.stdout, result.stdout
        assert get("team-roles")["team_budget_usd"] == 1.0
        archive = get(route)
        assert archive["team_budget_usd"] == 1.0
        board = archive["boards"]["release"]
        report = board["last_budget"]
        assert report["limit_nano_usd"] == 10**9
        usage = report["usage"]
        assert usage["committed"] == usage["uncertain"] > 0, usage
        assert usage["outstanding"] == usage["refused"] == 0 and usage["admitted"] >= 1, usage
        records = board["roles"]["reviewer"]
        assert [r["task"] for r in records] == ["check marker-one", "check marker-two"], records
        assert all(r["status"] == "finished" for r in records)
        assert len({r["session"] for r in records}) == 2
        assert requests and all(req["model"] == "qa" for req in requests)
        assert "marker-one" in json.dumps(requests[0]["messages"])
        requests.clear()
        run("--session", session, "--team", "release", "coordinate")
        assert requests[0]["model"] == "coordinator"
        assert "team_tasks" in json.dumps(requests[0]["tools"])
        requests.clear()
        run("--session", session, "ordinary message")
        assert requests[0]["model"] == "coordinator"
        assert "team_tasks" not in json.dumps(requests[0]["tools"])
        with ThreadPoolExecutor(max_workers=1) as pool:
            active = pool.submit(run, "--session", session, "hold-for-concurrent-test")
            try:
                assert waiting.wait(10)
                refused = run("--session", session, *direct, "never-forward-this", ok=False)
                assert "cannot steer" in refused.stdout + refused.stderr, refused
            finally:
                release.set()
            active.result(timeout=15)
        assert "never-forward-this" not in json.dumps(requests)
        assert len(get(route)["boards"]["release"]["roles"]["reviewer"]) == 2
        print("Team routing, archived reports, coordinator, ordinary and concurrent turns OK")
    finally:
        process.kill()
        process.wait(timeout=10)
        process.stderr.close()


if __name__ == "__main__":
    (root / "target").mkdir(exist_ok=True)
    with ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory(dir=root / "target", prefix="team-") as tmp:
                check(Path(tmp), server.server_port)
        finally:
            server.shutdown()
