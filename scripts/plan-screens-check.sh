#!/usr/bin/env bash
# plan-screens-check.sh SIMEE DEVICE android|ios [TEMPLATE]: a recording as a regression test on a device (#5476).
# Stamps one small app twice, the second build with one text of its second screen changed. Records it, plays it back
# RUNS (10) times on the first build, then on the second, which has to fail at the changed step with exit code 4.
# TEMPLATE is prototype-stamp's --template. The app is uninstalled at the end; the device stays up.
set -euo pipefail

simee=$1 device=$2 platform=$3 template=${4:-}
runs=${RUNS:-10}
work=$(mktemp -d "${TMPDIR:-/tmp}/plan-screens.XXXXXX")
export SIMEE_STATE_DIR=$work/state
mkdir -p "$SIMEE_STATE_DIR"
server=
app=
# shellcheck disable=SC2329 # called by the trap
clean() {
  [ -z "$app" ] || "$simee" uninstall "$device" "$app" > /dev/null 2>&1 || true
  if [ -n "$server" ]; then
    kill -TERM "$server" 2> /dev/null || true
    wait "$server" 2> /dev/null || true
  fi
  if [ "${KEEP:-}" = 1 ]; then echo "kept $work"; else rm -rf "$work"; fi
}
trap clean EXIT

# spec TEXT: two screens, a counter that ticks on the first, TEXT on the second.
spec() {
  cat << JSON
{"id": "plan-screens-check", "window": {"placement": {"type": "fullscreen"}}, "state": {"open": false, "runs": 0},
 "root": {"type": "column", "style": {"padding": {"top": 80, "start": 24}}, "children": [
   {"type": "text", "id": "title", "text": "Orders"},
   {"type": "button", "id": "details", "label": "Show details", "onTap": [{"type": "setState", "key": "open", "value": true}]},
   {"type": "text", "id": "total", "text": "$1", "visibleWhen": {"key": "open", "equals": true}}]}}
JSON
}
stamp() { # NAME TEXT
  spec "$2" > "$work/$1.json"
  local out=$work/$1.apk extra=()
  if [ "$platform" = ios ]; then out=$work/$1.app extra=(--platform ios); fi
  if [ -n "$template" ]; then extra+=(--template "$template"); fi
  "$simee" prototype-stamp "$work/$1.json" -o "$out" --label "Plan screens" ${extra[@]+"${extra[@]}"} --in-process > "$work/$1.out"
  echo "$out"
}
old=$(stamp old 'Total: 12.00')
new=$(stamp new 'Total: 13.00')
app=$(python3 -I -c 'import json, sys; d = json.load(open(sys.argv[1])); print(d.get("package") or d.get("bundle_id"))' "$work/old.out")

"$simee" serve > "$work/serve.log" 2>&1 &
server=$!
for _ in $(seq 50); do
  [ ! -S "$SIMEE_STATE_DIR/simee.sock" ] || break
  sleep 0.2
done
export SIMEE_REQUIRE_SERVER=1

"$simee" install "$device" "$old"
"$simee" record-calls "$device" begin --name orders --screens "$work/orders.screens" > /dev/null
"$simee" launch "$device" "$app"
"$simee" tap "$device" --on "Show details"
"$simee" record-calls "$device" end -o "$work/orders.yaml"
cat "$work/orders.yaml"

for i in $(seq "$runs"); do
  "$simee" plan-run "$device" "$work/orders.yaml" --screens "$work/orders.screens" > "$work/run.json"
  python3 -I -c 'import json, sys; d = json.load(open(sys.argv[1])); assert d["screens"]["compared"] == 2, d["screens"]; print("playback", sys.argv[2], d["status"], d["duration_ms"], "ms")' "$work/run.json" "$i"
done

"$simee" install "$device" "$new"
rc=0
"$simee" plan-run "$device" "$work/orders.yaml" --screens "$work/orders.screens" > "$work/changed.json" 2> "$work/changed.err" || rc=$?
cat "$work/changed.err"
[ "$rc" = 4 ] || {
  echo "the changed build ended with $rc, not 4"; exit 1
}
python3 -I - "$work/changed.json" << 'PY'
import json, os, sys
d = json.load(open(sys.argv[1]))
step = d["steps"][-1]
how = step["divergence"]
assert step["tool"] == "tapOn", step["tool"]
assert "12.00" in d["error"] and "13.00" in d["error"], d["error"]
for key in ("expected_screenshot", "found_screenshot"):
    assert os.path.getsize(how[key]) > 0, key
print("the changed build failed at step", d["diverged_step"], "with both pictures")
PY
