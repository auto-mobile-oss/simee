#!/usr/bin/env python3
"""A throwaway OAuth 2.0 server with PKCE, and one protected resource, for testing a stamped prototype
app's sign-in (docs/prototype.md "Signing in with a real provider"). Loopback only.

  GET  /authorize  a page with one link, "Allow", back to the redirect URI
  POST /token      the code for a bearer token, against the PKCE verifier
  GET  /me         needs that token in `Authorization`

It logs what was asked, never a code, a verifier or a token. `--token-file` writes each token it
issues, for a check that the token shows up nowhere else.
"""

import argparse
import base64
import hashlib
import html
import json
import secrets
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlencode, urlsplit

codes = {}
tokens = set()


def challenge_of(verifier):
    return base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).decode().rstrip("=")


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def note(self, text):
        print(f"{self.command} {urlsplit(self.path).path}: {text}", flush=True)

    def answer(self, status, body, kind="application/json"):
        data = (body if isinstance(body, str) else json.dumps(body)).encode()
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        url = urlsplit(self.path)
        query = {name: values[0] for name, values in parse_qs(url.query).items()}
        if url.path == "/authorize":
            self.authorize(query)
        elif url.path == "/me":
            header = self.headers.get("Authorization", "")
            if header.startswith("Bearer ") and header[7:] in tokens:
                self.note("200 with a token")
                self.answer(200, {"name": "Ada Lovelace"})
            else:
                self.note("401")
                self.answer(401, {"error": "invalid_token"})
        else:
            self.answer(404, {"error": "not_found"})

    def authorize(self, query):
        needed = ("response_type", "client_id", "redirect_uri", "state", "code_challenge")
        if (
            any(name not in query for name in needed)
            or query["response_type"] != "code"
            or query["client_id"] != self.server.client_id
            or query.get("code_challenge_method") != "S256"
        ):
            self.note("400, not a PKCE code request from this client")
            self.answer(400, {"error": "invalid_request"})
            return
        code = secrets.token_urlsafe(24)
        codes[code] = (query["code_challenge"], query["redirect_uri"])
        back = query["redirect_uri"] + "?" + urlencode({"code": code, "state": query["state"]})
        self.note("200, consent page")
        page = (
            "<!doctype html><meta name=viewport content='width=device-width'><title>Test sign-in</title>"
            "<body style='font:24px sans-serif;padding:32px'><h1>simee test server</h1>"
            f"<p><a style='display:inline-block;padding:24px;border:2px solid' href='{html.escape(back, quote=True)}'>Allow</a></p>"
        )
        self.answer(200, page, "text/html; charset=utf-8")

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        if urlsplit(self.path).path != "/token" or length > 65536:
            self.answer(404, {"error": "not_found"})
            return
        form = {name: values[0] for name, values in parse_qs(self.rfile.read(length).decode()).items()}
        challenge, redirect = codes.pop(form.get("code", ""), (None, None))
        if (
            form.get("grant_type") != "authorization_code"
            or challenge is None
            or challenge_of(form.get("code_verifier", "")) != challenge
            or form.get("redirect_uri") != redirect
            or form.get("client_id") != self.server.client_id
        ):
            self.note("400 invalid_grant")
            self.answer(400, {"error": "invalid_grant"})
            return
        token = secrets.token_urlsafe(32)
        tokens.add(token)
        if self.server.token_file:
            with open(self.server.token_file, "a", encoding="utf-8") as out:
                out.write(token + "\n")
        self.note("200, PKCE verified")
        self.answer(200, {"access_token": token, "token_type": "Bearer", "expires_in": self.server.expires_in})


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--port", type=int, default=8765)
    parser.add_argument("--client-id", default="simee-test")
    parser.add_argument("--expires-in", type=int, default=3600)
    parser.add_argument("--token-file")
    args = parser.parse_args()
    server = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    server.client_id, server.expires_in, server.token_file = args.client_id, args.expires_in, args.token_file
    print(f"listening on http://127.0.0.1:{server.server_address[1]}", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
