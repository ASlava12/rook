"""Measure input bursts in a real Windows ConPTY using an isolated Rook and a loopback model."""

import http.server
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

import pyte
from winpty import PtyProcess


class Mock(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_POST(self):
        q = json.loads(self.rfile.read(int(self.headers["content-length"])))
        msg = "Checked the file."
        if q.get("stream"):
            body = (
                "data: "
                + json.dumps(
                    dict(
                        choices=[
                            dict(index=0, delta=dict(content=msg), finish_reason="stop")
                        ],
                        usage=dict(prompt_tokens=2010, completion_tokens=8),
                    )
                )
                + "\n\ndata: [DONE]\n\n"
            )
            mime = "text/event-stream"
        else:
            body = json.dumps(
                dict(
                    model="fixture",
                    choices=[
                        dict(
                            message=dict(
                                role="assistant", content='{"action":"finish"}'
                            ),
                            finish_reason="stop",
                        )
                    ],
                )
            )
            mime = "application/json"
        self.send_response(200)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body.encode())


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Mock)
threading.Thread(target=server.serve_forever, daemon=True).start()
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as d:
    env = dict(os.environ, ROOK_HOME=d, ROOK_CONFIG_DIR=d, ROOK_LOG="error")
    Path(d, "config.toml").write_text(f"""[agent]
model="offline"
install_servers=false
[models.offline]
model="fixture"
api="openai"
url="http://127.0.0.1:{server.server_port}/v1"
context_window=131072
""")
    exe = str(Path(sys.argv[1]).resolve(strict=True))
    task = "Review the rows below.\n" + "\n".join(f"row{i:04} abc" for i in range(600))
    res = subprocess.run(
        [exe, "run", task], cwd=d, env=env, capture_output=True, timeout=40
    )
    res.check_returncode()
    proc = PtyProcess.spawn(
        [exe, "tui", "--alone", "--session", "last"],
        cwd=d,
        env=env,
        dimensions=(40, 120),
    )
    screen = pyte.Screen(120, 40)
    stream = pyte.Stream(screen)

    def read():
        while True:
            try:
                out = proc.read(8192)
            except (EOFError, OSError):
                break
            if not out:
                break
            stream.feed(out)

    threading.Thread(target=read, daemon=True).start()

    def wait(needle, keys=None):
        start = time.perf_counter()
        limit = 10 if keys is None else 5
        if keys is not None:
            proc.write(keys)
        while time.perf_counter() - start < limit:
            if needle in "\n".join(screen.display):
                return round((time.perf_counter() - start) * 1000, 1)
            time.sleep(0.005)
        print("timeout", needle, screen.display[:2], screen.display[-4:], flush=True)
        raise RuntimeError(needle)

    try:
        wait("commands")
        print("ready", flush=True)
        print("PgUp", wait("lines back", "\x1b[5~"), screen.display[0], flush=True)
        proc.write("\x1b[F")
        time.sleep(0.3)
        assert "lines back" not in screen.display[0]
        print("wheel 180 up ms", wait("lines back", "\x1b[<64;10;12M" * 180), flush=True)
        time.sleep(0.5)
        assert "lines back" in screen.display[0]
        print("settled", screen.display[0], flush=True)
        print(
            "wheel 180 down + draft ms",
            wait("zPROBE_1", "\x1b[<65;10;12M" * 180 + "zPROBE_1"),
            screen.display[0],
            flush=True,
        )
        assert "lines back" not in screen.display[0]
        print(
            "page 360 + draft ms",
            wait("zPROBE_2", "\x1b[5~" * 180 + "\x1b[6~" * 180 + "zPROBE_2"),
            screen.display[0],
            flush=True,
        )
        time.sleep(1)
        assert "lines back" not in screen.display[0]
        print("idle and at end", flush=True)
    finally:
        proc.close(force=True)
        server.shutdown()
        server.server_close()
