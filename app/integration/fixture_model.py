from http.server import BaseHTTPRequestHandler
import json


class Model(BaseHTTPRequestHandler):
    """Local-only OpenAI fixture with a deterministic answer and turn check."""

    def log_message(self, *args):
        pass

    def send_body(self, mime, body):
        self.send_response(200)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.send_body("application/json", b'{"data":[{"id":"test","context_length":65536}]}')

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = request["messages"]
        payload = json.dumps(messages)
        checking = "VERDICT" in payload and "ROOK_FIXTURE_RESULT" in payload and "transcript" in payload and "event" in payload
        finish, message = "stop", {"role": "assistant"}
        if "Classify whether" in messages[0]["content"]:
            message["content"] = '{"action":"finish"}'
        elif "ROOK_TEST_APPROVAL_ALERT" in payload:
            finish = "tool_calls"
            message["tool_calls"] = [{"index": 0, "id": "test-notification", "type": "function",
                                     "function": {"name": "write_file", "arguments": json.dumps(
                                         {"path": "never.txt", "content": "private-action"})}}]
        elif not any(m["role"] == "tool" and "ROOK_FIXTURE_RESULT" in m["content"] for m in messages):
            assert checking or "ROOK_FIXTURE_PROMPT" in payload
            finish = "tool_calls"
            message["tool_calls"] = [{"index": 0, "id": "fixture-read", "type": "function",
                                     "function": {"name": "read_file", "arguments": '{"path":"fixture.txt"}'}}]
        elif checking:
            self.server.verifications += 1
            message["content"] = "EVIDENCE: ROOK_FIXTURE_RESULT\nVERDICT: holds"
        else:
            assert "ROOK_FIXTURE_PROMPT" in payload
            self.server.tasks += 1
            message["content"] = "ROOK_FIXTURE_RESULT"
        key = "delta" if request.get("stream") else "message"
        body = json.dumps({"choices": [{"index": 0, "finish_reason": finish, key: message}],
                           "usage": {"prompt_tokens": 10, "completion_tokens": 4}}).encode()
        if request.get("stream"):
            self.send_body("text/event-stream", b"data: " + body + b"\n\ndata: [DONE]\n\n")
        else:
            self.send_body("application/json", body)
