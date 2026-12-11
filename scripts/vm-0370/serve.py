# Krunk 0.37.0 VM fixture server: the v0370 folder on 127.0.0.1:18117 with Cache-Control: no-store
# (every load reaches the server, also a restored tab's: Chromium loads restored entries from the
# cache first), each request logged with its time to access.log (flushed at once). GET /__mark?x
# writes a marker line "--- x ---" (the harness marks "restart" and "click" this way).
import http.server, sys, time, os, urllib.parse
root = sys.argv[1]; bind = sys.argv[2] if len(sys.argv) > 2 else '127.0.0.1'
log = open(os.path.join(root, 'access.log' if bind == '127.0.0.1' else 'access-%s.log' % bind), 'a', buffering=1)
class H(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *a, **k): super().__init__(*a, directory=root, **k)
    def end_headers(self):
        self.send_header('Cache-Control', 'no-store')
        super().end_headers()
    def do_GET(self):
        if self.path.startswith('/__mark'):
            log.write('--- %s ---\n' % urllib.parse.unquote(self.path.partition('?')[2]))
            self.send_response(204); self.end_headers(); return
        return super().do_GET()
    # 0.37.0: the shadow-DOM login posts here; it always fails (as a real site may).
    def do_POST(self):
        n = int(self.headers.get('Content-Length') or 0)
        self.rfile.read(n)
        body = b'{"error":"bad login"}'
        self.send_response(401); self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body))); self.end_headers(); self.wfile.write(body)
    def log_message(self, fmt, *args):
        log.write('%s %s\n' % (time.strftime('%H:%M:%S'), fmt % args))
http.server.ThreadingHTTPServer((bind, 18117), H).serve_forever()
