"""Krunk 0.31.1 harness (VM): a tiny local OpenAI-compatible server, like LM Studio or Ollama's /v1.
python mockai.py [port] [--ollama]   binds 127.0.0.1 only (so http://localhost:<port>/v1 also tests
how `localhost` resolves). GET /v1/models lists three models ({"data": [...]}, or Ollama's
{"models": [...]} with --ollama); POST /v1/chat/completions answers "Hello from the VM mock
(<model>)." streamed as SSE when the request asks for a stream. Every request goes to stdout."""
import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(sys.argv[1]) if len(sys.argv) > 1 and sys.argv[1].isdigit() else 1234
OLLAMA = "--ollama" in sys.argv
MODELS = ["local-llama-3.1-8b", "local-qwen2.5-7b", "local-mistral-7b"]


class H(BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        print("%s %s" % (self.command, self.path), flush=True)

    def send_json(self, code, obj):
        body = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path.rstrip("/").endswith("/models"):
            if OLLAMA:
                return self.send_json(200, {"models": [{"name": m, "model": m} for m in MODELS]})
            return self.send_json(200, {"object": "list", "data": [{"id": m, "object": "model", "owned_by": "vm"} for m in MODELS]})
        self.send_json(404, {"error": {"message": "not found"}})

    def do_POST(self):
        n = int(self.headers.get("Content-Length") or 0)
        req = json.loads(self.rfile.read(n) or b"{}")
        if not self.path.rstrip("/").endswith("/chat/completions"):
            return self.send_json(404, {"error": {"message": "not found"}})
        model = req.get("model", "?")
        text = "Hello from the VM mock (%s)." % model
        if not req.get("stream"):
            return self.send_json(200, {"id": "c1", "object": "chat.completion", "model": model,
                                        "choices": [{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": "stop"}],
                                        "usage": {"prompt_tokens": 10, "completion_tokens": 8, "total_tokens": 18}})
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.end_headers()

        def ev(obj):
            self.wfile.write(b"data: " + json.dumps(obj).encode() + b"\n\n")
            self.wfile.flush()

        base = {"id": "c1", "object": "chat.completion.chunk", "model": model}
        ev(dict(base, choices=[{"index": 0, "delta": {"role": "assistant", "content": ""}, "finish_reason": None}]))
        for w in text.split(" "):
            ev(dict(base, choices=[{"index": 0, "delta": {"content": w + " "}, "finish_reason": None}]))
        ev(dict(base, choices=[{"index": 0, "delta": {}, "finish_reason": "stop"}],
                usage={"prompt_tokens": 10, "completion_tokens": 8, "total_tokens": 18}))
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
