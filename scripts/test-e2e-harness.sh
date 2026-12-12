#!/usr/bin/env bash
# scripts/e2e/harness.py's pure logic, no device or simee needed: help's params strings, `{var}`
# substitution, result paths with filters, a case's plan (backends help marks missing, skips),
# the regression compare, and matrix.json itself (it parses; every entry is well formed).
set -euo pipefail
command -v python3 >/dev/null 2>&1 || {
  echo "test-e2e-harness: skipped: python3 not installed"
  exit 0
}
here="$(cd "$(dirname "$0")" && pwd)"
python3 -I - "$here/e2e" <<'EOF'
import json, sys
sys.path.insert(0, sys.argv[1])
import harness as h

def eq(got, want, what):
    if got != want:
        sys.exit(f"test-e2e-harness: {what}: got {got!r}, want {want!r}")

# help's params strings
eq(h.split_top("a, b?(x|y), c{d, e}, f"), ["a", "b?(x|y)", "c{d, e}", "f"], "split_top")
eq(h.required_params("device, pid | bundle_id, signal?; iOS: set?; Android: force", "android"), ["device", "force"], "required android")
eq(h.required_params("device, pid | bundle_id, signal?; iOS: set?; Android: force", "ios"), ["device"], "required ios")

# substitution: a whole-string placeholder keeps its type; a missing one is a KeyError
env = {"device": "emulator-5554", "cx": 360, "files": "/tmp/f"}
eq(h.subst({"x": "{cx}", "p": "{files}/a.txt", "l": ["{device}"]}, env), {"x": 360, "p": "/tmp/f/a.txt", "l": ["emulator-5554"]}, "subst")
try:
    h.subst("{nope}", env)
    sys.exit("test-e2e-harness: subst of a missing variable didn't raise")
except KeyError:
    pass

# result paths, with a list filter and a depth-first search
frame = {"windows": [
    {"kind": "system", "id": 1, "root": {"key": "s", "actions": ["click"]}},
    {"kind": "app", "id": 7, "root": {"key": "r", "actions": [], "children": [
        {"key": "a", "actions": ["select"], "children": [{"key": "b", "actions": ["scroll_forward"]}]},
        {"key": "c", "actions": ["scroll_forward"]}]}}]}
eq(h.dig(frame, "windows.1.id"), 7, "dig index")
eq(h.dig(frame, "windows[kind=app].id"), 7, "dig filter")
eq(h.dig(frame, "windows[kind=app].root.**[actions~scroll_forward].key"), "b", "dig depth first")
for bad in ("windows[kind=tv].id", "windows.5", "windows[kind=app].root.**[actions~dismiss].key"):
    try:
        h.dig(frame, bad)
        sys.exit(f"test-e2e-harness: dig {bad} didn't raise")
    except (KeyError, IndexError):
        pass

# a case's plan: help's missing backend skips; a variable a before call saves counts as given
row = {"method": "act", "params": "device, window, key, action", "platforms": ["android", "ios"],
       "backends": {"android": {"native": "all", "stock": "all"}, "ios": {"native": "all", "stock": "missing"}}}
entry = {"method": "act", "params": {"device": "{device}", "window": "{win}"},
         "before": [{"method": "observe", "save": {"win": "windows.0.id"}}]}
why, _ = h.plan(h.Case(entry, "ios", "stock", row), env)
eq(why, "help: no stock path on ios yet", "plan missing backend")
why, _ = h.plan(h.Case(entry, "android", "native", row), env)
eq(why, "needs win, which an earlier call didn't give", "plan missing variable")
c = h.Case(entry, "android", "native", row)
why, p = h.plan(c, env, before_saves={"win"})
eq((why, p.get("backend")), (None, "native"), "plan with a before save")
eq([x.backend for x in h.expand([entry], {"act": row}, ["android", "ios"], False)], ["native", "stock", "native", "stock"], "expand")

# the compare: a new failure and a known one, a pass lost to a skip
rows = [{"front": "api", "platform": "ios", "method": "kill", "backend": "-", "result": "fail"},
        {"front": "api", "platform": "ios", "method": "app_info", "backend": "native", "result": "fail"},
        {"front": "api", "platform": "android", "method": "tap", "backend": "-", "result": "skip"}]
base = {"results": {"api|ios|kill|-": "pass", "api|ios|app_info|native": "fail", "api|android|tap|-": "pass"}}
regress, lost = h.compare(rows, base)
eq([r["method"] for r in regress], ["kill"], "compare regressions")
eq([r["method"] for r in lost], ["tap"], "compare lost")

# the baseline: a full run replaces it; a partial run replaces only the methods it ran
old = {"api|ios|kill|-": "fail", "api|ios|gone|-": "fail", "api|android|tap|-": "pass", "mcp|ios|kill|native": "pass"}
run = [{"front": "api", "platform": "ios", "method": "kill", "backend": "-", "result": "pass"}]
eq(h.updated_baseline(old, run, full=True), {"api|ios|kill|-": "pass"}, "baseline full")
eq(h.updated_baseline(old, run, full=False), {"api|ios|gone|-": "fail", "api|android|tap|-": "pass", "mcp|ios|kill|native": "pass", "api|ios|kill|-": "pass"}, "baseline partial")

# an unnamed method runs only when it names a device; one that doesn't may act on the whole host
host_row = {"method": "prune_all", "params": "older_than?", "platforms": ["ios"]}
why, _ = h.plan(h.Case({"method": "prune_all", "auto": True}, "ios", None, host_row), env)
eq(why.startswith("no fixture"), True, "auto without a device")
dev_row = {"method": "screen", "params": "device", "platforms": ["ios"]}
eq(h.plan(h.Case({"method": "screen", "auto": True}, "ios", None, dev_row), env), (None, {"device": "emulator-5554"}), "auto with a device")

# matrix.json: parses, and every entry names a method and a known phase
m = json.loads((h.HERE / "matrix.json").read_text())
for e in m["entries"]:
    if "method" not in e or e.get("phase", "act") not in h.PHASES:
        sys.exit(f"test-e2e-harness: matrix entry {e}: no method, or an unknown phase")
print(f"test-e2e-harness: ok ({len(m['entries'])} matrix entries)")
EOF
