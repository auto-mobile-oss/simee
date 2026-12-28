#!/usr/bin/env bash
# The time to turn a prototype's spec into a signed Android app (`prototype_stamp`, #4050).
#
#   scripts/bench/prototype-stamp.sh --template APK [--map-template APK] [--simee BIN]
#                                    [--runs N] [--rounds N] [--quick] [--out DIR] [--no-quiet-gate]
#
# Each round, for each template (`base`, and `map` when given), hyperfine (-N, 3 warm-ups) times
# --runs (20) runs of `simee call prototype_stamp`, forwarded to this run's own `simee serve`: one
# process, the socket, the spec's checks, the app written with its icon, signed and saved over the
# last one. The spec is a small screen (a map with `map`), and names no assets. `simee call help`
# is the floor: the same process and socket with no app made. No device is used. The signing key is
# made before the first run, in a temporary HOME that is removed on exit. Needs hyperfine.
# --quick: one round, 5 runs. Reproduces docs/benchmarks.md "Prototypes: stamping an app".
set -uo pipefail
. "$(dirname "$0")/lib.sh"
runs=20
base=""
map=""
while [ $# -gt 0 ]; do
  case $1 in
    --simee)
      BENCH_SIMEE=$2
      shift 2
      ;;
    --template)
      base=$2
      shift 2
      ;;
    --map-template)
      map=$2
      shift 2
      ;;
    --runs)
      runs=$2
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
[ "$BENCH_QUICK" = 1 ] && runs=5
command -v hyperfine >/dev/null || bench_skip "no hyperfine (cargo install hyperfine, or apt-get install hyperfine)"
[ -n "$base" ] || bench_skip "no --template: build one with scripts/ondevice-build.sh android:prototype-app-shell"
for apk in "$base" ${map:+"$map"}; do
  case $apk in /*) ;; *) bench_die "$apk: a template is an absolute path" ;; esac
  [ -f "$apk" ] || bench_die "no template at $apk"
done
bench_start prototype-stamp
simee_ready
sock_dir
export HOME="$SOCK_DIR/home" SIMEE_SOCKET="$SOCK_DIR/s.sock" SIMEE_REQUIRE_SERVER=1
unset SIMEE_IN_PROCESS SIMEE_AUTOSTART SIMEE_VERBOSE SIMEE_STATE_DIR
mkdir -p "$HOME"
serve_start "$BENCH_SIMEE" "$SIMEE_SOCKET"

# params NAME TEMPLATE ROOT REQUIRES: writes the call's parameters to $BENCH_WORK/NAME.params.
params() {
  python3 -I -c '
import json, sys
name, template, root, requires, out = sys.argv[1:]
spec = {"id": "bench-" + name, "root": json.loads(root), "window": {"placement": {"type": "fullscreen"}}}
if requires:
    spec["requires"] = json.loads(requires)
print(json.dumps({"spec": spec, "template": template, "path": f"{out}/{name}.apk", "overwrite": True}, separators=(",", ":")))
' "$1" "$2" "$3" "$4" "$BENCH_WORK" >"$BENCH_WORK/$1.params"
}
median_ms() { python3 -I -c 'import json, sys; print(f"{json.load(open(sys.argv[1]))["results"][0]["median"] * 1000:.1f}")' "$BENCH_WORK/$1.json"; }
# time_one NAME ARGS...: hyperfine over `simee call ARGS`, its median.
time_one() {
  local name=$1 cmd
  shift
  cmd=$(python3 -I -c 'import shlex, sys; print(shlex.join(sys.argv[1:]))' "$BENCH_SIMEE" call "$@")
  hyperfine -N -w 3 -r "$runs" --export-json "$BENCH_WORK/$name.json" "$cmd" >"$BENCH_WORK/$name.log" 2>&1 || {
    cat "$BENCH_WORK/$name.log" >&2
    echo failed
    return
  }
  median_ms "$name"
}
arms=(base)
params base "$base" '{"type":"column","children":[{"type":"text","text":"Hello"},{"type":"button","label":"Go"}]}' ''
if [ -n "$map" ]; then
  arms+=(map)
  params map "$map" '{"type":"map","camera":{"lat":1,"lng":2,"zoom":3}}' '{"platform":["map"]}'
fi
for arm in "${arms[@]}"; do
  "$BENCH_SIMEE" call prototype_stamp "$(cat "$BENCH_WORK/$arm.params")" >"$BENCH_WORK/$arm.out" 2>&1 || bench_die "$arm: $(tail -c 600 "$BENCH_WORK/$arm.out")"
  template=$base
  [ "$arm" = map ] && template=$map
  bench_log "$arm: template $(wc -c <"$template") bytes, app $(wc -c <"$BENCH_WORK/$arm.apk") bytes"
done
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  bench_sample floor "simee call, median ms" "$(time_one help help)"
  for arm in "${arms[@]}"; do
      bench_sample "$arm" "prototype_stamp, median ms" "$(time_one "$arm" prototype_stamp "$(cat "$BENCH_WORK/$arm.params")")"
  done
done
bench_finish "base,map,floor" "hyperfine -N, $runs runs after 3 warm-ups per command per round, through simee serve; the app is written over the last one."
