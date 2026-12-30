"""A stand-in for EC2's instance metadata on 127.0.0.1:8169: `spot-metadata.py FILE` gives the spot notice in FILE
once there is one (#5618)."""

import http.server, pathlib, sys
notice = pathlib.Path(sys.argv[1])
class Metadata(http.server.BaseHTTPRequestHandler):
    def answer(self, code, text=""):
        self.send_response(code)
        self.end_headers()
        self.wfile.write(text.encode())
    def do_PUT(self):
        self.answer(200, "a-token") if self.path == "/latest/api/token" else self.answer(404)
    def do_GET(self):
        if self.headers.get("X-aws-ec2-metadata-token") != "a-token":
            return self.answer(401)
        if self.path == "/latest/meta-data/spot/instance-action" and notice.exists():
            return self.answer(200, notice.read_text())
        self.answer(404)
http.server.HTTPServer(("127.0.0.1", 8169), Metadata).serve_forever()
