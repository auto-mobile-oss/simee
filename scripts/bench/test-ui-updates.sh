#!/usr/bin/env bash
# Tests for ui-updates-ios.sh, ui-updates-android.sh and ui-updates-call.py with no device: the
# scripts' --dry-run plans and option checks, and the call helper against a fake `simee serve`
# socket (a result with a kept trace file, a null field, an API error).
#
#   scripts/bench/test-ui-updates.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d /tmp/test-uiupd.XXXXXX)
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
has() { grep -qF -- "$1" <<<"$2" && echo ok; }

for s in ios android; do
  out=$("$here/ui-updates-$s.sh" --dry-run --quick 2>&1)
  rc=$?
  check "$s: --dry-run exits 0" "$([ "$rc" = 0 ] && echo ok)"
  check "$s: the plan names the windows and the check command" "$(has 'summarize.py check' "$out")"
  check "$s: --quick is 1 round and an 8 s window" "$(has '8 s measured' "$out")"
  out=$("$here/ui-updates-$s.sh" --dry-run --window x 2>&1)
  rc=$?
  check "$s: a non-numeric --window is refused (status 2)" "$([ "$rc" = 2 ] && echo ok)"
  out=$("$here/ui-updates-$s.sh" --dry-run --window 0 2>&1)
  rc=$?
  check "$s: --window 0 is refused (status 2)" "$([ "$rc" = 2 ] && echo ok)"
  out=$("$here/ui-updates-$s.sh" --dry-run --no-quiet-gate 2>&1)
  check "$s: --no-quiet-gate says the run is not publishable" "$(has 'not publishable' "$out")"
done
out=$("$here/ui-updates-android.sh" --dry-run --port 5554 2>&1)
rc=$?
check "android: a protected port is refused (status 2)" "$([ "$rc" = 2 ] && echo ok)"
out=$("$here/ui-updates-android.sh" --dry-run --window 121 2>&1)
rc=$?
check "android: a window past the trace source's 120 s is refused" "$([ "$rc" = 2 ] && echo ok)"

# The call helper against a fake server: answers one request per connection.
printf 'x%.0s' $(seq 1 2000) >"$work/t.ag-trace"
cat >"$work/fake.py" <<'PY'
import json, socket, sys
path, trace = sys.argv[1:]
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(path)
srv.listen(4)
for i in range(3):
    c, _ = srv.accept()
    f = c.makefile("rwb")
    req = json.loads(f.readline())
    p = req["params"]
    if i == 0:
        res = {"duration_ms": 2000, "passes": 7, "updates": 31, "skips": None, "update_ms": 1.5, "frames": None,
               "trace_file": trace if p.get("keep_trace") else None}
        out = {"id": 1, "ok": True, "result": res}
    elif i == 1:
        out = {"id": 1, "ok": True, "result": {"duration_ms": 1, "passes": 0, "updates": 0}}
    else:
        out = {"id": 1, "ok": False, "error": "no SwiftUI"}
    f.write(json.dumps(out).encode() + b"\n")
    f.flush()
    c.close()
PY
python3 -I "$work/fake.py" "$work/s.sock" "$work/t.ag-trace" &
srv=$!
for _ in $(seq 1 50); do
  [ -S "$work/s.sock" ] && break
  sleep 0.1
done
line=$(python3 -I "$here/ui-updates-call.py" "$work/s.sock" dev app trace 2 --keep-trace 2>&1)
check "the helper prints the result's fields" "$(has 'passes=7 updates=31 skips= update_ms=1.5 frames= trace_bytes=2000' "$line")"
check "a null field is empty, never 0" "$(has 'skips= ' "$line")"
wall=$(sed -n 's/.*call_extra_ms=\(-\{0,1\}[0-9]*\).*/\1/p' <<<"$line")
check "call_extra_ms is the wall time less the window (here negative: the fake answers at once)" "$([ -n "$wall" ] && [ "$wall" -lt 0 ] && echo ok)"
line=$(python3 -I "$here/ui-updates-call.py" "$work/s.sock" dev app inspector 1 2>&1)
check "no trace file without --keep-trace: empty trace_bytes" "$(has 'trace_bytes=' "$line")"
line=$(python3 -I "$here/ui-updates-call.py" "$work/s.sock" dev app trace 1 2>&1)
rc=$?
check "an API error exits 1 and says why" "$([ "$rc" = 1 ] && has 'no SwiftUI' "$line")"
wait "$srv" 2>/dev/null
[ "$fails" = 0 ] && echo "all passed" || echo "$fails failed"
exit $((fails > 0))
