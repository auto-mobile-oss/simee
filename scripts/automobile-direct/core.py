"""What scripts/automobile-direct.py's rows share: simee's socket, the gate log, the verdicts and
the page a device's browser reports its touches from. No device needed to import or test it."""

import json
import os
import socket
import subprocess
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PASS, FAIL, NO_METHOD, NOT_READ = "pass", "fail", "no method", "not read back"


class Fail(Exception):
    """The row's effect is missing or wrong."""


class NoMethod(Exception):
    """simee has no method for the row; the text names the issue."""


class NotRead(Exception):
    """The call answered, and nothing outside simee can say whether it did anything."""


class Row:
    def __init__(self, tool, method, check):
        self.tool, self.method, self.check = tool, method, check


class Rows:
    """The rows in the order they are declared: `@rows("AutoMobile's tool line", "simee's method")`."""

    def __init__(self):
        self.all = []

    def __call__(self, tool, method):
        def add(check):
            self.all.append(Row(tool, method, check))
            return check

        return add


def require(ok, why):
    if not ok:
        raise Fail(why)


def until(read, what, timeout=5.0, every=0.1):
    """Polls `read` until it answers something true, and returns that."""
    end = time.monotonic() + timeout
    while True:
        got = read()
        if got:
            return got
        if time.monotonic() >= end:
            raise Fail(f"read back: {what} not seen in {timeout:g} s")
        time.sleep(every)


def native_params(help_entry, platform, params):
    """`params` with `backend: native` where the method takes a backend on this platform. A method
    with one path takes none: there the gate is what shows that the path is simee's own."""
    paths = (help_entry.get("backends") or {}).get(platform)
    if paths is None:
        return params
    if paths.get("native") == "missing":
        raise Fail(f"{help_entry['method']} has no native path on {platform}")
    return {**params, "backend": "native"}


class Simee:
    """One connection to `simee serve`, and every call's native path."""

    def __init__(self, path, platform, device, deadline=60):
        self.platform, self.device = platform, device
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(deadline)
        self.sock.connect(path)
        self.lines = self.sock.makefile("rb")
        self.calls = 0
        self.help = {m["method"]: m for m in self._send("help", {"full": True})}

    def _send(self, method, params):
        self.calls += 1
        self.sock.sendall(json.dumps({"id": self.calls, "method": method, "params": params}).encode() + b"\n")
        line = self.lines.readline()
        if not line:
            raise Fail(f"{method}: simee serve closed the connection")
        answer = json.loads(line)
        if not answer.get("ok"):
            error = answer.get("error")
            raise Fail(f"{method}: {error.get('message') if isinstance(error, dict) else error}")
        return answer.get("result")

    def __call__(self, method, _device=True, **params):
        entry = self.help.get(method)
        if entry is None:
            raise NoMethod(method)
        if _device:
            params = {"device": self.device, **params}
        result = self._send(method, native_params(entry, self.platform, params))
        used = result.get("backend_used") if isinstance(result, dict) else None
        if used not in (None, "native"):
            raise Fail(f"{method} ran on {used}, not native: {result.get('fallback_reason')}")
        return result


def gate_calls(path, start=0):
    """The gate log's lines after the first `start`, as dicts."""
    if not path or not os.path.exists(path):
        return []
    with open(path, encoding="utf-8", errors="replace") as f:
        return [json.loads(line) for line in f.read().splitlines()[start:] if line.strip()]


def housekeeping(call):
    """Whether a call is `simee serve`'s own listing of the installed simulator runtimes, which it
    makes in the background for its storage figures: no row asked for it, and it names no device."""
    words = [a for a in call.get("argv", []) if not a.startswith("-")]
    return words[:2] == ["simctl", "runtime"] and "list" in words[2:4]


def escaped(calls):
    """The calls simee made to a stock tool for a row, named once each: `adb shell id`, `xcrun simctl spawn`."""
    names = []
    for c in calls:
        if housekeeping(c):
            continue
        words = [a for a in c.get("argv", []) if not a.startswith("-") and not a.startswith("emulator-")]
        name = " ".join([c.get("tool", "?"), *words[:2]])
        if name not in names:
            names.append(name)
    return names


def run_row(row, ctx, gate_log):
    """One row's (result, why, ms). A call that reached for a stock tool is a failure whatever it did."""
    before = len(gate_calls(gate_log))
    start = time.monotonic()
    result, why = PASS, ""
    try:
        why = row.check(ctx) or ""
    except NoMethod as e:
        result, why = NO_METHOD, str(e)
    except NotRead as e:
        result, why = NOT_READ, str(e)
    except (Fail, OSError, subprocess.SubprocessError, ValueError, KeyError, IndexError, TypeError, AttributeError) as e:
        result, why = FAIL, str(e) if isinstance(e, Fail) else f"{type(e).__name__}: {e}"
    ms = round((time.monotonic() - start) * 1000)
    tools = escaped(gate_calls(gate_log, before))
    if tools:
        why = "; ".join(filter(None, [f"simee ran {', '.join(tools)}", why if result != PASS else ""]))
        result = FAIL
    return result, " ".join(why.split()), ms


def run_tool(argv, timeout=30, check=True, binary=False):
    """The read-back side's own tool, outside the gate: the real adb, or simctl."""
    done = subprocess.run(argv, capture_output=True, timeout=timeout)
    if check and done.returncode != 0:
        raise Fail(f"read back: {' '.join(argv[:6])} exited {done.returncode}: {done.stderr.decode(errors='replace').strip()[:200]}")
    return done.stdout if binary else done.stdout.decode(errors="replace")


def shift(before, after, least=8):
    """How many rows up the picture moved between two lists of rows (bytes each): the offset most of
    the rows that occur once in both agree on; 0 when they agree on none or too few to say."""

    def once(rows):
        seen = {}
        for y, r in enumerate(rows):
            seen[r] = None if r in seen else y
        return {r: y for r, y in seen.items() if y is not None}

    old, new, votes = once(before), once(after), {}
    for r, y in old.items():
        if r in new:
            votes[y - new[r]] = votes.get(y - new[r], 0) + 1
    # Rows that stay put (bars, the edge of the screen) don't outvote a list that moved.
    votes.pop(0, None)
    best = max(votes.items(), key=lambda v: v[1], default=(0, 0))
    return best[0] if best[1] >= least else 0


def recording_segments(folder):
    """A running recording's video segments on disk."""
    return [f for f in os.listdir(os.path.join(folder, "video")) if f.endswith(".m4s")]


def recording_dir(started):
    """The directory `record_start` answered with."""
    folder = started.get("path") or started.get("dir")
    require(folder and os.path.isdir(folder), f"no recording directory in {sorted(started)}")
    return folder


def recording_plays(d):
    """ffprobe, which isn't simee, decodes the MP4 simee writes of the stopped recording (AutoMobile's answer is an MP4)."""
    whole = os.path.join(d.tmp, "recording.mp4")
    wrote = d.simee("recording_export", _device=False, id=d.recording_id, format="mp4", path=whole)
    probe = json.loads(run_tool(["ffprobe", "-v", "error", "-count_frames", "-show_streams", "-show_format", "-of", "json", whole]))
    video = probe["streams"][0]
    require(video["codec_name"] == "h264" and int(video["nb_read_frames"]) > 5, f"read back: ffprobe reads {video.get('nb_read_frames')} {video['codec_name']} frames")
    seconds = float(probe["format"]["duration"])
    require(abs(seconds - wrote["duration_ns"] / 1e9) < 0.1, f"read back: the MP4 runs {seconds} s, simee says {wrote['duration_ns'] / 1e9} s")


def drain_pcm(path):
    """(seconds, peak 0..1, strongest-tone estimate in Hz) of a WAV, read here and not by simee."""
    import array
    import wave

    with wave.open(path, "rb") as w:
        rate, channels, width, frames = w.getframerate(), w.getnchannels(), w.getsampwidth(), w.getnframes()
        data = w.readframes(frames)
    if width != 2:
        raise Fail(f"read back: {path} has {width * 8}-bit samples, not 16")
    left = array.array("h", data)[::channels]
    peak = max((abs(s) for s in left), default=0) / 32768
    loud = [i for i, s in enumerate(left) if abs(s) > 32768 * peak / 4] if peak else []
    hz = 0.0
    if loud:
        part = left[loud[0] : loud[-1] + 1]
        ups = sum(1 for a, b in zip(part, part[1:]) if a < 0 <= b)
        hz = ups * rate / max(len(part), 1)
    return frames / rate, peak, hz


# Fills the screen, reports every touch, turn, theme change and visit to the page's own server, and
# plays a 1 kHz tone from a tap on it (a browser starts sound only from a touch).
PAGE = """<!doctype html><meta name=viewport content="width=device-width,initial-scale=1,user-scalable=no">
<title>simee direct</title><style>html,body{margin:0;height:100%;touch-action:none;background:#fff;color:#000}
@media(prefers-color-scheme:dark){html,body{background:#000;color:#fff}}
#pad{position:absolute;inset:20% 0 0 0}input{font-size:24px;margin:5% 5%;width:80%}</style>
<input id=field aria-label=field autocomplete=off autocorrect=off><div id=pad></div><script>
const box=document.getElementById('field').getBoundingClientRect();
let q=[];const say=o=>{q.push(Object.assign({w:innerWidth,h:innerHeight,ratio:devicePixelRatio,vh:visualViewport?visualViewport.height:innerHeight,
dark:matchMedia('(prefers-color-scheme: dark)').matches,field:[box.x+box.width/2,box.y+box.height/2]},o))};
let busy=false;setInterval(()=>{if(busy||!q.length)return;busy=true;const b=q;q=[];
fetch('/say',{method:'POST',body:JSON.stringify(b)}).finally(()=>busy=false)},60);
const pad=document.getElementById('pad');for(const t of['touchstart','touchmove','touchend'])
pad.addEventListener(t,e=>{e.preventDefault();say({on:t,touches:[...e.touches].map(p=>[p.clientX,p.clientY])});
if(t=='touchend'&&location.hash=='#tone'){const a=new(window.AudioContext||webkitAudioContext)(),o=a.createOscillator();
o.frequency.value=1000;o.connect(a.destination);a.resume();o.start();o.stop(a.currentTime+3)}},{passive:false});
addEventListener('resize',()=>say({on:'resize'}));visualViewport&&visualViewport.addEventListener('resize',()=>say({on:'resize'}));
matchMedia('(prefers-color-scheme: dark)').addEventListener('change',()=>say({on:'theme'}));
if(location.hash=='#where')navigator.geolocation.watchPosition(p=>say({on:'where',at:[p.coords.latitude,p.coords.longitude]}),
e=>say({on:'where',error:e.message}));
document.getElementById('field').addEventListener('input',e=>say({on:'input',value:e.target.value}));
document.getElementById('field').addEventListener('focus',e=>say({on:'focus'}));
say({on:'load',href:location.href})</script>"""


class Page:
    """The page's server on the host's loopback, which a simulator shares and an emulator reaches at
    10.0.2.2: what the device's browser saw is read here, not through simee."""

    def __init__(self):
        page, self.events, self.gets, self.opened, self.lock = self, [], [], 0, threading.Lock()

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                with page.lock:
                    page.gets.append(self.path)
                body, kind = (bytes(int(self.path[7:])), "application/octet-stream") if self.path.startswith("/bytes/") else (PAGE.encode(), "text/html")
                self.send_response(200)
                self.send_header("Content-Type", kind)
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_POST(self):
                got = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                with page.lock:
                    page.events += got
                self.send_response(204)
                self.end_headers()

            def log_message(self, *_):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.port = self.server.server_address[1]
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def mark(self):
        with self.lock:
            return len(self.events)

    def since(self, mark, on=None):
        with self.lock:
            return [e for e in self.events[mark:] if on is None or e.get("on") in on]

    def visited(self, path):
        with self.lock:
            return path in self.gets

    def fresh(self):
        """A path no browser has loaded, so that opening it always loads the page."""
        self.opened += 1
        return f"/page/{self.opened}"

    def field_at(self, touch, x, y, per_point):
        """Where the page's field is on the screen, from where `touch`, a tap at screen (x, y), landed
        in the page; `per_point` is how many screen pixels one of the page's is."""
        (tx, ty), (fx, fy) = touch["touches"][0], touch["field"]
        return round(x + (fx - tx) * per_point), round(y + (fy - ty) * per_point)

    def close(self):
        self.server.shutdown()


def markdown(rows):
    """The results as the table docs/automobile-tool-matrix.md holds."""
    out = ["| Tool | Result | simee method | Why, when it isn't a pass |", "| --- | --- | --- | --- |"]
    out += [f"| `{tool}` | {result} | {method} | {why.replace('|', chr(92) + '|') if result != PASS else ''} |" for tool, method, result, _, why in rows]
    return "\n".join(out)


def totals(rows):
    count = {r: sum(1 for x in rows if x[2] == r) for r in (PASS, FAIL, NO_METHOD, NOT_READ)}
    return f"{count[PASS]} of {len(rows)} pass, {count[FAIL]} fail, {count[NO_METHOD]} no method, {count[NOT_READ]} not read back"
