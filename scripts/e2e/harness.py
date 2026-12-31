#!/usr/bin/env -S python3 -I
"""The end-to-end method matrix (scripts/e2e-harness.sh runs this; docs/development.md "End-to-end harness").

Creates its own iOS simulator and Android AVD, boots them, calls every method in `help` on each
platform the method lists, once per backend (`native`, `stock`) where the method has two, through
the API socket of a private `simee serve`; then a smoke set through the CLI (`simee call` and a few
subcommands) and the MCP server (`simee mcp`, stdio), and the desktop binary's scriptable flags.
Writes report.json and report.md, compares them with a recorded baseline and exits 1 on a
regression (a row that passed in the baseline and now fails, or a failure the baseline doesn't
know), 2 on a usage or setup error. Deletes the devices it made, whatever happened.

How each method is called is scripts/e2e/matrix.json: its params per platform, the order, which
are in the smoke set, what a call saves for later ones, and why a method is skipped. A method the
matrix doesn't name is called with `{device}` when that is all it needs, else skipped with "no
fixture", so a new method shows up in the report as a gap.

Standard library only; run with `python3 -I`.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import platform as host_platform
import re
import secrets
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HERE = Path(__file__).resolve().parent
PLATFORMS = ("ios", "android")
BACKENDS = ("native", "stock")
PHASES = ("setup", "read", "act", "state", "teardown")


def log(*a: object) -> None:
    print("e2e:", *a, file=sys.stderr, flush=True)


# --- the API socket ---------------------------------------------------------------------------


class CallError(Exception):
    pass


class Client:
    """One JSON-lines connection to `simee serve`; reconnects after a timeout."""

    def __init__(self, path: str) -> None:
        self.path = path
        self.sock: socket.socket | None = None
        self.buf = b""
        self.n = 0

    def _connect(self) -> socket.socket:
        if self.sock is None:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.connect(self.path)
            self.sock, self.buf = s, b""
        return self.sock

    def close(self) -> None:
        if self.sock is not None:
            self.sock.close()
            self.sock = None

    def call(self, method: str, params: dict, timeout: float) -> object:
        try:
            s = self._connect()
        except OSError as e:
            self.sock = None
            raise CallError(f"no simee serve at {self.path}: {e}") from None
        self.n += 1
        s.settimeout(timeout)
        try:
            s.sendall(json.dumps({"id": self.n, "method": method, "params": params}).encode() + b"\n")
            while b"\n" not in self.buf:
                chunk = s.recv(1 << 20)
                if not chunk:
                    raise CallError("server closed the connection")
                self.buf += chunk
        except (socket.timeout, OSError) as e:
            self.close()  # the reply may still come: a new connection starts clean
            raise CallError(f"timeout after {timeout:.0f} s" if isinstance(e, socket.timeout) else str(e)) from None
        line, self.buf = self.buf.split(b"\n", 1)
        try:
            reply = json.loads(line)
        except json.JSONDecodeError as e:
            raise CallError(f"a reply that isn't JSON: {e}") from None
        if not reply.get("ok"):
            err = reply.get("error")
            raise CallError(err if isinstance(err, str) else json.dumps(err))
        return reply.get("result")


# --- matrix --------------------------------------------------------------------------------------


def split_top(s: str) -> list[str]:
    """Splits a help params string at top-level commas."""
    out, depth, cur = [], 0, ""
    for ch in s:
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
        if ch == "," and depth == 0:
            out.append(cur.strip())
            cur = ""
        else:
            cur += ch
    if cur.strip():
        out.append(cur.strip())
    return out


def required_params(params: str, plat: str) -> list[str]:
    """The names a call must give on this platform, from help's params string (`a, b?; iOS: c`)."""
    req = []
    for section in params.split(";"):
        section = section.strip()
        m = re.match(r"^(iOS|Android):\s*(.*)$", section)
        if m:
            if (m.group(1) == "iOS") != (plat == "ios"):
                continue
            section = m.group(2)
        for item in split_top(section):
            name = re.split(r"[?(\s]", item, maxsplit=1)[0]
            if not name or "?" in item.split("(")[0] or "|" in item.split("(")[0]:
                continue
            req.append(name)
    return req


def subst(v: object, env: dict) -> object:
    """Replaces `{name}` in strings (a whole-string `{name}` keeps the value's type)."""
    if isinstance(v, str):
        m = re.fullmatch(r"\{(\w+)\}", v)
        if m:
            if m.group(1) not in env:
                raise KeyError(m.group(1))
            return env[m.group(1)]

        def one(mm: re.Match) -> str:
            if mm.group(1) not in env:
                raise KeyError(mm.group(1))
            return str(env[mm.group(1)])

        return re.sub(r"\{(\w+)\}", one, v)
    if isinstance(v, list):
        return [subst(x, env) for x in v]
    if isinstance(v, dict):
        return {k: subst(x, env) for k, x in v.items()}
    return v


def dig(v: object, path: str) -> object:
    """`a.b.0.c` into a result. `list[k=v]` takes a list's first item whose field k is v;
    `**[k~v]` the first dict at or under this point (depth first) whose list field k holds v."""
    for part in path.split("."):
        m = re.fullmatch(r"(\w*|\*\*)\[(\w+)([=~])([^\]]*)\]", part)
        if m:
            name, key, op, want = m.groups()
            if name == "**":
                v = _first_under(v, key, want)
            else:
                items = v.get(name) if isinstance(v, dict) and name else v
                if not isinstance(items, list):
                    raise KeyError(path)
                v = next((i for i in items if isinstance(i, dict) and _field_is(i, key, op, want)), None)
            if v is None:
                raise KeyError(path)
        elif isinstance(v, list) and part.lstrip("-").isdigit():
            v = v[int(part)]
        elif isinstance(v, dict) and part in v:
            v = v[part]
        else:
            raise KeyError(path)
    return v


def _field_is(item: dict, key: str, op: str, want: str) -> bool:
    got = item.get(key)
    if op == "~":
        return isinstance(got, list) and want in got
    return str(got).lower() == want.lower() if isinstance(got, bool) else str(got) == want


def _first_under(v: object, key: str, want: str) -> object:
    stack = [v]
    while stack:
        cur = stack.pop()
        if isinstance(cur, dict):
            if _field_is(cur, key, "~", want):
                return cur
            stack.extend(reversed([c for c in cur.values() if isinstance(c, (dict, list))]))
        elif isinstance(cur, list):
            stack.extend(reversed(cur))
    return None


class Case:
    """One call to make: a method on a platform with one backend (or none) and one variant."""

    def __init__(self, entry: dict, plat: str, backend: str | None, help_row: dict | None) -> None:
        self.entry = entry
        self.method = entry["method"]
        self.variant = entry.get("variant", "")
        self.plat = plat
        self.backend = backend
        self.help = help_row
        spec = dict(entry.get("params", {}))
        pspec = entry.get(plat, {})
        self.skip = pspec.get("skip") if isinstance(pspec, dict) else None
        self.skip = self.skip or entry.get("skip")
        if isinstance(pspec, dict):
            spec.update(pspec.get("params", {}))
        # A platform's null drops a shared param (`usage` where Android takes `android_keycode`).
        self.params = {k: v for k, v in spec.items() if v is not None}
        self.phase = (pspec.get("phase") if isinstance(pspec, dict) else None) or entry.get("phase", "act")
        self.timeout = float((pspec.get("timeout") if isinstance(pspec, dict) else None) or entry.get("timeout", 60))
        self.save = {**entry.get("save", {}), **(pspec.get("save", {}) if isinstance(pspec, dict) else {})}
        self.expect_error = (pspec.get("expect_error") if isinstance(pspec, dict) else None) or entry.get("expect_error")
        self.skip_if_error = entry.get("skip_if_error", []) + (pspec.get("skip_if_error", []) if isinstance(pspec, dict) else [])
        self.smoke = bool(entry.get("smoke", False))
        self.after = entry.get("after", [])
        self.before = (pspec.get("before") if isinstance(pspec, dict) else None) or entry.get("before", [])
        # A call that answers "not yet" (a transcode still running) is tried again for retry_s.
        self.retry_on = entry.get("retry_on")
        self.retry_s = float(entry.get("retry_s", 0))
        self.full_only = bool(entry.get("full_only", False))

    @property
    def key(self) -> str:
        return "|".join([self.plat, self.method + (f"#{self.variant}" if self.variant else ""), self.backend or "-"])


def throwaway_ca(files: Path) -> str | None:
    """A self-signed CA, made for this run, for cert_install and cert_remove: its PEM text, or None
    without openssl (those rows then skip)."""
    pem, key = files / "e2e-ca.pem", files / "e2e-ca.key"
    try:
        subprocess.run(
            ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=simee e2e throwaway CA",
             "-keyout", str(key), "-out", str(pem)],
            check=True, capture_output=True, timeout=60,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    return pem.read_text()


def load_matrix(help_rows: list[dict]) -> list[dict]:
    """matrix.json's entries in order, then an auto entry for each method it doesn't name."""
    data = json.loads((HERE / "matrix.json").read_text())
    entries = [e for e in data["entries"] if isinstance(e, dict) and "method" in e]
    named = {e["method"] for e in entries}
    for row in help_rows:
        if row["method"] not in named:
            entries.append({"method": row["method"], "auto": True})
    return entries


def expand(entries: list[dict], help_by: dict[str, dict], plats: list[str], smoke: bool) -> list[Case]:
    cases: list[Case] = []
    for e in entries:
        row = help_by.get(e["method"])
        if row is None:
            log(f"matrix names {e['method']}, which help doesn't list: ignored")
            continue
        if e.get("setup_row"):
            continue  # the harness's own setup call records it
        for plat in plats:
            if plat not in row["platforms"]:
                continue
            backends = row.get("backends", {}).get(plat)
            for b in BACKENDS if backends else [None]:
                c = Case(e, plat, b, row)
                if smoke and not c.smoke:
                    continue
                if not smoke or c.smoke:
                    cases.append(c)
    order = {p: i for i, p in enumerate(PHASES)}
    # Stable: matrix order inside a phase.
    return sorted(cases, key=lambda c: order.get(c.phase, 2))


# --- results ---------------------------------------------------------------------------------------


class Results:
    def __init__(self) -> None:
        self.rows: list[dict] = []
        self.lock = threading.Lock()

    def add(self, front: str, plat: str, method: str, backend: str | None, result: str, ms: float, error: str = "", **extra) -> None:
        row = {
            "front": front,
            "platform": plat,
            "method": method,
            "backend": backend or "-",
            "result": result,
            "duration_ms": round(ms),
            "error": (error or "")[:600],
        }
        row.update({k: v for k, v in extra.items() if v is not None})
        with self.lock:
            self.rows.append(row)
        mark = {"pass": "ok  ", "fail": "FAIL", "skip": "skip"}[result]
        log(f"{mark} {front:4} {plat:7} {method:28} {backend or '-':6} {round(ms):>7} ms  {(error or '')[:140]}")


def row_key(r: dict) -> str:
    return "|".join([r["front"], r["platform"], r["method"], r["backend"]])


# --- one platform's run ----------------------------------------------------------------------------


AUTO_FILL = {"device": "{device}"}


def plan(c: Case, env: dict, front: str = "api", before_saves: set[str] | None = None) -> tuple[str | None, dict]:
    """(why it is skipped, or None; the call's params with the backend) for one front.
    before_saves: variables the case's before calls will save, counted as given."""
    if before_saves:
        env = {**{v: "" for v in before_saves}, **env}
    if c.skip:
        return c.skip, {}
    if c.backend:
        sup = c.help.get("backends", {}).get(c.plat, {}).get(c.backend)
        if sup == "missing":
            return f"help: no {c.backend} path on {c.plat} yet", {}
        if isinstance(sup, dict) and "since" in sup and c.plat == "android" and env.get("api", 99) < sup["since"]:
            return f"help: {c.backend} from API {sup['since']}", {}
    params = c.params
    if c.entry.get("auto"):
        req = required_params(c.help["params"], c.plat)
        missing = [r for r in req if r not in AUTO_FILL]
        if missing:
            return "no fixture for " + ", ".join(missing), {}
        # A method that names no device may act on the whole host (a prune, a reset of every
        # device): it runs only once matrix.json names it.
        if "device" not in req:
            return "no fixture: names no device, so matrix.json must say how to call it", {}
        params = {r: AUTO_FILL[r] for r in req}
    # What a front can't pass (MCP answers a screenshot in its result, never to a path).
    params = {k: v for k, v in params.items() if k not in c.entry.get(f"{front}_drop", [])}
    try:
        p = subst(params, env)
    except KeyError as e:
        return f"needs {e.args[0]}, which an earlier call didn't give", {}
    if c.backend:
        p["backend"] = c.backend
    return None, p


DEVICE_GONE = re.compile(r"isn't running; boot it first|isn't booted|device offline")


def device_running(client: "Client", device: str) -> bool:
    try:
        info = client.call("info", {"device": device}, 60)
    except CallError:
        return False
    dev = info.get("device", info) if isinstance(info, dict) else {}
    return str(dev.get("state", "")).lower() == "booted"


def run_platform(sock: str, plat: str, cases: list[Case], env: dict, results: Results, deadline: float, stop: threading.Event | None = None) -> None:
    client = Client(sock)
    for c in cases:
        if c.plat != plat:
            continue
        if stop is not None and stop.is_set():
            break
        name = c.method + (f"#{c.variant}" if c.variant else "")
        try:
            run_case(client, plat, c, name, env, results, deadline)
        except Exception as e:  # noqa: BLE001 - one broken case is a fail row, not a dead platform
            results.add("api", plat, name, c.backend, "fail", 0, f"the harness failed on this case: {type(e).__name__}: {e}")
    client.close()


def run_case(client: "Client", plat: str, c: Case, name: str, env: dict, results: Results, deadline: float) -> None:
    if c.full_only and env.get("_smoke"):
        return
    if time.monotonic() > deadline:
        results.add("api", plat, name, c.backend, "skip", 0, "the run's time budget ran out")
        return
    if env.get("_gone"):
        results.add("api", plat, name, c.backend, "skip", 0, f"the device stopped during {env['_gone']}")
        return
    env["backend"] = c.backend or "auto"
    # A variable a before call saves is the one the case uses: plan once to skip early, and
    # again after those calls (an `act` on the window its own observe just named).
    why, p = plan(c, env, before_saves={v for b in c.before for v in b.get("save", {})})
    if why:
        results.add("api", plat, name, c.backend, "skip", 0, why)
        return
    for b in c.before:
        for var in b.get("save", {}):
            env.pop(var, None)
    for b in c.before:
        try:
            got = client.call(b["method"], subst(b.get("params", {}), env), float(b.get("timeout", 60)))
            for var, path in b.get("save", {}).items():
                env[var] = dig(got, path)
        except (CallError, KeyError, IndexError, TypeError) as e:
            log(f"{name}: setup {b['method']} failed: {e}")
    if c.before:
        why, p = plan(c, env)
        if why:
            results.add("api", plat, name, c.backend, "skip", 0, why)
            return
    t0 = time.monotonic()
    try:
        while True:
            try:
                res = client.call(c.method, p, c.timeout)
                break
            except CallError as e:
                if not (c.retry_on and re.search(c.retry_on, str(e), re.I) and time.monotonic() - t0 < c.retry_s):
                    raise
                time.sleep(2)
        ms = (time.monotonic() - t0) * 1000
        dump(env, name, c.backend, res)
        used = res.get("backend_used") if isinstance(res, dict) else None
        if c.expect_error:
            results.add("api", plat, name, c.backend, "fail", ms, f"expected an error matching {c.expect_error!r}, got a result")
        elif c.backend and used and used != c.backend:
            results.add("api", plat, name, c.backend, "fail", ms, f"asked for {c.backend}, ran {used}: {res.get('fallback_reason', '')}", backend_used=used)
        else:
            results.add("api", plat, name, c.backend, "pass", ms, backend_used=used)
            for var, path in c.save.items():
                try:
                    env[var] = dig(res, path)
                except (KeyError, IndexError, TypeError):
                    log(f"{name}: no {path} in the result for {var}")
    except CallError as e:
        ms = (time.monotonic() - t0) * 1000
        msg = str(e)
        if c.expect_error and re.search(c.expect_error, msg, re.I):
            results.add("api", plat, name, c.backend, "pass", ms, f"expected error: {msg}")
        elif any(re.search(x, msg, re.I) for x in c.skip_if_error):
            results.add("api", plat, name, c.backend, "skip", ms, f"environment: {msg}")
        elif DEVICE_GONE.search(msg) and not device_running(client, env["device"]) and c.method not in ("shutdown", "delete", "erase", "boot"):
            results.add("api", plat, name, c.backend, "fail", ms, f"the device stopped during the run (files/{plat}/emu-logs may say why): {msg}")
            env["_gone"] = name
        else:
            results.add("api", plat, name, c.backend, "fail", ms, msg)
    for a in c.after:
        try:
            client.call(a["method"], subst(a.get("params", {}), env), float(a.get("timeout", 60)))
        except (CallError, KeyError) as e:
            log(f"{name}: cleanup {a['method']} failed: {e}")


def dump(env: dict, name: str, backend: str | None, res: object) -> None:
    """Keeps each result (cut at 64 KiB) for writing fixtures: files/<platform>/results/."""
    d = Path(env["files"]) / "results"
    d.mkdir(exist_ok=True)
    text = json.dumps(res, indent=1)
    (d / f"{name.replace('#', '.')}{'.' + backend if backend else ''}.json").write_text(text[:65536])


# --- fronts: CLI, MCP, desktop ---------------------------------------------------------------------


def run_cli(simee: str, envp: dict, devs: dict, results: Results, out: Path, cases: list[Case], env_by_plat: dict) -> None:
    """The CLI: subcommands that print, and `simee call` for the smoke set."""
    def cli(plat: str, label: str, argv: list[str], timeout: float = 120) -> subprocess.CompletedProcess | None:
        t0 = time.monotonic()
        try:
            cp = subprocess.run([simee, *argv], env=envp, capture_output=True, text=True, timeout=timeout)
        except subprocess.TimeoutExpired:
            results.add("cli", plat, label, None, "fail", (time.monotonic() - t0) * 1000, f"timeout after {timeout:.0f} s")
            return None
        ms = (time.monotonic() - t0) * 1000
        if cp.returncode == 0:
            results.add("cli", plat, label, None, "pass", ms)
        else:
            results.add("cli", plat, label, None, "fail", ms, (cp.stderr or cp.stdout).strip().splitlines()[-1:][0] if (cp.stderr or cp.stdout).strip() else f"exit {cp.returncode}")
        return cp

    cli("host", "--version", ["--version"])
    cli("host", "help", ["call", "help"])
    cli("host", "doctor", ["doctor"])
    cli("host", "list", ["list"])
    for plat, dev in devs.items():
        cli(plat, "screenshot", ["screenshot", dev, str(out / f"cli-{plat}.png")])
        cli(plat, "thumbnail", ["thumbnail", dev, str(out / f"cli-{plat}-thumb.png")])
        cli(plat, "apps", ["apps", dev])
        cli(plat, "safe-area", ["safe-area", dev])
        cli(plat, "settle", ["settle", dev], 300)
        if plat == "android":
            cli(plat, "getprop", ["getprop", dev, "ro.build.version.sdk", "--value"])
            cli(plat, "users", ["users", dev])
        # `simee call` for each smoke read.
        for c in cases:
            if c.plat != plat or not c.smoke or c.phase not in ("read", "act") or c.entry.get("cli") is False:
                continue
            why, p = plan(c, env_by_plat[plat], "cli")
            if why:
                continue  # the api front's row says why
            run_before(envp["SIMEE_SOCKET"], c, env_by_plat[plat])
            cli(plat, f"call {c.method}" + (f" ({c.backend})" if c.backend else ""), ["call", c.method, json.dumps(p)], c.timeout + 30)


class Mcp:
    """`simee mcp` over stdio. One reader thread files every reply by its id, so a call that timed
    out can't take the next call's reply."""

    def __init__(self, simee: str, envp: dict, admission: str) -> None:
        # Its own session: a terminal's Ctrl-C reaches the harness, which cleans up, and not the server.
        self.p = subprocess.Popen([simee, "mcp", "--no-audit-log", "--admission", admission], env=envp, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, start_new_session=True)
        self.n = 0
        self.replies: dict[int, dict] = {}
        self.cv = threading.Condition()
        self.done = False
        threading.Thread(target=self._read, daemon=True).start()

    def rpc(self, method: str, params: dict, timeout: float = 120) -> dict:
        self.n += 1
        want = self.n
        assert self.p.stdin
        try:
            self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": want, "method": method, "params": params}) + "\n")
            self.p.stdin.flush()
        except OSError as e:
            raise CallError(f"mcp server gone: {e}") from None
        end = time.monotonic() + timeout
        with self.cv:
            while want not in self.replies and not self.done:
                left = end - time.monotonic()
                if left <= 0:
                    raise CallError(f"timeout after {timeout:.0f} s")
                self.cv.wait(left)
            reply = self.replies.pop(want, None)
        if reply is None:
            raise CallError("mcp server exited")
        if "error" in reply:
            raise CallError(json.dumps(reply["error"]))
        return reply["result"]

    def _read(self) -> None:
        assert self.p.stdout
        for line in self.p.stdout:
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(msg, dict) and isinstance(msg.get("id"), int):
                with self.cv:
                    self.replies[msg["id"]] = msg
                    self.cv.notify_all()
        with self.cv:
            self.done = True
            self.cv.notify_all()

    def close(self) -> None:
        if self.p.stdin:
            try:
                self.p.stdin.close()
            except OSError:
                pass
        for sig, wait in ((None, 15), (signal.SIGINT, 10), (signal.SIGKILL, 10)):
            if sig is not None:
                self.p.send_signal(sig)
            try:
                self.p.wait(wait)
                return
            except subprocess.TimeoutExpired:
                continue


def run_mcp(simee: str, envp: dict, help_rows: list[dict], results: Results, cases: list[Case], env_by_plat: dict, admission: str) -> None:
    envp = {**envp, "SIMEE_MCP_TOOLSETS": "all"}
    m = Mcp(simee, envp, admission)
    try:
        t0 = time.monotonic()
        try:
            m.rpc("initialize", {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "simee-e2e", "version": "1"}})
            m.p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
            m.p.stdin.flush()
            results.add("mcp", "host", "initialize", None, "pass", (time.monotonic() - t0) * 1000)
        except CallError as e:
            results.add("mcp", "host", "initialize", None, "fail", (time.monotonic() - t0) * 1000, str(e))
            return
        for label, meth in (("tools/list", "tools/list"), ("resources/list", "resources/list"), ("prompts/list", "prompts/list")):
            t0 = time.monotonic()
            try:
                items, cursor, key = [], None, meth.split("/")[0]
                while True:
                    r = m.rpc(meth, {"cursor": cursor} if cursor else {})
                    items += r.get(key, [])
                    cursor = r.get("nextCursor")
                    if not cursor:
                        break
                ms = (time.monotonic() - t0) * 1000
                if meth == "tools/list":
                    names = {t["name"] for t in items}
                    missing = sorted({r["method"] for r in help_rows} - names - {"help"})
                    if missing:
                        results.add("mcp", "host", label, None, "fail", ms, f"{len(missing)} methods with no tool: {', '.join(missing[:12])}")
                    else:
                        results.add("mcp", "host", label, None, "pass", ms, f"{len(items)} tools")
                else:
                    results.add("mcp", "host", label, None, "pass", ms, f"{len(items)} {key}")
            except CallError as e:
                results.add("mcp", "host", label, None, "fail", (time.monotonic() - t0) * 1000, str(e))
        for c in cases:
            if not c.smoke or c.phase not in ("read", "act") or c.entry.get("mcp") is False:
                continue
            why, args = plan(c, env_by_plat[c.plat], "mcp")
            if why:
                continue  # the api front's row says why
            run_before(envp["SIMEE_SOCKET"], c, env_by_plat[c.plat])
            t0 = time.monotonic()
            label = c.method + (f"#{c.variant}" if c.variant else "")
            try:
                r = m.rpc("tools/call", {"name": c.method, "arguments": args}, c.timeout + 30)
                ms = (time.monotonic() - t0) * 1000
                if r.get("isError"):
                    text = " ".join(x.get("text", "") for x in r.get("content", []) if isinstance(x, dict))
                    results.add("mcp", c.plat, label, c.backend, "fail", ms, text)
                else:
                    results.add("mcp", c.plat, label, c.backend, "pass", ms)
            except CallError as e:
                results.add("mcp", c.plat, label, c.backend, "fail", (time.monotonic() - t0) * 1000, str(e))
    finally:
        m.close()


def run_desktop(desktop: str | None, envp: dict, results: Results, out: Path) -> None:
    if not desktop:
        results.add("desk", "host", "--list-environments", None, "skip", 0, "no desktop binary (--desktop)")
        return

    def run(label: str, argv: list[str], timeout: float = 120) -> subprocess.CompletedProcess | None:
        t0 = time.monotonic()
        try:
            cp = subprocess.run([desktop, *argv], env=envp, capture_output=True, text=True, timeout=timeout)
        except subprocess.TimeoutExpired:
            results.add("desk", "host", label, None, "fail", (time.monotonic() - t0) * 1000, f"timeout after {timeout:.0f} s")
            return None
        ms = (time.monotonic() - t0) * 1000
        ok = cp.returncode == 0
        results.add("desk", "host", label, None, "pass" if ok else "fail", ms, "" if ok else (cp.stderr.strip().splitlines() or [f"exit {cp.returncode}"])[-1])
        return cp

    cp = run("--list-environments", ["--list-environments"])
    if cp and cp.returncode == 0 and "daylight" not in cp.stdout:
        results.rows[-1].update(result="fail", error="daylight missing from --list-environments")
    t0 = time.monotonic()
    cp = subprocess.run([desktop, "--list-scenes"], env=envp, capture_output=True, text=True, timeout=120)
    if "no agent tooling" in cp.stderr + cp.stdout:
        results.add("desk", "host", "--snap", None, "skip", (time.monotonic() - t0) * 1000, "this desktop build has no headless tooling (a release build; pass a debug build with --desktop)")
        return
    scenes = [s.split()[0] for s in cp.stdout.splitlines() if s.strip()]
    results.add("desk", "host", "--list-scenes", None, "pass" if cp.returncode == 0 and scenes else "fail", (time.monotonic() - t0) * 1000, f"{len(scenes)} scenes")
    for scene in [s for s in ("demo", "empty") if s in scenes][:1] or scenes[:1]:
        run(f"--snap {scene}", ["--snap", str(out / f"desktop-{scene}.png"), "--scene", scene, "--settle"], 300)


# --- devices ---------------------------------------------------------------------------------------


def wait_socket(sock: str, timeout: float) -> None:
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        try:
            Client(sock).call("identity", {}, 5)
            return
        except (CallError, OSError, FileNotFoundError, ConnectionRefusedError):
            time.sleep(0.2)
    raise SystemExit("e2e: simee serve didn't answer in time")


def find_fixture(args_path: str | None, pattern: str, root: Path) -> str | None:
    if args_path:
        return args_path if Path(args_path).exists() else None
    hits = sorted(root.glob(pattern))
    return str(hits[0]) if hits else None


def create_admission(admission: str) -> str:
    """create and clone take refuse or ignore; wait is for boots."""
    return "ignore" if admission == "ignore" else "refuse"


def boot_gate(args: argparse.Namespace) -> None:
    """`$BOOT_PREFIX true` before each boot (e.g. `boot-slot.sh --`): a host gate admits the boot
    and spaces boots apart. A gate that refuses ends the run as a setup error."""
    prefix = os.environ.get("BOOT_PREFIX", "")
    if not prefix:
        return
    cp = subprocess.run([*shlex.split(prefix), "true"], check=False)
    if cp.returncode != 0:
        raise CallError(f"the boot gate ({prefix}) refused: exit {cp.returncode}")


def make_devices(c: Client, plats: list[str], args: argparse.Namespace, run_id: str, results: Results, made: dict[str, dict]) -> None:
    """Creates and boots one device per platform into `made` ({plat: {id, name, ...}}), each one
    as soon as it exists, so a failure part way leaves `made` naming every device to delete."""
    for plat in plats:
        name = run_names(run_id)[0 if plat == "ios" else 1]
        p = {"name": name, "platform": plat, "created_by": "e2e", "admission": create_admission(args.admission)}
        if plat == "ios":
            p.update(device_type=args.ios_device_type, runtime=args.ios_runtime)
        else:
            p.update(system_image=args.android_image)
        log(f"creating {plat} device {name}")
        t0 = time.monotonic()
        try:
            # create takes no `wait`: under --admission wait, a hold is tried again, for up to 15
            # minutes, as a boot's own wait would.
            give_up = time.monotonic() + 900
            while True:
                try:
                    c.call("create", p, 300)
                    break
                except CallError as e:
                    if args.admission != "wait" or "admission hold" not in str(e) or time.monotonic() > give_up:
                        raise
                    log(f"{plat}: the host has no room yet; trying create again in 30 s ({str(e)[:120]})")
                    time.sleep(30)
        finally:
            # Named even when create failed, timed out or was interrupted: it may have made the
            # device anyway. A new connection: an interrupted call's reply may still be unread on
            # the old one. If this lookup fails too, the end-of-run sweep finds it by its name.
            c.close()
            try:
                dev = next((d for d in c.call("devices", {"platform": plat}, 120) if d.get("name") == name), None)
            except CallError:
                dev = None
            if dev:
                made[plat] = {"id": dev["udid"], "name": name}
        results.add("api", plat, "create", None, "pass", (time.monotonic() - t0) * 1000)
        if plat not in made:
            raise CallError(f"created {name}, but devices doesn't list it")
    for plat in plats:
        log(f"booting {plat} device {made[plat]['name']}")
        boot_gate(args)
        t0 = time.monotonic()
        c.call("boot", {"device": made[plat]["id"], "admission": args.admission}, 900)
        made[plat]["boot_ms"] = round((time.monotonic() - t0) * 1000)
        results.add("api", plat, "boot#first", None, "pass", made[plat]["boot_ms"])


def run_before(sock: str, c: Case, env: dict) -> None:
    """A smoke case's before calls, for the CLI and MCP fronts (their saves are the api front's)."""
    if not c.before:
        return
    client = Client(sock)
    env = {**env, "backend": c.backend or "auto"}
    for b in c.before:
        try:
            client.call(b["method"], subst(b.get("params", {}), env), float(b.get("timeout", 60)))
        except (CallError, KeyError) as e:
            log(f"{c.method}: setup {b['method']} failed: {e}")
    client.close()


def stop_readers(sock: str, devs: dict) -> None:
    c = Client(sock)
    for dev in devs.values():
        try:
            c.call("observe_stop", {"device": dev}, 60)
        except CallError as e:
            log(f"observe_stop on {dev}: {e}")
    c.close()


def keep_avd_logs(avd: str, dest: Path) -> None:
    """Copies the AVD's simee logs (emu.log, console.log) into the report: deleting the device
    deletes them, and they say why an emulator stopped."""
    home = os.environ.get("ANDROID_AVD_HOME") or str(Path(os.environ.get("ANDROID_USER_HOME") or Path.home() / ".android") / "avd")
    src = Path(home) / f"{avd}.avd" / "simee"
    if not src.is_dir():
        return
    dest.mkdir(parents=True, exist_ok=True)
    for f in src.glob("*.log"):
        try:
            shutil.copy2(f, dest / f.name)
        except OSError as e:
            log(f"couldn't keep {f}: {e}")


def run_names(run_id: str) -> list[str]:
    """The names this run gives its devices; a clone or import adds to one."""
    return [f"simee-e2e-{run_id}", f"simee_e2e_{run_id}"]


def delete_devices(sock: str, made: dict[str, dict], prefixes: list[str]) -> None:
    c = Client(sock)
    for plat, d in made.items():
        for meth in ("shutdown", "delete"):
            try:
                c.call(meth, {"device": d["id"]}, 300)
            except CallError as e:
                if meth == "delete":
                    log(f"couldn't delete {plat} device {d['name']}: {e}")
    # Anything else this run made carries one of its names as a prefix: a clone or import whose own
    # cleanup failed, or a device whose create was interrupted before it was recorded.
    try:
        left = [x for x in c.call("devices", {}, 120) if any(x.get("name", "").startswith(n) for n in prefixes)]
    except CallError as e:
        log(f"couldn't list devices to sweep this run's: {e}")
        left = []
    for x in left:
        log(f"deleting {x['name']}, left by this run")
        for meth in ("shutdown", "delete"):
            try:
                c.call(meth, {"device": x["udid"]}, 300)
            except CallError as e:
                if meth == "delete":
                    log(f"couldn't delete {x['name']}: {e}")
    c.close()


# --- report ----------------------------------------------------------------------------------------


def compare(rows: list[dict], baseline: dict) -> tuple[list[dict], list[dict]]:
    """Regressions (fail now; not a known failure) and lost coverage (passed, now skipped)."""
    base = baseline.get("results", {})
    regress, lost = [], []
    for r in rows:
        was = base.get(row_key(r))
        if r["result"] == "fail" and was != "fail":
            regress.append({**r, "baseline": was or "new"})
        elif r["result"] == "skip" and was == "pass":
            lost.append({**r, "baseline": was})
    return regress, lost


def updated_baseline(base: dict[str, str], rows: list[dict], full: bool) -> dict[str, str]:
    """The baseline after a run: a full run replaces it; a partial one (--smoke, --only, one
    platform or front) replaces the keys of the methods it ran on the fronts and platforms it ran,
    so a key no run produces any more doesn't stay excused."""
    new = {row_key(r): r["result"] for r in rows}
    if full:
        return new
    scope = {(r["front"], r["platform"], r["method"].split("#")[0].split(" (")[0]) for r in rows}

    def covered(k: str) -> bool:
        front, plat, method, _ = k.split("|")
        return (front, plat, method.split("#")[0].split(" (")[0]) in scope

    return {**{k: v for k, v in base.items() if not covered(k)}, **new}


def write_report(out: Path, meta: dict, rows: list[dict], regress: list[dict], lost: list[dict]) -> None:
    (out / "report.json").write_text(json.dumps({"meta": meta, "results": rows, "regressions": regress, "lost": lost}, indent=1) + "\n")
    count: dict[tuple, dict] = {}
    for r in rows:
        k = (r["front"], r["platform"], r["backend"])
        count.setdefault(k, {"pass": 0, "fail": 0, "skip": 0})[r["result"]] += 1
    md = [f"# simee end-to-end report ({meta['date']})", ""]
    md.append(f"{meta['simee_version']} built at `{meta['build_commit']}` (harness at `{meta['harness_commit']}`), {meta['host']}, mode {meta['mode']}, {meta['duration_s']} s.")
    for plat, d in meta.get("devices", {}).items():
        md.append(f"- {plat}: `{d['name']}` ({d.get('detail', '')}), booted in {d.get('boot_ms', '?')} ms")
    md += ["", "| Front | Platform | Backend | Pass | Fail | Skip |", "| --- | --- | --- | ---: | ---: | ---: |"]
    for (f, p, b), n in sorted(count.items()):
        md.append(f"| {f} | {p} | {b} | {n['pass']} | {n['fail']} | {n['skip']} |")
    md += ["", f"Regressions against the baseline: {len(regress)}. Lost coverage (passed before, skipped now): {len(lost)}.", ""]
    if regress:
        md += ["## Regressions", "", "| Front | Platform | Method | Backend | Baseline | Error |", "| --- | --- | --- | --- | --- | --- |"]
        md += [f"| {r['front']} | {r['platform']} | `{r['method']}` | {r['backend']} | {r['baseline']} | {esc(r['error'])} |" for r in regress]
        md.append("")
    md += ["## Every row", "", "| Front | Platform | Method | Backend | Result | ms | Error or note |", "| --- | --- | --- | --- | --- | ---: | --- |"]
    for r in sorted(rows, key=lambda r: (r["front"] != "api", r["front"], r["method"], r["platform"], r["backend"])):
        md.append(f"| {r['front']} | {r['platform']} | `{r['method']}` | {r['backend']} | {r['result']} | {r['duration_ms']} | {esc(r['error'])} |")
    (out / "report.md").write_text("\n".join(md) + "\n")


def esc(s: str) -> str:
    return re.sub(r"\s+", " ", (s or "").replace("|", "\\|"))[:240]


# --- main ------------------------------------------------------------------------------------------


def main() -> int:
    ap = argparse.ArgumentParser(prog="scripts/e2e-harness.sh", description=__doc__.split("\n\n")[0])
    ap.add_argument("--smoke", action="store_true", help="only the matrix's smoke set (about 6 minutes)")
    ap.add_argument("--platform", choices=("ios", "android", "both"), default="both")
    ap.add_argument("--fronts", default="api,cli,mcp,desktop", help="comma list of api, cli, mcp, desktop")
    ap.add_argument("--simee", help="the simee binary (default: target/release/simee, else simee on PATH)")
    ap.add_argument("--desktop", help="the desktop binary (default: next to simee, or simee.app beside it)")
    ap.add_argument("--out", help="report directory (default: target/e2e/<UTC time>)")
    ap.add_argument("--baseline", default=str(HERE / "baseline.json"))
    ap.add_argument("--update-baseline", action="store_true", help="write this run's results into the baseline")
    ap.add_argument("--no-compare", action="store_true", help="report only; never fail on regressions")
    ap.add_argument("--build-commit", help="the commit the simee under test was built from (default: this checkout's, when the simee is built in it)")
    ap.add_argument("--keep-devices", action="store_true", help="leave the devices for a look afterwards")
    ap.add_argument("--admission", choices=("wait", "refuse", "ignore"), default="wait", help="the host admission gate for boots (default wait: boot when the host has room); create and clone refuse, or ignore with ignore")
    ap.add_argument("--ios-device-type", default="iPhone 17")
    ap.add_argument("--ios-runtime", default=os.environ.get("SIMEE_E2E_IOS_RUNTIME", ""), help="runtime identifier or version (default: the newest)")
    ap.add_argument("--android-image", default=os.environ.get("SIMEE_E2E_ANDROID_IMAGE", "36"), help="system image or API level (default 36)")
    ap.add_argument("--ios-app", help="an .app to install (default: ondevice/out's Placeholder.app when built)")
    ap.add_argument("--android-apk", help="an .apk to install (default: ondevice/out's playground-app-debug.apk when built)")
    ap.add_argument("--only", help="regex of methods to run (api front)")
    ap.add_argument("--budget-min", type=float, default=0, help="stop calling methods after this many minutes (0: no limit)")
    args = ap.parse_args()

    simee = args.simee or next((str(p) for p in (ROOT / "target/release/simee", ROOT / "target/debug/simee") if p.exists()), None) or shutil.which("simee")
    if not simee or not Path(simee).exists():
        log("no simee binary: build one (cargo build --release -p simee) or pass --simee")
        return 2
    simee = str(Path(simee).resolve())
    desktop = args.desktop
    if not desktop:
        for cand in (Path(simee).parent / "simee-desktop", Path(simee).parent / "simee.app/Contents/MacOS/simee-desktop"):
            if cand.exists():
                desktop = str(cand)
                break
    plats = list(PLATFORMS) if args.platform == "both" else [args.platform]
    if host_platform.system() != "Darwin" and "ios" in plats:
        log("not macOS: iOS left out")
        plats.remove("ios")
    fronts = set(args.fronts.split(","))
    stamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    out = Path(args.out or ROOT / "target/e2e" / stamp).resolve()
    out.mkdir(parents=True, exist_ok=True)
    # Unique across runs and hosts' lanes: the date, the time and a random suffix (the sweep deletes
    # every device whose name starts with this run's).
    run_id = f"{stamp[2:8]}{stamp[9:15]}{secrets.token_hex(2)}"
    # A short private directory for the socket (sockaddr_un holds about 103 bytes on macOS).
    tmp = Path(tempfile.mkdtemp(prefix="simee-e2e-"))
    sock = str(tmp / "s.sock")
    envp = {**os.environ, "SIMEE_SOCKET": sock, "SIMEE_STATE_DIR": str(out / "state")}
    (out / "state").mkdir(exist_ok=True)
    (out / "files").mkdir(exist_ok=True)
    serve_log = open(out / "serve.log", "w")
    # Its own session: a terminal's Ctrl-C reaches only the harness, which still needs the server
    # to delete the devices.
    serve = subprocess.Popen([simee, "serve"], env=envp, stdout=serve_log, stderr=subprocess.STDOUT, start_new_session=True)
    log(f"simee serve pid {serve.pid}, socket {sock}, reports in {out}")
    results = Results()
    made: dict[str, dict] = {}
    t_start = time.monotonic()
    commit = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "--short", "HEAD"], capture_output=True, text=True).stdout.strip()
    version = subprocess.run([simee, "--version"], capture_output=True, text=True).stdout.strip()
    # The binary under test and the harness can come from different commits (--simee a release build).
    in_tree = bool(simee) and Path(simee).resolve().is_relative_to(ROOT.resolve())
    build = args.build_commit or (commit if in_tree else "unknown (a simee outside this checkout: --build-commit names it)")
    meta: dict = {"date": stamp, "build_commit": build, "harness_commit": commit, "simee_version": version, "host": f"{host_platform.machine()} {host_platform.system()} {host_platform.mac_ver()[0]}", "mode": "smoke" if args.smoke else "full", "platforms": plats, "fronts": sorted(fronts)}

    def on_signal(signum, _frame):
        raise KeyboardInterrupt(signum)

    signal.signal(signal.SIGTERM, on_signal)
    signal.signal(signal.SIGHUP, on_signal)
    code = 0
    stop = threading.Event()
    threads: list[threading.Thread] = []
    try:
        wait_socket(sock, 30)
        c = Client(sock)
        help_rows = c.call("help", {"full": True}, 30)
        help_by = {r["method"]: r for r in help_rows}
        meta["methods"] = len(help_rows)
        if not args.ios_runtime and "ios" in plats:
            # The newest runtime that runs the device type (a device-specific runtime may not).
            ids = {t.get("identifier") for t in c.call("device_types", {"platform": "ios"}, 60) if t.get("name") == args.ios_device_type}
            rts = [r for r in c.call("runtimes", {"platform": "ios"}, 60) if r.get("available") and r.get("name", "").startswith("iOS") and ids & set(r.get("supported_device_types", []))]
            if not rts:
                log("no iOS runtime: iOS left out")
                plats.remove("ios")
            else:
                best = max(rts, key=lambda r: [int(x) for x in re.findall(r"\d+", r["name"])])
                args.ios_runtime = best["identifier"]
        make_devices(c, plats, args, run_id, results, made)
        meta["devices"] = {p: {"name": d["name"], "boot_ms": d.get("boot_ms"), "detail": args.ios_runtime if p == "ios" else f"system image {args.android_image}"} for p, d in made.items()}
        # Each platform's substitutions.
        env_by_plat: dict[str, dict] = {}
        for plat, d in made.items():
            scr = c.call("screen", {"device": d["id"]}, 60)
            w, h = int(scr.get("width", 1000)), int(scr.get("height", 2000))
            files = out / "files" / plat
            files.mkdir(parents=True, exist_ok=True)
            (files / "push.txt").write_text("simee e2e\n")
            e = {
                "device": d["id"], "name": d["name"], "run": run_id, "out": str(out), "files": str(files),
                "w": w, "h": h, "cx": w // 2, "cy": h // 2, "x1": w // 2, "y1": h * 3 // 4, "y2": h // 4,
                "plat": plat, "_smoke": args.smoke, "admission": args.admission, "create_admission": create_admission(args.admission),
            }
            pem = throwaway_ca(files)
            if pem:
                e["ca_pem"] = pem
            if plat == "ios":
                e["app"] = "com.apple.Preferences"
                e["fixture"] = find_fixture(args.ios_app, "ondevice/out/ios/DerivedData/Build/Products/Debug-iphonesimulator/Placeholder.app", ROOT)
                e["fixture_id"] = "dev.simee.ondevice.placeholder"
            else:
                e["app"] = "com.android.settings"
                e["fixture"] = find_fixture(args.android_apk, "ondevice/out/android/playground-app-debug.apk", ROOT)
                e["fixture_id"] = "dev.jasonpearson.automobile.playground"
                try:
                    e["api"] = int(c.call("getprop", {"device": d["id"], "keys": ["ro.build.version.sdk"]}, 60)["properties"]["ro.build.version.sdk"])
                except (CallError, KeyError, TypeError, ValueError):
                    e["api"] = 36
            if not e["fixture"]:
                # Its id goes too: a row naming {fixture_id} (uninstall, prefs, db) would act on an
                # app that was never installed and fail instead of skipping.
                del e["fixture"], e["fixture_id"]
                log(f"{plat}: no fixture app: install, uninstall and the fixture's rows are skipped (scripts/ondevice-build.sh {plat})")
            env_by_plat[plat] = e
        c.close()
        entries = load_matrix(help_rows)
        if args.only:
            entries = [e for e in entries if re.search(args.only, e["method"])]
        cases = expand(entries, help_by, plats, args.smoke)
        deadline = time.monotonic() + (args.budget_min * 60 if args.budget_min else 1e9)
        if "api" in fronts:
            threads[:] = [threading.Thread(target=run_platform, args=(sock, p, cases, env_by_plat[p], results, deadline, stop)) for p in plats]
            for t in threads:
                t.start()
            for t in threads:
                t.join()
        live = {p: d["id"] for p, d in made.items()}
        # The fronts below need devices still running: boot again whatever teardown stopped.
        if fronts & {"cli", "mcp"}:
            c = Client(sock)
            for p, d in list(made.items()):
                try:
                    state = next((x.get("state") for x in c.call("devices", {"platform": p}, 120) if x.get("udid") == d["id"]), None)
                    if state is None:
                        live.pop(p)
                    elif state != "Booted":
                        boot_gate(args)
                        c.call("boot", {"device": d["id"], "admission": args.admission}, 900)
                except CallError as e:
                    log(f"{p}: couldn't boot for the CLI and MCP fronts: {e}")
                    live.pop(p, None)
            c.close()
        front_cases = [k for k in expand(entries, help_by, list(live), True)]
        # Each front starts from no UI reader running: one front's observe holds Android's
        # UiAutomation connection, which the next front's a11y_tree and stock observe need.
        if "cli" in fronts:
            stop_readers(sock, live)
            run_cli(simee, envp, live, results, out / "files", front_cases, env_by_plat)
        if "mcp" in fronts:
            stop_readers(sock, live)
            # simee mcp's --admission takes refuse or ignore (an agent asks to wait per call); its
            # smoke set boots nothing.
            run_mcp(simee, envp, help_rows, results, front_cases, env_by_plat, create_admission(args.admission))
        if "desktop" in fronts:
            run_desktop(desktop, envp, results, out / "files")
    except KeyboardInterrupt:
        log("interrupted: cleaning up")
        code = 130
    except (CallError, StopIteration, OSError) as e:
        log(f"setup failed: {e}")
        results.add("api", "host", "setup", None, "fail", 0, str(e))
        code = 2
    finally:
        if "android" in made:
            keep_avd_logs(made["android"]["name"], out / "files" / "android" / "emu-logs")
        # Cleanup runs to the end: a second Ctrl-C or a closed terminal doesn't cut it short (SIGTERM
        # still does, as the last resort).
        signal.signal(signal.SIGINT, signal.SIG_IGN)
        signal.signal(signal.SIGHUP, signal.SIG_IGN)
        signal.signal(signal.SIGTERM, signal.SIG_DFL)
        # The platform threads finish their current case before the devices go, so a clone they
        # are making can't outlive the sweep.
        stop.set()
        for t in threads:
            if t.is_alive():
                t.join()
        if not args.keep_devices:
            delete_devices(sock, made, run_names(run_id))
        serve.send_signal(signal.SIGINT)
        try:
            serve.wait(30)
        except subprocess.TimeoutExpired:
            serve.kill()
        serve_log.close()
        shutil.rmtree(tmp, ignore_errors=True)
    meta["duration_s"] = round(time.monotonic() - t_start)
    baseline = {}
    if Path(args.baseline).exists():
        baseline = json.loads(Path(args.baseline).read_text())
    regress, lost = compare(results.rows, baseline) if not args.no_compare else ([], [])
    write_report(out, meta, results.rows, regress, lost)
    n = {k: sum(1 for r in results.rows if r["result"] == k) for k in ("pass", "fail", "skip")}
    log(f"{n['pass']} pass, {n['fail']} fail, {n['skip']} skip; {len(regress)} regressions; report: {out / 'report.md'}")
    if args.update_baseline and code:
        log("baseline not written: the run didn't finish (setup error or interrupted)")
    elif args.update_baseline:
        base = updated_baseline(baseline.get("results", {}), results.rows, full=not (args.smoke or args.only or args.budget_min) and set(plats) == set(PLATFORMS) and fronts >= {"api", "cli", "mcp", "desktop"})
        Path(args.baseline).write_text(json.dumps({"updated": stamp, "build_commit": build, "harness_commit": commit, "results": dict(sorted(base.items()))}, indent=1) + "\n")
        log(f"baseline written: {args.baseline}")
    if code:
        return code
    return 1 if regress else 0


if __name__ == "__main__":
    sys.exit(main())
