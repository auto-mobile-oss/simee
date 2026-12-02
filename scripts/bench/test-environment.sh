#!/usr/bin/env bash
# Test for environment.sh and environment.py (#1384) with a fake desktop (no GPU, no build): the
# arms it runs (off once, each environment at each quality, per device count), the settings and
# device count it hands the desktop, the measures it reads from the frame log (warm-up frames left
# out, GPU time over budget, governor steps), the logs it keeps, and the options it refuses.
#
#   scripts/bench/test-environment.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
command -v python3 >/dev/null 2>&1 || {
  echo "skipped: needs python3"
  exit 0
}
work=$(mktemp -d "${TMPDIR:-/tmp}/test-environment.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
yes_if() { if "$@"; then echo ok; else echo no; fi; }

# The fake desktop: lists two environments, records what it was asked, and writes a frame log
# whose GPU time is the quality's cost times the phones (low 4, medium 8, high 12, off 2 ms), the
# first two frames 100 ms (the warm-up), with a step from high to medium when the quality is the
# governor's.
fake="$work/simee-desktop"
cat >"$fake" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = --list-environments ]; then printf 'daylight\nsunlight\n'; exit 0; fi
echo "$SIMEE_ENVIRONMENT|$SIMEE_BENCH_DEVICES|$*" >>"$FAKE_CALLS"
case $SIMEE_ENVIRONMENT in *fail*) exit 1 ;; *) ;; esac
case $SIMEE_ENVIRONMENT in
  off) q=off ms=2 ;;
  *low*) q=low ms=4 ;;
  *medium*) q=medium ms=8 ;;
  *high*) q=high ms=12 ;;
  *) q=high ms=12 ;;
esac
pinned=true
case $SIMEE_ENVIRONMENT in off | *quality*) ;; *) pinned=false ;; esac
{
  echo '{"frame":0,"adapter":"Fake GPU","backend":"metal","device_type":"IntegratedGpu","driver":"","timestamps":true}'
  for i in 0 1 2 3 4 5 6 7 8 9; do
    g=$((ms * SIMEE_BENCH_DEVICES))
    [ "$i" -ge 2 ] || g=100
    echo "{\"frame\":$i,\"interval_ms\":16.7,\"cpu_ms\":0.5,\"gpu_ms\":$g,\"render_ms\":$g,\"quality\":\"$q\",\"pinned\":$pinned}"
  done
  [ "$pinned" = true ] || echo '{"frame":9,"step":{"from":"high","to":"medium","render_ms":24.0}}'
} >>"$SIMEE_FRAME_LOG"
EOF
chmod +x "$fake"
export FAKE_CALLS="$work/calls"

run() { # options...; sets rc, out (stdout) and err
  : >"$FAKE_CALLS"
  out=$("$here/environment.sh" --no-quiet-gate --bin "$fake" --out "$work/out" --frames 10 --warmup 2 "$@" 2>"$work/err")
  rc=$?
}
result() { find "$work/out" -name 'environment-*.json' ! -name '*.host.json' | sort | tail -1; }
measure() { # arm, metric: the median of the arm's measure in the last result
  python3 -I -c '
import json, sys
j = json.load(open(sys.argv[1]))
print("%g" % j["spread"][sys.argv[2]][sys.argv[3]]["p50"])
' "$(result)" "$1" "$2"
}

run --rounds 1 --qualities "low high auto" --devices "1 4"
check "a run exits 0" "$(yes_if [ "$rc" = 0 ])"
check "the environments come from the desktop, off first: 1 + 2 x 3 arms for each of 2 device counts" \
  "$(yes_if [ "$(wc -l <"$FAKE_CALLS" | tr -d ' ')" = 14 ])"
check "off runs once per device count" "$(yes_if [ "$(grep -c '^off|' "$FAKE_CALLS")" = 2 ])"
check "a pinned quality is the settings' quality" "$(yes_if grep -q '^{"name": "daylight", "quality": "low"}|1|' "$FAKE_CALLS")"
check "auto leaves the quality to the governor" "$(yes_if grep -q '^{"name": "sunlight"}|4|' "$FAKE_CALLS")"
check "the scene and frame count reach the desktop" "$(yes_if grep -q '|--snap .* --scene environment-bench --frames 10' "$FAKE_CALLS")"
check "a result is written" "$(yes_if [ -n "$(result)" ])"
check "GPU time p50, the warm-up left out (low, 1 phone: 4 ms)" "$(yes_if [ "$(measure 'daylight low, 1 device' 'GPU time p50, ms')" = 4 ])"
check "GPU time grows with the phones (high, 4: 48 ms)" "$(yes_if [ "$(measure 'daylight high, 4 devices' 'GPU time p50, ms')" = 48 ])"
check "the off arm is the baseline (2 ms)" "$(yes_if [ "$(measure 'off, 1 device' 'GPU time p50, ms')" = 2 ])"
check "frames over budget (high, 4 phones: all)" "$(yes_if [ "$(measure 'daylight high, 4 devices' 'GPU time over 16.7 ms, % of frames')" = 100 ])"
check "the governor's steps are counted for auto" "$(yes_if [ "$(measure 'daylight auto, 1 device' 'governor steps')" = 1 ])"
check "and a pinned quality takes none" "$(yes_if [ "$(measure 'daylight high, 1 device' 'governor steps')" = 0 ])"
check "the steps are printed" "$(yes_if grep -q 'frame 9: high -> medium (frame cost 24.0 ms)' "$work/err")"
check "the adapter is in the note" "$(yes_if grep -q 'Drawn by Fake GPU (metal' <<<"$out")"
logs=$(find "$work/out" -type d -name 'environment-logs-*' | head -1)
check "the frame logs are kept, one per run" "$(yes_if [ "$(find "$logs" -name '*.jsonl' | wc -l | tr -d ' ')" = 14 ])"
check "environment.py steps reads a kept log" \
  "$(yes_if grep -q 'high -> medium' <<<"$(python3 -I "$here/environment.py" steps "$logs/round-1-daylight-auto-1.jsonl")")"
check "a run without --no-quiet-gate is the only publishable kind" "$(yes_if grep -q 'NOT PUBLISHABLE' <<<"$out")"

run --rounds 1 --environments "fail" --qualities low
check "a failed desktop run is a failure sample, not a crash" "$(yes_if [ "$rc" = 0 ] && [ "$(measure 'fail low, 1 device' failures)" = 1 ])"

run --qualities "low ultra"
check "an unknown quality is refused" "$(yes_if [ "$rc" = 2 ] && grep -q 'ultra' "$work/err")"
run --devices "1 16"
check "more than 9 devices is refused" "$(yes_if [ "$rc" = 2 ])"
run --frames 2 --warmup 5
check "fewer frames than the warm-up is refused" "$(yes_if [ "$rc" = 2 ])"
check "a refused run never starts the desktop" "$(yes_if [ ! -s "$FAKE_CALLS" ])"

# environment.py on its own: interpolated percentiles, null GPU samples skipped, a reset listed.
printf '%s\n' '{"frame":0,"cpu_ms":1,"gpu_ms":null,"interval_ms":null,"quality":"low"}' \
  '{"frame":1,"cpu_ms":2,"gpu_ms":10,"interval_ms":16,"quality":"low"}' \
  '{"frame":2,"cpu_ms":3,"gpu_ms":20,"interval_ms":18,"quality":"low"}' \
  '{"frame":3,"reset":true}' >"$work/log.jsonl"
summary=$(python3 -I "$here/environment.py" summary "$work/log.jsonl")
check "GPU p50 between two samples" "$(yes_if grep -qx $'GPU time p50, ms\t15.0' <<<"$summary")"
check "two GPU samples counted, the null one not" "$(yes_if grep -qx $'GPU samples\t2' <<<"$summary")"
check "the quality at the end" "$(yes_if grep -qx $'quality at the end (0 low, 2 high)\t0' <<<"$summary")"
check "a reset is listed with the steps" "$(yes_if grep -q 'frame 3: reset' <<<"$(python3 -I "$here/environment.py" steps "$work/log.jsonl")")"
echo '{"frame":0,' >"$work/bad.jsonl"
python3 -I "$here/environment.py" summary "$work/bad.jsonl" >/dev/null 2>"$work/bad.err"
check "a broken line names the file and line" "$(yes_if grep -q 'bad.jsonl:1' "$work/bad.err")"

[ "$fails" = 0 ] && echo "all passed" || echo "$fails failed"
[ "$fails" = 0 ]
