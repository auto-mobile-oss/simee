#!/usr/bin/env bash
# What `-disk-cache auto`, emu's default, costs against `unsafe`, and the SDK emulator beside them (#3273).
#
#   scripts/bench/android-disk.sh [--image DIR] [--arms "emu emu:SIMEE_DISK_CACHE=unsafe stock-gpu"] [--port N]
#                                 [--emu BIN] [--rounds N] [--quick] [--out DIR]
#
# With `auto` a guest's flush waits for the drive once a device's first boot is over; with `unsafe` never. Each round
# gives every arm a new AVD (4 vCPUs, 2 GB, 8 GB of data, no golden), one arm later in each round, and measures, in
# this order, the values below. They are all it records and all are judged (noise-budgets.tsv), so this list is what
# gets published:
#   first boot, s                     launch until sys.boot_completed
#   five adb installs of 100 MB in a row, s   an APK with one stored file of random bytes, `adb install --no-incremental
#                                     -r`; one alone takes 0.2 s, too short to judge
#   adb install of 1 GB, s            once, the same with 1 GB; both APKs are uninstalled after it
#   adb push of 1 GB, s               a file of random bytes to /data/local/tmp
#   copy of 1 GB and sync in the guest, s   `cp` of that file and `sync`, by the guest's uptime
#   later boot, s                     after a clean stop
# The first install starts 45 s after the first boot (--quick: 5 s), past most of what Android does then. The host's
# page cache holds the files before the first round, and the host's own writes are synced before each timed step.
#
# Defaults: --image system-images/android-36/google_apis/arm64-v8a, --port 5720, 5 rounds. Needs the SDK's build-tools,
# a platform, Java (keytool, apksigner) and about 12 GB of disk. Results: bench/results/. A round of three arms takes
# 5 to 6 minutes on an M3 Max.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
image=system-images/android-36/google_apis/arm64-v8a
arms="emu emu:SIMEE_DISK_CACHE=unsafe stock-gpu"
port=5720 wait=45
BENCH_ROUNDS=5
while [ $# -gt 0 ]; do
  case $1 in
    --image | --arms | --port | --emu)
      [ $# -ge 2 ] || bench_die "$1 needs a value"
      case $1 in
        --image) image=$2 ;;
        --arms) arms=$2 ;;
        --port) port=$2 ;;
        *) BENCH_EMU=$2 ;;
      esac
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
[ "$BENCH_QUICK" = 0 ] || wait=5
android_env
image_dir "$image"
arms_ready "$arms"
android_port "$port"
tools=$(find "$BENCH_SDK/build-tools" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | sort -V | tail -n 1)
jar=$(find "$BENCH_SDK/platforms" -name android.jar 2>/dev/null | sort -V | tail -n 1)
[ -n "$tools" ] && [ -n "$jar" ] || bench_skip "no build-tools or no platform in $BENCH_SDK"
java -version >/dev/null 2>&1 || bench_skip "no Java (apksigner needs it)"
# Built before the gate: a release build's load would otherwise be waited out by it, or measured.
emu_ready
bench_start android-disk
serial=emulator-$port
read -r -a arm_list <<<"$arms"

# apk PACKAGE MB OUT: a signed APK without code whose one asset is MB of random bytes, the same ones in every run.
apk() {
  local dir=$BENCH_WORK/$1
  mkdir -p "$dir/assets"
  python3 -I -c 'import random, sys
r = random.Random(int(sys.argv[1]))
with open(sys.argv[2], "wb") as f:
    for _ in range(int(sys.argv[1])): f.write(r.randbytes(1 << 20))' "$2" "$dir/assets/data.bin"
  printf '<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="%s" android:versionCode="1">\n<uses-sdk android:minSdkVersion="24" android:targetSdkVersion="34"/>\n<application android:hasCode="false"/>\n</manifest>\n' "$1" >"$dir/AndroidManifest.xml"
  if ! { "$tools/aapt2" link -o "$dir/base.apk" --manifest "$dir/AndroidManifest.xml" -I "$jar" >/dev/null &&
    (cd "$dir" && zip -q -0 base.apk assets/data.bin) &&
    "$tools/zipalign" 4 "$dir/base.apk" "$dir/aligned.apk" &&
    "$tools/apksigner" sign --ks "$BENCH_WORK/bench.jks" --ks-pass pass:benchpass --out "$3" "$dir/aligned.apk"; }; then
    bench_die "could not build the $2 MB APK"
  fi
}
bench_log "building the APKs"
keytool -genkeypair -keystore "$BENCH_WORK/bench.jks" -storepass benchpass -keypass benchpass -alias bench \
  -keyalg RSA -keysize 2048 -validity 2 -dname "CN=simee bench" >/dev/null 2>&1 || bench_die "keytool failed"
apk dev.simee.disk100 100 "$BENCH_WORK/100.apk"
apk dev.simee.disk1024 1024 "$BENCH_WORK/1024.apk"
file=$BENCH_WORK/dev.simee.disk1024/assets/data.bin
rm -f "$BENCH_WORK"/dev.simee.disk*/*.apk "$BENCH_WORK/dev.simee.disk100/assets/data.bin"
cat "$BENCH_WORK/100.apk" "$BENCH_WORK/1024.apk" "$file" >/dev/null

adb_() { with_timeout "$BENCH_ADB" -s "$serial" "$@"; }
export BENCH_CALL_TIMEOUT=300
# Boots here take under 30 s: one that isn't done in 3 minutes is a failed one, and costs the night no more than that.
export BOOT_TIMEOUT=${BOOT_TIMEOUT:-180}
# timed ARM NAME CMD...: CMD's seconds, or `failed`.
timed() {
  local arm=$1 name=$2 t0 took
  shift 2
  sync
  t0=$(now)
  if "$@" >"$BENCH_WORK/step.log" 2>&1; then
    took=$(since "$t0")
    bench_sample "$arm" "$name, s" "$took"
  else
    tail -3 "$BENCH_WORK/step.log" >&2
    bench_sample "$arm" "$name, s" failed
  fi
}
install() { adb_ install --no-incremental -r "$1"; }
five() {
  local i
  for i in 1 2 3 4 5; do install "$1" || return 1; done
}
# The seconds between two readings of the guest's uptime, so that adb's start isn't in it.
copy() {
  local said s
  said=$(adb_ shell 'cd /data/local/tmp && cat /proc/uptime && cp data.bin copy.bin && sync && cat /proc/uptime' 2>&1 | tr -d '\r')
  s=$(awk 'NF == 2 && $1 + 0 > 0 { t[++n] = $1 } END { if (n == 2 && NR == 2) printf "%.2f\n", t[2] - t[1] }' <<<"$said")
  [ -n "$s" ] || echo "the copy in the guest said: $said" >&2
  echo "${s:-failed}"
}
measure() {
  local arm=$1 avd=$2 a log=$BENCH_WORK/boot-$BENCH_ROUND.log
  a=$(arm_label "$arm")
  sync
  if ! android_boot "$arm" "$avd" "$port" "$log"; then
    bench_sample "$a" "first boot, s" failed
    android_stop "$BOOT_PID" "$port"
    return 1
  fi
  bench_renderer "$a" "$log"
  bench_sample "$a" "first boot, s" "$BOOT_S"
  sleep "$wait"
  timed "$a" "five adb installs of 100 MB in a row" five "$BENCH_WORK/100.apk"
  timed "$a" "adb install of 1 GB" install "$BENCH_WORK/1024.apk"
  adb_ uninstall dev.simee.disk100 >/dev/null 2>&1
  adb_ uninstall dev.simee.disk1024 >/dev/null 2>&1
  timed "$a" "adb push of 1 GB" adb_ push "$file" /data/local/tmp/data.bin
  adb_ shell sync
  bench_sample "$a" "copy of 1 GB and sync in the guest, s" "$(copy)"
  adb_ shell 'rm -f /data/local/tmp/data.bin /data/local/tmp/copy.bin; sync'
  android_stop "$BOOT_PID" "$port"
  sync
  if android_boot "$arm" "$avd" "$port" "$log" -no-snapshot-load; then
    bench_sample "$a" "later boot, s" "$BOOT_S"
  else bench_sample "$a" "later boot, s" failed; fi
  android_stop "$BOOT_PID" "$port"
}

labels=""
for arm in "${arm_list[@]}"; do labels+="${labels:+,}$(arm_label "$arm")"; done
n=${#arm_list[@]}
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  bench_round_start || break
  for ((i = 0; i < n; i++)); do
    arm=${arm_list[(i + BENCH_ROUND - 1) % n]}
    avd="bench-disk-$$-$BENCH_ROUND-$i"
    avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048
    # Both tools make the user data at the first boot, at the size the AVD names.
    ini=$BENCH_AVD_HOME/$avd.avd/config.ini
    { grep -v '^disk.dataPartition.size' "$ini" && echo "disk.dataPartition.size = 8G"; } >"$BENCH_WORK/config.ini" && cp "$BENCH_WORK/config.ini" "$ini"
    measure "$arm" "$avd"
    avd_delete "$avd"
  done
  bench_round_end
done
bench_finish "$labels" "Image: $IMAGE_DIR, 4 vCPUs, 2048 MB, a new AVD per arm and round (${AVD_MODE:-fresh}); emu's default is -disk-cache auto."
