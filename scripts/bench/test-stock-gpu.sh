#!/usr/bin/env bash
# Tests for the arms that compare emu with the SDK emulator (#5426), with a fake SDK and a fake emu,
# no device: `stock` starts the SDK emulator with no -gpu, `stock-gpu` with -gpu host; each boots an
# AVD of its own; the result names the renderer each arm's log says it ran; a stock-gpu boot that
# drew on the CPU is refused; and a run stops before a round its deadline leaves no time for.
#
#   scripts/bench/test-stock-gpu.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-stock-gpu.XXXXXX")
# android-bench.sh writes bench/bench-<round>-<phase>-<arm>-<pid>.*: this test's are the ones it names.
cleanup() {
  local p
  for p in "$work"/pid-*; do [ -f "$p" ] && kill "$(cat "$p")" 2>/dev/null; done
  [ -f "$work/labels" ] && while read -r p; do rm -f "$repo/bench/$p.log" "$repo/bench/$p.result"; done <"$work/labels"
  rm -rf "$work"
}
trap cleanup EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if [ "$1" = "$2" ]; then echo ok; else echo "     got: $2" >&2; fi; }
has() { if grep -qF -- "$1" "$2"; then echo ok; fi; }
hasnt() { if ! grep -qF -- "$1" "$2"; then echo ok; fi; }

# --- Reading a log ---

. "$here/renderer-log.sh"
soft='INFO         | emuglConfig_init: vulkan_mode_selected:lavapipe gles_mode_selected:swangle
INFO         | Selecting Vulkan device: llvmpipe (LLVM 21.1.4, 128 bits), Version: 1.4.330'
gpu='INFO         | emuglConfig_init: vulkan_mode_selected:host gles_mode_selected:host
INFO         | Selecting Vulkan device: Apple M3 Max, Version: 1.1.323'
printf '%s\n' "$soft" >"$work/soft.log"
printf '%s\n' "$gpu" >"$work/gpu.log"
echo 'gfxstream: [vk_common_operations.cpp(1366)] Selecting Vulkan device: Apple M3 Max, Version: 1.4.354' >"$work/emu.log"
sed 's/gles_mode_selected:host/gles_mode_selected:swangle/' "$work/gpu.log" >"$work/half.log"
echo "nothing here" >"$work/none.log"
check "log_renderer: the SDK emulator's software choice" "$(is "vulkan=lavapipe gles=swangle on llvmpipe (LLVM 21.1.4, 128 bits)" "$(log_renderer "$work/soft.log")")"
check "log_renderer: its host GPU choice" "$(is "vulkan=host gles=host on Apple M3 Max" "$(log_renderer "$work/gpu.log")")"
check "log_renderer: emu's Vulkan device" "$(is "on Apple M3 Max" "$(log_renderer "$work/emu.log")")"
for l in "/s/simee/renderer-fork/simee-1/lib64 (simee's release)|on Apple M3 Max from simee/renderer-fork/simee-1" "/s/simee/renderer/37.3.10/lib64 (r37.3.10)|on Apple M3 Max from simee/renderer/37.3.10" "/s/emulator/lib64 (r37.2.13)|on Apple M3 Max from emulator"; do
  { echo "emu: gfxstream renderer from ${l%%|*}" && cat "$work/emu.log"; } >"$work/lib.log"
  check "log_renderer: and its renderer library, ${l##* from }" "$(is "${l#*|}" "$(log_renderer "$work/lib.log")")"
done
check "log_renderer: a log that doesn't say, and a missing one" "$(is "not recorded|not recorded" "$(log_renderer "$work/none.log")|$(log_renderer "$work/gone.log")")"
check "stock_gpu_wrong: not on the host GPU" "$(stock_gpu_wrong "$work/gpu.log" >/dev/null || echo ok)"
for l in soft half none; do
  check "stock_gpu_wrong: $l is refused" "$(stock_gpu_wrong "$work/$l.log" >/dev/null && echo ok)"
done

# --- The arms ---

arms() { bash -c '. "$1/lib.sh"; shift; "$@"' _ "$here" "$@"; } # a lib.sh function in a shell of its own
check "arm_label: three columns" "$(is "emu|SDK emulator|SDK emulator (-gpu host)" "$(arms arm_label emu)|$(arms arm_label stock)|$(arms arm_label stock-gpu)")"
check "arm_avd: emu and stock share one AVD, stock-gpu has its own" \
  "$(is "a|a|a-2" "$(arms arm_avd a "emu stock stock-gpu" emu)|$(arms arm_avd a "emu stock stock-gpu" stock)|$(arms arm_avd a "emu stock stock-gpu" stock-gpu)")"
check "arm_avd: stock-gpu without stock uses the first" "$(is a "$(arms arm_avd a "emu stock-gpu" stock-gpu)")"
check "arm_avd: a second emu arm has its own" "$(is a-2 "$(arms arm_avd a "emu emu:A=1 stock" emu:A=1)")"
check "arm_avds: each AVD once" "$(is "a a-2" "$(arms arm_avds a "emu stock stock-gpu" | tr '\n' ' ' | sed 's/ $//')")"
arms arms_ready "emu stock-cpu" >/dev/null 2>"$work/err"
check "an arm that only starts with 'stock' is refused" "$([ $? = 2 ] && has "arm stock-cpu: expected" "$work/err")"

# --- Whole runs of android-boot.sh and android-frames.sh ---

sdk="$work/sdk"
mkdir -p "$sdk/platform-tools" "$sdk/emulator" "$sdk/img" "$work/avd" "$work/out"
: >"$sdk/img/system.img"
# The fake emulators note their arguments, say their renderer and wait; adb's `emu kill` ends them.
# A device is booted once its emulator's log is written, as a real one is: a run reads the log then.
cat >"$work/emu" <<FAKE
#!/usr/bin/env bash
case \$1 in
  -help) exit 0 ;;
  -create-avd) mkdir "$work/avd/\$2.avd"; echo "\$2" >>"$work/created"; exit 0 ;;
  -delete-avd) rm -rf "$work/avd/\$2.avd"; exit 0 ;;
esac
tool=\$(basename "\$0")
echo "\$tool \$*" >>"$work/starts"
while [ \$# -gt 0 ]; do [ "\$1" = -port ] && port=\$2; [ "\$1" = -gpu ] && mode=\$2; [ "\$1" = -renderer ] && lib=\$2; shift; done
echo \$\$ >"$work/pid-\$port"
if [ "\$tool" = emu ]; then
  [ -z "\${lib:-}" ] || [ -f "$work/lib-ignored" ] || echo "emu: gfxstream renderer from \$lib"
  cat "$work/emu.log"
elif [ "\${mode:-}" = host ] && [ ! -f "$work/gpu-broken" ]; then cat "$work/gpu.log"
else cat "$work/soft.log"; fi
: >"$work/booted-\$port"
exec sleep 60
FAKE
cp "$work/emu" "$sdk/emulator/emulator"
cat >"$sdk/platform-tools/adb" <<FAKE
#!/usr/bin/env bash
port=\${2#emulator-}
case "\$*" in
  *get-state*) echo device ;;
  *boot_completed*) [ -f "$work/booted-\$port" ] && [ ! -f "$work/never-boots" ] && echo 1 ;;
  *"emu kill"*) [ -f "$work/pid-\$port" ] && kill "\$(cat "$work/pid-\$port")" && rm -f "$work/pid-\$port" "$work/booted-\$port" ;;
  *resolve-activity*) echo com.launcher/.Home ;;
  *"wm size"*) echo "Physical size: 1080x2400" ;;
  *gfxinfo*) printf 'Total frames rendered: 100\nJanky frames: 5 (5.00%%)\n50th percentile: 5ms\n90th percentile: 6ms\n99th percentile: 7ms\n' ;;
esac
exit 0
FAKE
chmod +x "$work/emu" "$sdk/emulator/emulator" "$sdk/platform-tools/adb"
bench() { # SCRIPT ARGS...: one run on the fakes, its output in $work/log; sets rc and json
  local script=$1
  shift
  : >"$work/starts"
  : >"$work/created"
  rm -f "$work"/out/*
  env ANDROID_HOME="$sdk" ANDROID_AVD_HOME="$work/avd" BENCH_EMU="$work/emu" ANDROID_JANK_PACE=0 BENCH_TRACK_WAIT=2 \
    "$here/$script" --image "$sdk/img" --port 5986 --no-quiet-gate --out "$work/out" "$@" >"$work/log" 2>&1
  rc=$?
  json=$(find "$work/out" -name '*.json' ! -name '*.host.json' | head -1)
}
# android-bench.sh names its logs with android-boot.sh's PID; it shows in the AVD's name.
labels() {
  local pid
  pid=$(sed -n 's/^bench-boot-\([0-9]*\)-.*/\1/p' "$work/created" | head -1)
  [ -n "$pid" ] && find "$repo/bench" -maxdepth 1 -name "*-$pid.log" | sed 's|.*/||; s/\.log$//' >>"$work/labels"
}
get() { python3 -I -c 'import json, sys; d = json.load(open(sys.argv[1])); print(eval(sys.argv[2]))' "$json" "$1"; }

bench android-boot.sh --arms "emu stock stock-gpu" --rounds 1
labels
check "android-boot: the run ends well" "$(is 0 "$rc")"
check "android-boot: a cold and a warm boot of each arm" "$(is 6 "$(wc -l <"$work/starts" | tr -d ' ')")"
check "android-boot: stock gets no -gpu" "$(is 2 "$(grep '^emulator ' "$work/starts" | grep -vc -- '-gpu')")"
check "android-boot: stock-gpu gets -gpu host" "$(is 2 "$(grep '^emulator ' "$work/starts" | grep -c -- '-gpu host')")"
check "android-boot: emu gets none" "$(is 0 "$(grep '^emu ' "$work/starts" | grep -c -- '-gpu')")"
check "android-boot: both stock arms' warm boots skip the snapshot" "$(is 2 "$(grep -c -- '-no-snapshot-load' "$work/starts")")"
check "android-boot: stock-gpu boots its own AVD" "$(is 1 "$(grep -- '-gpu host' "$work/starts" | sed 's/.*-avd \([^ ]*\) .*/\1/' | sort -u | grep -c -- '-1-2$')")"
check "android-boot: every AVD is deleted" "$(is "2|0" "$(wc -l <"$work/created" | tr -d ' ')|$(find "$work/avd" -name '*.avd' | wc -l | tr -d ' ')")"
check "android-boot: the columns" "$(is "['emu', 'SDK emulator', 'SDK emulator (-gpu host)']" "$(get 'd["arms"]')")"
check "android-boot: the result names each arm's renderer" "$(is \
  "{'emu': ['on Apple M3 Max'], 'SDK emulator': ['vulkan=lavapipe gles=swangle on llvmpipe (LLVM 21.1.4, 128 bits)'], 'SDK emulator (-gpu host)': ['vulkan=host gles=host on Apple M3 Max']}" \
  "$(get 'd["record"]["renderers"]')")"
check "android-boot: so does the table's text" "$(has "Renderers: emu: on Apple M3 Max; SDK emulator: vulkan=lavapipe" "$work/log")"

touch "$work/gpu-broken"
bench android-boot.sh --arms "stock-gpu" --rounds 1
labels
check "android-boot: a stock-gpu boot on the CPU ends the run, with no result" "$([ "$rc" = 2 ] && [ -z "$json" ] && has "didn't draw on the host GPU: vulkan=lavapipe" "$work/log")"
bench android-frames.sh --arms "stock-gpu" --rounds 1 --settle 0
check "android-frames: the same" "$([ "$rc" = 2 ] && [ -z "$json" ] && has "stock-gpu didn't draw on the host GPU: vulkan=lavapipe" "$work/log")"
rm -f "$work/gpu-broken"

bench android-frames.sh --arms "emu stock stock-gpu" --rounds 2 --settle 0
check "android-frames: the run ends well, with three columns" "$([ "$rc" = 0 ] && is "['emu', 'SDK emulator', 'SDK emulator (-gpu host)']" "$(get 'd["arms"]')")"
check "android-frames: the uncounted boot and each round start stock-gpu with -gpu host" "$(is 3 "$(grep -c -- '-gpu host' "$work/starts")")"
check "android-frames: the renderers, each once" "$(is "[1, 1, 1]" "$(get '[len(v) for v in d["record"]["renderers"].values()]')")"

bench android-idle.sh --arms "stock stock-gpu" --rounds 1 --warm --settle 0 --window 1
check "android-idle: the run ends well and names both renderers" "$([ "$rc" = 0 ] && is "['SDK emulator', 'SDK emulator (-gpu host)']" "$(get 'list(d["record"]["renderers"])')")"

# --- A renderer that isn't installed ---

mkdir -p "$work/fork/lib64"
echo 'a library' >"$work/fork/lib64/libgfxstream_backend.dylib"
printf '{\n  "version": "simee-9",\n  "os": "macos"\n}\n' >"$work/fork/BUILD-INFO.json"
export BENCH_RENDERER=$work/fork/lib64
bench android-frames.sh --arms "emu stock" --rounds 1 --settle 0
check "BENCH_RENDERER: every emu boot gets -renderer, the SDK emulator none" "$(is "2|0" "$(grep -c "^emu .*-renderer $BENCH_RENDERER" "$work/starts")|$(grep '^emulator ' "$work/starts" | grep -c -- -renderer)")"
check "BENCH_RENDERER: the result names its release and checksum" "$(is "['on Apple M3 Max from fork (simee-9, sha256 7648f2a9cab0a0bd)']" "$(get 'd["record"]["renderers"]["emu"]')")"
bench android-boot.sh --arms "emu" --rounds 1
labels
check "BENCH_RENDERER: android-boot.sh passes it on" "$([ "$rc" = 0 ] && is 2 "$(grep -c "^emu .*-renderer $BENCH_RENDERER" "$work/starts")")"
touch "$work/lib-ignored"
bench android-frames.sh --arms "emu" --rounds 1 --settle 0
check "BENCH_RENDERER: an emu that loaded another ends the run" "$([ "$rc" = 2 ] && [ -z "$json" ] && has "didn't load $BENCH_RENDERER" "$work/log")"
rm -f "$work/lib-ignored"
unset BENCH_RENDERER

# --- The deadline ---

export BENCH_DEADLINE BENCH_ROUND_ESTIMATE=1
BENCH_DEADLINE=$(($(date +%s) + 3600))
bench android-frames.sh --arms "stock" --rounds 2 --settle 0
check "a deadline far off changes nothing" "$([ "$rc" = 0 ] && is 2 "$(get 'd["record"]["rounds"]')")"
BENCH_ROUND_ESTIMATE=7200
bench android-frames.sh --arms "stock" --rounds 2 --settle 0
check "a first round that can't fit isn't started" "$([ -z "$json" ] && [ "$(wc -l <"$work/starts" | tr -d ' ')" = 1 ] && has "round 1 not started" "$work/log")"
check "and its AVD is deleted" "$(is 0 "$(find "$work/avd" -name '*.avd' | wc -l | tr -d ' ')")"
# shellcheck disable=SC2016 # expands in the inner shell
fits() { bash -c '. "$1/lib.sh"; bench_log() { :; }; BENCH_DEADLINE=$(($(date +%s) + $2)); BENCH_ROUND_ESTIMATE=$3; BENCH_ROUND_LONGEST=$4; bench_round_start' _ "$here" "$@"; }
check "the longest round so far, and a quarter, decides the next" "$(fits 200 1 100 && ! fits 170 1 100 && echo ok)"
check "without a deadline every round starts" "$(env -u BENCH_DEADLINE bash -c '. "$1/lib.sh"; BENCH_ROUND_LONGEST=99999; bench_round_start' _ "$here" && echo ok)"
unset BENCH_DEADLINE BENCH_ROUND_ESTIMATE

# --- Interrupted while android-bench.sh waits for a boot ---

touch "$work/never-boots"
: >"$work/starts"
env ANDROID_HOME="$sdk" ANDROID_AVD_HOME="$work/avd" BENCH_EMU="$work/emu" python3 -I -c 'import os, signal, sys
os.setpgid(0, 0)
signal.signal(signal.SIGINT, signal.SIG_DFL)
os.execv(sys.argv[1], sys.argv[1:])' "$here/android-boot.sh" --image "$sdk/img" --port 5986 --no-quiet-gate --out "$work/out" \
  --arms "stock-gpu" --rounds 1 >"$work/log" 2>&1 &
run=$!
for _ in $(seq 1 300); do
  [ -s "$work/starts" ] && [ -s "$work/pid-5986" ] && break
  sleep 0.1
done
emulator=$(cat "$work/pid-5986")
sleep 1
kill -INT -- "-$run"
wait "$run"
check "an interrupted boot leaves no emulator behind" "$([ -n "$emulator" ] && ! kill -0 "$emulator" 2>/dev/null && echo ok)"
check "and no AVD" "$(is 0 "$(find "$work/avd" -name '*.avd' | wc -l | tr -d ' ')")"
labels
rm -f "$work/never-boots"

# --- An arm that changed renderer between rounds ---

{
  printf '%s\t%s\tm, s\t1\t0\n' 1 a 2 a 3 a
} >"$work/s.tsv"
printf 'a\ton X\na\ton X\na\ton Y\n' >"$work/r.tsv"
echo '{}' >"$work/h.json"
BENCH_GATE_STATUS=passed python3 -I "$here/summarize.py" finish --name t --samples "$work/s.tsv" --host-start "$work/h.json" \
  --host-end "$work/h.json" --out "$work/t.json" --renderers "$work/r.tsv" >"$work/t.out"
check "a run whose arm changed renderer isn't publishable" "$(python3 -I "$here/summarize.py" check "$work/t.json" >"$work/t.check" || has "a ran on more than one renderer: on X; on Y" "$work/t.check")"
printf 'a\ton X\n' >"$work/r.tsv"
BENCH_GATE_STATUS=passed python3 -I "$here/summarize.py" finish --name t --samples "$work/s.tsv" --host-start "$work/h.json" \
  --host-end "$work/h.json" --out "$work/t.json" --renderers "$work/r.tsv" >"$work/t.out"
check "and one renderer is" "$(python3 -I "$here/summarize.py" check "$work/t.json" >/dev/null && echo ok)"

if [ "$fails" = 0 ]; then echo "all passed"; else echo "$fails failed"; fi
[ "$fails" = 0 ]
