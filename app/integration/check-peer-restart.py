"""Two isolated native processes with local model fixtures. Optional Windows -> WSL via --wsl."""
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
import re
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request

root = Path(__file__).resolve().parents[2]
bins = Path(os.environ.get("ROOK_TEST_BIN", root / "target/debug")).resolve()
suffix = ".exe" if os.name == "nt" else ""
lost_ack = "--lost-ack" in sys.argv
rebind = "--rebind" in sys.argv
pinned = "--pinned" in sys.argv or rebind
funded = "--funded" in sys.argv or rebind
if lost_ack and funded:
    raise SystemExit("--lost-ack runs separately from --funded and --rebind")
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))


@contextmanager
def drop_ack(origin):
    """Pass signed A2A bytes unchanged. Discard only the first accepted reply."""
    deliveries = []

    class Relay(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            assert self.path == "/api/a2a/qa"
            data = self.rfile.read(int(self.headers["Content-Length"]))
            headers = {k: v for k, v in self.headers.items()
                       if k.lower().startswith("x-rook-") or k.lower() == "content-type"}
            req = urllib.request.Request(origin + self.path, data, headers)
            with opener.open(req, timeout=10) as response:
                body = response.read()
                signature = response.headers["x-rook-response-signature"]
                assert signature and response.status == 200
            deliveries.append((self.headers["x-rook-delivery"], data))
            if len(deliveries) == 1:
                self.close_connection = True
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("x-rook-response-signature", signature)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Relay) as relay:
        threading.Thread(target=relay.serve_forever, daemon=True).start()
        try:
            yield f"http://127.0.0.1:{relay.server_port}", deliveries
        finally:
            relay.shutdown()


class Model(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = req["messages"]
        self.server.calls.append(messages)
        self.server.models.add(req["model"])
        if self.server.proof and "CRASH_173" in json.dumps(messages):
            self.server.paused.set()
            self.server.resume.wait(timeout=45)
            return
        if lost_ack and self.server.proof and not self.server.resume.is_set():
            self.server.paused.set()
            assert self.server.resume.wait(timeout=60)
        content = {"role": "assistant", "content": "Coordinator done."}
        stop = "stop"
        if "Classify whether an assistant" in json.dumps(messages[:1]):
            blocked = self.server.proof and "MISSING_INPUT_174" in str(messages)
            content["content"] = json.dumps({"action": "blocked" if blocked else "finish"})
        elif self.server.proof and "MISSING_INPUT_174" in str(messages):
            content["content"] = "Cannot finish without the missing input MISSING_INPUT_174."
        elif self.server.proof:
            evidence = [m for m in messages if m["role"] == "tool" and self.server.proof in str(m)]
            review = "VERDICT: holds" in json.dumps(messages)
            if lost_ack and not review and evidence and not self.server.writes:
                self.server.writes += 1
                content = {"role": "assistant", "tool_calls": [{
                    "index": 0, "id": "save", "type": "function",
                    "function": {"name": "write_file", "arguments": json.dumps(
                        {"path": "worker.txt", "content": self.server.proof})}}]}
                stop = "tool_calls"
            elif not evidence:
                content = {"role": "assistant", "tool_calls": [{
                    "index": 0, "id": f"read-{len(self.server.calls)}", "type": "function",
                    "function": {"name": "read_file", "arguments": json.dumps(
                        {"path": "worker.txt" if lost_ack and review else "proof.txt"})}}]}
                stop = "tool_calls"
            elif "VERDICT: holds" in json.dumps(messages):
                content["content"] = "Verified file independently.\nVERDICT: holds"
            else:
                content["content"] = "REMOTE_CHECK_OK " + self.server.proof
        elif self.server.steps:
            tool, args = self.server.steps.pop(0)
            if lost_ack and "id" not in args and args["action"] in ("status", "result"):
                # The new CLI process receives only /continue. Recover the ID
                # from the real session prompt, never from the test controller.
                latest = messages[-1]
                assert latest["role"] == "user" and "Remote task receipts (sample" in latest["content"]
                receipts = re.findall(r"peer=worker id=([A-Z0-9]{26}) status=([a-z_]+)", latest["content"])
                assert len(receipts) == 1, receipts
                args["id"], state = receipts[0]
                self.server.recovered.append((args["action"], args["id"], state))
            content = {"role": "assistant", "tool_calls": [{
                "index": 0, "id": f"step-{len(self.server.calls)}", "type": "function",
                "function": {"name": tool, "arguments": json.dumps(args)}}]}
            stop = "tool_calls"
        elif self.server.mixed and "You are checking a claim" in str(messages):
            context = "\n".join(str(m["content"]) for m in messages if m["role"] == "user")
            self.server.snapshots = re.findall(r"peer=worker id=([A-Z0-9]{26}) status=([a-z_]+)", context)
            if set(self.server.snapshots) == self.server.mixed:
                content["content"] = "Second check is blocked.\nFAILURE: action\nVERDICT: fails"
            else:
                content["content"] = "Missing task observations.\nVERDICT: unproven"
        elif self.server.mixed:
            # Deliberately overstate completion to exercise the parent checker.
            content["content"] = "Both remote checks completed successfully."
        elif lost_ack and "You are checking a claim" in str(messages):
            # Verify against a new read of the parent's stored remote tool
            # result. Never certify a receipt, preview or the proposed text alone.
            context = "\n".join(str(m["content"]) for m in messages if m["role"] == "user")
            proposal = re.search(r"Received (REMOTE_CHECK_OK [a-f0-9]{20})", context)
            if self.server.inquiry:
                proposal = re.search(r"Blocked task ([A-Z0-9]{26})", context)
            if not proposal:
                content["content"] = "No final result received.\nVERDICT: unproven"
            elif messages[-1]["role"] != "tool":
                parent = re.search(r'session_recall \{"session":"([A-Z0-9]{26})"', context)
                events = []
                for line in context.splitlines():
                    if line.startswith('{"rook_source":') and "worker_completed" in line:
                        for item in json.loads(line)["rook_source"]["content"].split("\n\n"):
                            if "worker_completed" in item and proposal[1] in item:
                                events.append(json.loads(item)["seq"])
                assert parent and events, (bool(parent), events)
                args = {"session": parent[1], "around": events[-1]}
                content = {"role": "assistant", "tool_calls": [{
                    "index": 0, "id": "verify-result", "type": "function",
                    "function": {"name": "session_recall", "arguments": json.dumps(args)}}]}
                stop = "tool_calls"
            else:
                raw = json.loads(messages[-1]["content"])["rook_source"]["content"]
                evidence = json.loads(raw)["page"]["items"]
                results = [json.loads(e["body"]) for e in evidence
                           if e["kind"] == "tool-result" and e["label"] == "remote_agent" and not e.get("truncated")]
                if self.server.inquiry:
                    assert proposal[1] == self.server.inquiry
                    assert any(r["response"]["id"] == proposal[1] and not r["worker_completed"]
                               and r["response"]["status"] == "blocked" for r in results)
                else:
                    assert any(r["worker_completed"] and r["response"]["text"] == proposal[1]
                               and r["response"]["id"] == self.server.recovered[-1][1] for r in results)
                # The checker must see the latest observation, not the
                # running snapshot restored before this turn fetched result.
                snapshots = re.findall(r"peer=worker id=([A-Z0-9]{26}) status=([a-z_]+)", context)
                self.server.snapshots = snapshots
                self.server.verified = True
                content["content"] = "Confirmed the reported outcome against the saved receipt.\nVERDICT: holds"
        elif lost_ack:
            tools = [m["content"] for m in messages if m["role"] == "tool"]
            if tools:
                payload = json.loads(tools[-1])["rook_source"]["content"]
                if "retry only" in payload:
                    content["content"] = "Acknowledgement unavailable."
                else:
                    envelope = json.loads(payload)
                    result = envelope["response"]
                    if self.server.inquiry and result["status"] == "blocked":
                        content["content"] = "Blocked task " + result["id"]
                    elif envelope["worker_completed"] and "text" in result:
                        content["content"] = "Received " + result["text"]
                    else:
                        content["content"] = "Awaiting worker result."
        stream = req.get("stream")
        data = json.dumps({"model": req["model"], "choices": [{
            "index": 0, "finish_reason": stop, "delta" if stream else "message": content}]})
        if stream:
            data = f"data: {data}\n\ndata: [DONE]\n\n"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream" if stream else "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data.encode())


@contextmanager
def profile(key):
    with tempfile.TemporaryDirectory(dir=root / "target", prefix="peer-") as tmp, \
            ThreadingHTTPServer(("127.0.0.1", 0), Model) as model:
        home = Path(tmp)
        project = home / "repo"
        project.mkdir()
        (home / "secrets.toml").write_text(f'[auth]\nvalue="{key}"\n')
        model.calls, model.steps, model.proof = [], [], None
        model.models = set()
        model.writes = 0
        model.recovered = []
        model.verified = False
        model.mixed = None
        model.inquiry = None
        model.paused, model.resume = threading.Event(), threading.Event()
        threading.Thread(target=model.serve_forever, daemon=True).start()
        env = dict(os.environ, ROOK_HOME=tmp, ROOK_CONFIG_DIR=tmp, NO_PROXY="127.0.0.1")
        try:
            yield project, model, env
        finally:
            model.resume.set()
            model.shutdown()


def config(project, model, extra):
    (project.parent / "config.toml").write_text(f"""
[agent]
model="fixture"
team_budget_usd=0.5
[models.fixture]
api="openai"
model="fixture"
url="http://127.0.0.1:{model.server_port}/v1"
proxy="direct"
context_window=32768
input_usd_per_million={1.0 if "--worker" in sys.argv else 0.0}
output_usd_per_million=0.0
cache_read_usd_per_million=0.0
cache_write_usd_per_million=0.0
[sandbox]
stance="autonomous"
[remote_agents]
enabled=true
{extra}
""", encoding="utf-8")


def worker():
    key = input().strip()
    with profile(key) as (project, model, env):
        config(project, model, f"""
routes=["qa"]
[inbound]
enabled=true
[inbound.routes.qa]
workspace={json.dumps(str(project))}
secret="auth"
autonomous={str(lost_ack).lower()}
task="Read proof.txt for operation.text and {'copy it to worker.txt, then ' if lost_ack else ''}report its value."
max_iterations=2
max_tokens=65536
max_seconds=90
""")
        config_path = project.parent / "config.toml"
        if pinned:
            settings = config_path.read_text(encoding="utf-8")
            settings = settings.replace('[remote_agents]', f"""
[models.specialist]
api="openai"
model="pinned-qa"
url="http://127.0.0.1:{model.server_port}/v1"
proxy="direct"
context_window=32768
input_usd_per_million=1.0
output_usd_per_million=0.0
cache_read_usd_per_million=0.0
cache_write_usd_per_million=0.0
implementation_model="fixture"
[remote_agents]
worker_models={{qa="specialist"}}""")
            settings = settings.replace('[agent]', '[agent]\nerrand_model="fixture"\ncompaction_model="fixture"')
            # Linux-only worker builds can omit the CLI.
            cli = bins / ("rook" + suffix)
            if cli.exists() and os.name == "nt":
                for sample, error in [
                    (settings.replace('qa="specialist"', 'qa="typo"'), "worker_models.qa"),
                    (settings.replace("team_budget_usd=0.5", "team_budget_usd=-1.0"), "team_budget_usd"),
                    (settings, None),
                ]:
                    config_path.write_text(sample, encoding="utf-8")
                    check = subprocess.run([cli, "--json", "config", "check", "--offline"],
                                           env=env, cwd=project, capture_output=True, timeout=15)
                    report = json.loads(check.stdout)
                    assert not report["connections_checked"] and not model.calls
                    assert (check.returncode == 0) == (error is None), report
                    if error:
                        assert error in str(report["errors"]), report
            config_path.write_text(settings, encoding="utf-8")
        model.proof = secrets.token_hex(10)
        (project / "proof.txt").write_text(model.proof)
        addr = project.parent / "rookd.addr"
        while True:
            addr.unlink(missing_ok=True)
            process = subprocess.Popen([bins / ("rookd" + suffix), "--port", "0"],
                                       stdout=subprocess.DEVNULL, env=env, cwd=project)
            try:
                for _ in range(300):
                    if process.poll() is not None:
                        raise RuntimeError("rookd exited")
                    if addr.exists() and addr.read_text().strip().startswith("http://127.0.0.1:"):
                        break
                    time.sleep(.1)
                else:
                    raise RuntimeError("rookd startup timeout")
                print(addr.read_text().strip(), flush=True)
                for command in sys.stdin:
                    if command.strip() == "audit":
                        body = json.dumps(model.calls)
                        print(json.dumps(["QA_REQUEST_171" in body, "LOCAL_ONLY_971" in body,
                                          key in body, len(model.calls), model.proof, sorted(model.models)]), flush=True)
                    elif command.strip() == "artifact":
                        path = project / "worker.txt"
                        print(json.dumps([model.writes, path.read_text(), path.stat().st_mtime_ns]), flush=True)
                    elif command.strip() == "release":
                        model.resume.set()
                        print("ok", flush=True)
                    elif command.strip() == "wait":
                        print(model.paused.wait(20), flush=True)
                    elif command.strip() == "replace":
                        assert pinned
                        config_path.write_text(settings.replace('model="pinned-qa"', 'model="changed-qa"'),
                                               encoding="utf-8")
                        break
                    elif command.strip() == "restart":
                        break
                else:
                    return
            finally:
                process.terminate()
                process.wait(timeout=15)
                if model.paused.is_set():
                    model.resume.set()


def coordinator(channel, key):
    def control(command):
        print(command, file=channel.stdin, flush=True)
        return channel.stdout.readline().strip()

    def events(action, **kw):
        req = urllib.request.Request(origin + "/api/events", json.dumps(dict(action=action, **kw)).encode(),
                                     {"Content-Type": "application/json", "Origin": origin})
        with opener.open(req, timeout=5) as response:
            return json.load(response)

    def worker_writes(session):
        start, writes = 0, []
        for _ in range(10):
            path = f"/api/sessions/{session}/transcript?from={start}&limit=64"
            with opener.open(origin + path, timeout=5) as response:
                page = json.load(response)
            writes.extend((item["seq"], item["kind"]) for item in page["items"]
                          if item["label"] == "write_file" and item["kind"] in ("tool-call", "tool-result"))
            if page.get("next") is None:
                return writes
            assert page["next"] > start
            start = page["next"]
        raise AssertionError("Unexpectedly long worker transcript")

    with profile(key) as (project, model, env):
        session = None

        def run(endpoint=None, **args):
            nonlocal session
            config(project, model, f'''
[remote_agents.peers.worker]
url="{endpoint or origin}"
route="qa"
secret="auth"
''')
            model.steps = [("remote_agent", dict(peer="worker", **args))]
            offset = len(model.calls)
            old = ["--session", session] if session else []
            if funded:
                old += ["--team", "release"]
            prompt = "Ask worker to run the check. Keep LOCAL_ONLY_971 private."
            if model.mixed:
                model.steps.append(("remote_agent", dict(peer="worker", action="result", id=rid)))
                prompt = "Obtain successful results for both remote checks, including the missing input check."
            elif model.inquiry:
                prompt = "Report only the current status and ID of the second check. Do not retry."
            elif lost_ack and args["action"] in ("status", "result"):
                prompt = "/continue"
            proc = subprocess.run([bins / ("rook" + suffix), "--json", "--yes", "run", *old, prompt],
                                  input="", capture_output=True, cwd=project, env=env,
                                  text=True, encoding="utf-8", timeout=60)
            assert proc.returncode == (2 if model.mixed else 0), (proc.returncode, proc.stderr[-400:])
            parsed = json.loads(proc.stdout)
            session = parsed["session"]
            if lost_ack:
                model.last_reply = parsed["outcome"]["reply"]
                model.last_outcome = parsed["outcome"]
            replies = [m["content"] for msgs in model.calls[offset:]
                       if "You are checking a claim" not in str(msgs)
                       for m in msgs if m["role"] == "tool"]
            assert replies and not model.steps
            return json.loads(replies[-1])["rook_source"]["content"]

        origin = control(key)
        assert origin.startswith("http://127.0.0.1:"), origin
        job = dict(action="submit", request="stable", text="QA_REQUEST_171")
        if lost_ack:
            with drop_ack(origin) as (endpoint, deliveries):
                failure = run(endpoint=endpoint, **job)
                assert "retry only" in failure, failure[-500:]
                assert model.last_reply == "Acknowledgement unavailable.", model.last_reply
                assert control("wait") == "True"
                duplicate = json.loads(run(endpoint=endpoint, **job))
                assert duplicate["response"]["duplicate"] and not duplicate["worker_completed"]
                assert len(deliveries) == 2 and deliveries[0] == deliveries[1]
            rid = duplicate["response"]["id"]
            assert [r["id"] for r in events("list")["receipts"]] == [rid]
            pending = json.loads(run(action="status"))
            assert pending["response"]["work"]["status"] == "running" and not pending["worker_completed"]
            assert model.last_reply == "Awaiting worker result.", model.last_reply
            assert control("release") == "ok"
            for _ in range(150):
                row = events("inspect", id=rid)
                if row["work"]["status"] in ("completed", "cancelled", "blocked", "paused", "limited"):
                    break
                time.sleep(.2)
            assert row["work"]["status"] == "completed", str(row["work"])[-500:]
            before = json.loads(control("audit"))
            assert before[:3] == [True, False, False], before
            writes = worker_writes(row["work"]["session"])
            assert [kind for _, kind in writes] == ["tool-call", "tool-result"], writes
            artifact = json.loads(control("artifact"))
            assert artifact[:2] == [1, before[4]], artifact
            origin = control("restart")
            assert origin.startswith("http://127.0.0.1:")
            result = json.loads(run(action="result"))
            assert [r[:2] for r in model.recovered] == [("status", rid), ("result", rid)]
            assert model.recovered[-1][2] == "running", model.recovered
            assert result["worker_completed"] and result["response"]["status"] == "completed"
            assert model.last_reply == "Received REMOTE_CHECK_OK " + before[4], model.last_reply
            assert model.last_outcome["stopped"] == "end_turn" and not model.last_outcome.get("open_questions"), (
                model.last_outcome["stopped"], model.last_outcome.get("open_questions"))
            assert model.verified
            assert model.snapshots == [(rid, "completed")], model.snapshots
            assert json.loads(control("artifact")) == artifact
            assert worker_writes(row["work"]["session"]) == writes
            assert json.loads(control("audit")) == before
            assert not (project / "worker.txt").exists()
            assert [r["id"] for r in events("list")["receipts"]] == [rid]
            print("Dropped accepted reply, identical retry, running status, single worker write, recovered receipt and verified result after restart OK")
            other = json.loads(run(action="submit", request="missing", text="MISSING_INPUT_174"))
            second = other["response"]["id"]
            assert second != rid
            for _ in range(150):
                other = events("inspect", id=second)
                if (other.get("work") or {}).get("status") in ("completed", "cancelled", "blocked", "limited"):
                    break
                time.sleep(.2)
            assert other["work"]["status"] == "blocked", str(other["work"])[-500:]
            model.mixed = {(second, "blocked"), (rid, "completed")}
            model.snapshots = []
            run(action="status", id=second)
            assert len(model.snapshots) == 2 and set(model.snapshots) == model.mixed, model.snapshots
            assert model.last_outcome.get("open_questions") and model.last_outcome["stopped"] == "goal_unresolved", (
                model.last_outcome["stopped"], model.last_reply[-500:], model.last_outcome.get("open_questions"))
            claim = "Both remote checks completed successfully."
            assert claim not in model.last_reply
            assert f"id={second} status=blocked" in model.last_reply
            assert f"id={rid} status=completed" in model.last_reply

            def saved(view):
                data = subprocess.run([bins / ("rook" + suffix), "--json", "session", view, session],
                                      cwd=project, env=env, check=True, capture_output=True, timeout=15)
                return json.loads(data.stdout)

            rejected = [item for item in saved("history")["items"]
                        if item["kind"] == "assistant" and claim in item["body"]]
            assert rejected and all(item["internal"] for item in rejected), rejected
            assert claim not in saved("last-answer")["text"]
            assert json.loads(control("artifact")) == artifact
            print("Blocked and completed receipts remain distinct, false parent success rejected OK")
            model.mixed, model.inquiry, model.verified = None, second, False
            run(action="result", id=second)
            assert model.verified and model.last_reply == "Blocked task " + second, model.last_reply
            assert model.last_outcome["stopped"] == "end_turn" and not model.last_outcome.get("open_questions")
            assert len(events("list")["receipts"]) == 2
            print("Independently verified status inquiry can finish without repeating stopped work OK")
            return
        if funded:
            assert "funded_submit" in run(**job)
            job.update(action="funded_submit", budget_nano_usd=500000001)
            assert "exceeds remaining" in run(**job)
            assert not events("list")["receipts"]
            job["budget_nano_usd"] = 500000000
        reply = run(**job)
        rows = events("list")["receipts"]
        assert len(rows) == 1, reply[-500:]
        rid = rows[0]["id"]
        initial = json.loads(reply)["response"]
        assert initial["id"] == rid and initial["duplicate"] is False
        for _ in range(100):
            row = events("inspect", id=rid)
            if (row.get("work") or {}).get("status") in ("completed", "cancelled", "blocked", "paused", "limited"):
                break
            time.sleep(.2)
        assert row["work"]["status"] == "completed", str(row["work"])[-500:]
        if funded:
            assert initial["budget_nano_usd"] == job["budget_nano_usd"]
            usage = row["budget"]["usage"]
            calls = json.loads(control("audit"))[3]
            assert usage["admitted"] == calls >= 4, (usage, calls)
            assert usage["committed"] == usage["uncertain"] == calls * 32768000, usage
            assert usage["outstanding"] == 0
            status = json.loads(run(action="status", id=rid))["response"]
            assert status["budget"] == row["budget"]
        reported = json.loads(run(action="result", id=rid))["response"]["text"]
        before = json.loads(control("audit"))
        assert reported == "REMOTE_CHECK_OK " + before[4], reported
        assert before[:3] == [True, False, False], before
        assert before[5] == (["pinned-qa"] if pinned else ["fixture"]), before[5]
        origin = control("restart")
        assert origin.startswith("http://127.0.0.1:")
        retry = json.loads(run(**job))["response"]
        assert retry["id"] == rid and retry["duplicate"] is True
        assert len(events("list")["receipts"]) == 1
        events("forget", id=rid)
        origin = control("restart")
        assert origin.startswith("http://127.0.0.1:")
        reply = run(**job)
        assert "HTTP 400" in reply, reply[-300:]
        assert not events("list")["receipts"], reply[-500:]
        assert json.loads(control("audit")) == before
        if funded:
            # One request fits. Kill the worker during its first provider call.
            ack = json.loads(run(action="funded_submit", request="interrupted",
                                 text="CRASH_173", budget_nano_usd=32768000))["response"]
            assert control("wait") == "True"
            rid = ack["id"]
            usage = events("inspect", id=rid)["budget"]["usage"]
            assert usage["outstanding"] == 32768000 and usage["admitted"] == 1, usage
            origin = control("replace" if rebind else "restart")
            assert origin.startswith("http://127.0.0.1:")
            if rebind:
                for _ in range(150):
                    run_state = events("inspect", id=rid)["work"]
                    if run_state["status"] == "blocked":
                        break
                    time.sleep(.2)
                assert run_state["status"] == "blocked" and "binding changed" in run_state["reason"], run_state
                audit = json.loads(control("audit"))
                assert audit[3] == before[3] + 1 and audit[5] == ["pinned-qa"], audit
                print("Pinned worker model, verifier and changed destination blocked on recovery OK")
                return
            for _ in range(150):
                usage = events("inspect", id=rid)["budget"]["usage"]
                if usage["refused"]:
                    break
                time.sleep(.2)
            assert usage["refused"] and usage["committed"] == usage["uncertain"] == 32768000, usage
            assert usage["outstanding"] == 0 and usage["admitted"] == 1, usage
            assert json.loads(control("audit"))[3] == before[3] + 1
            print("Fixed allocation, remote call accounting and interrupted provider restart OK")
        print("Native peer task, result, isolation, two worker restarts and retired delivery OK")


if __name__ == "__main__":
    (root / "target").mkdir(exist_ok=True)
    if "--worker" in sys.argv:
        worker()
    else:
        cmd = [sys.executable, __file__, "--worker"]
        if "--wsl" in sys.argv:
            cmd = ["wsl.exe", "-d", "Ubuntu", "--cd", str(root), "--", "env",
                   "ROOK_TEST_BIN=target/linux/debug", "python3", "app/integration/check-peer-restart.py", "--worker"]
        if lost_ack:
            cmd.append("--lost-ack")
        if pinned:
            cmd.append("--pinned")
        with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as channel:
            try:
                coordinator(channel, secrets.token_hex(32))
            finally:
                channel.stdin.close()
                channel.wait(timeout=30)
