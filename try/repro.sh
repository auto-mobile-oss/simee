#!/usr/bin/env bash
# repro.sh OUT ROUNDS "LOADS" "ARMS" API:TAG...: boots one device at a time, LOADS busy loops beside it.
# For each image and arm: a new AVD, its cold boot, then ROUNDS warm boots at every load, the arms in turn.
# Arms: native-base native-fix qemu-base qemu-fix stock. A row per boot in OUT/boots.tsv; every boot's guest log is kept.
set -uo pipefail
out=$1 rounds=$2 loads=$3
read -r -a arms <<<"$4"
shift 4
here=$(cd "$(dirname "$0")" && pwd)
adb_bin=${ANDROID_HOME:?}/platform-tools/adb
port=5700
mkdir -p "$out"
sh_() { timeout 15 "$adb_bin" -s "emulator-$port" shell "$1" 2>/dev/null </dev/null | tr -d '\r'; }
loops=()
start_load() {
  local i
  for ((i = 0; i < $1; i++)); do
    (while :; do :; done) &
    loops+=($!)
  done
}
stop_load() {
  [ ${#loops[@]} = 0 ] || { kill "${loops[@]}" 2>/dev/null; wait "${loops[@]}" 2>/dev/null; }
  loops=()
}
trap stop_load EXIT

boot() { # ARM AVD PHASE LOAD ROUND IMAGE
  local arm=$1 avd=$2 phase=$3 load=$4 dir="$out/$6/$1-$3-load$4-$5" t0 pid took=- limit=150 bin envs=() args=()
  mkdir -p "$dir"
  [ "$load" = 0 ] || limit=300
  case $arm in
    native-*) bin=./bin/emu-${arm#*-} envs=(EMU_X86_BOARD=native EMU_QEMU=/nonexistent) args=(-verbose -profile full) ;;
    qemu-*) bin=./bin/emu-${arm#*-} envs=(EMU_X86_BOARD=qemu) args=(-verbose -profile full) ;;
    stock) bin=$STOCK_SDK/emulator/emulator envs=(ANDROID_HOME="$STOCK_SDK" ANDROID_SDK_ROOT="$STOCK_SDK") args=(-no-snapshot-load) ;;
  esac
  start_load "$load"
  t0=$(date +%s%3N)
  env "${envs[@]}" "$bin" -avd "$avd" -port "$port" -no-window -no-audio -no-boot-anim -no-snapshot-save -accel on "${args[@]}" >"$dir/emulator.log" 2>&1 &
  pid=$!
  while kill -0 "$pid" 2>/dev/null && [ $(($(date +%s%3N) - t0)) -lt $((limit * 1000)) ]; do
    [ "$(sh_ 'getprop sys.boot_completed')" = 1 ] && {
      took=$(($(date +%s%3N) - t0))
      break
    }
    sleep 0.3
  done
  stop_load
  [ "$took" = - ] || sleep 5
  sh_ 'getprop' >"$dir/props.txt"
  timeout 20 "$adb_bin" -s "emulator-$port" root >/dev/null 2>&1
  sleep 2
  sh_ 'logcat -d -b all' >"$dir/logcat.txt"
  sh_ 'dmesg' >"$dir/dmesg.txt"
  sh_ 'cat /proc/modules; echo; uname -r; ls /data/tombstones' >"$dir/modules.txt"
  timeout 10 "$adb_bin" -s "emulator-$port" emu kill >/dev/null 2>&1
  for _ in $(seq 1 100); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.2
  done
  kill -INT "$pid" 2>/dev/null
  sleep 1
  kill -KILL "$pid" 2>/dev/null
  wait "$pid" 2>/dev/null
  python3 -I "$here/ev3.py" "$dir" "$6" "$arm" "$phase" "$load" "$5" "$took" | tee -a "$out/boots.tsv"
  gzip -qf "$dir"/*.txt "$dir/emulator.log"
}

"$adb_bin" start-server >/dev/null 2>&1
n=0
for spec in "$@"; do
  IFS=: read -r api tag <<<"$spec"
  image="$api-$tag"
  for arm in "${arms[@]}"; do
    board=native
    case $arm in qemu-*) board=qemu ;; esac
    ok=
    for channel in stable canary; do
      EMU_X86_BOARD=$board ./bin/emu-fix -provision "$api" -tag "$tag" -abi x86_64 -channel "$channel" -create-avd "$image-$arm" -no-golden \
        -cores 4 -memory "${RAM:-2048}" -lcd 720x1280@320 >"$out/provision.log" 2>&1 && {
        ok=1
        break
      }
    done
    [ -n "$ok" ] || {
      echo "::error::$spec $arm: provision: $(tail -1 "$out/provision.log")"
      continue
    }
    boot "$arm" "$image-$arm" cold 0 0 "$image"
  done
  for ((r = 1; r <= rounds; r++)); do
    for load in $loads; do
      n=$((n + 1))
      for ((i = 0; i < ${#arms[@]}; i++)); do
        arm=${arms[$(((i + n) % ${#arms[@]}))]}
        [ -d "$ANDROID_AVD_HOME/$image-$arm.avd" ] && boot "$arm" "$image-$arm" warm "$load" "$r" "$image"
      done
    done
  done
  df -h / | tail -1
done
python3 -I "$here/ev3.py" --summary "$out/boots.tsv" | tee "$out/summary.md"
