#!/usr/bin/env bash
# What a disk cache mode costs in things a person waits for (#3273), on Linux or a Mac:
#
#   scripts/ci/disk-tasks.sh <emu> <image directory> <output dir> <rounds> "<label=emu binary or -,mode> ..."
#
# An arm is LABEL=EMU,MODE; EMU `-` is the first argument. Arms take turns, in another order each round. Times are taken on the host.
set -uo pipefail
emu=$1 image=$2 out=$3 rounds=$4
read -r -a arms <<<"$5"
mkdir -p "$out"
adb=${ANDROID_HOME:?}/platform-tools/adb port=${PORT:-5694} data=$out/tasks.tsv
export ANDROID_AVD_HOME=${AVDS:-$out/avds}
mkdir -p "$ANDROID_AVD_HOME"
: >"$data"
now() { python3 -I -c 'import time; print(time.time())'; }
g() { "$adb" -s "emulator-$port" shell "$1" </dev/null 2>/dev/null | tr -d '\r'; }
note() { printf '%s\t%s\t%s\t%s\n' "$label" "$r" "$1" "$2" | tee -a "$data"; }
# timed WHAT COMMAND...: seconds, or "failed".
timed() {
  local what=$1 t0
  shift
  t0=$(now)
  if "$@" >>"$out/$label-$r.txt" 2>&1 </dev/null; then
    note "$what" "$(python3 -I -c "print(f'{$(now) - $t0:.2f}')")"
  else
    note "$what" failed
  fi
}
gdo() { "$adb" -s "emulator-$port" shell "$1"; }
boot() {
  local t0
  t0=$(now)
  SIMEE_DISK_CACHE=$mode "${run[@]}" "$bin" -avd "$avd" -port "$port" -no-window -no-audio -no-boot-anim >"$out/$avd-$1.log" 2>&1 &
  pid=$!
  for _ in $(seq 1 2400); do
    kill -0 "$pid" 2>/dev/null || return 1
    if grep -q '^emu: boot completed' "$out/$avd-$1.log"; then
      note "$1 boot" "$(python3 -I -c "print(f'{$(now) - $t0:.2f}')")"
      "$adb" -s "emulator-$port" wait-for-device
      return 0
    fi
    sleep 0.05
  done
  return 1
}
stop() {
  kill -INT "$pid" 2>/dev/null
  wait "$pid"
}
# An app with MEGABYTES of assets that don't compress.
make_app() {
  local mb=$1 apk=$2 dir tools jar
  [ ! -f "$apk" ] || return 0
  tools=$(find "${BUILD_SDK:?}/build-tools" -maxdepth 1 -mindepth 1 | sort -V | tail -1)
  jar=$(find "${BUILD_SDK:?}/platforms" -name android.jar | sort -V | tail -1)
  dir=$(mktemp -d)
  mkdir "$dir/assets"
  head -c "$((mb * 1048576))" /dev/urandom >"$dir/assets/data.bin"
  echo "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\" package=\"dev.simee.size$mb\" android:versionCode=\"1\"><uses-sdk android:minSdkVersion=\"29\" android:targetSdkVersion=\"34\"/><application android:hasCode=\"false\"/></manifest>" >"$dir/AndroidManifest.xml"
  "$tools/aapt2" link -o "$dir/raw.apk" --manifest "$dir/AndroidManifest.xml" -I "$jar" -A "$dir/assets" -0 bin || return 1
  "$tools/zipalign" 4 "$dir/raw.apk" "$dir/aligned.apk" || return 1
  [ -f "$out/key.jks" ] || keytool -genkeypair -keystore "$out/key.jks" -storepass simee-bench -alias k -keyalg RSA -keysize 2048 -validity 30 -dname CN=bench 2>/dev/null
  "$tools/apksigner" sign --v4-signing-enabled false --ks "$out/key.jks" --ks-pass pass:simee-bench --out "$apk" "$dir/aligned.apk"
}
make_app 100 "$out/app-100.apk" && make_app 1000 "$out/app-1000.apk" || {
  echo "no test apps"
  exit 1
}
run=()
[ "$(uname)" != Darwin ] || run=("${SIGN_RUN:?}")
for r in $(seq 1 "$rounds"); do
  n=${#arms[@]}
  for i in $(seq 0 $((n - 1))); do
    if [ $((r / n % 2)) = 0 ]; then k=$(((i + r) % n)); else k=$(((n - 1 - i + r) % n)); fi
    arm=${arms[$k]}
    label=${arm%%=*} rest=${arm#*=}
    bin=${rest%%,*} mode=${rest#*,}
    [ "$bin" != - ] || bin=$emu
    avd=task-$label-$r
    "${run[@]}" "$bin" -create-avd "$avd" -sysdir "$image" -no-golden -cores 4 -memory 2048 -lcd 720x1280@320 >"$out/$avd-create.log" 2>&1 || {
      echo "couldn't create $avd"
      continue
    }
    if boot first; then
      timed "right after the first boot: install a 100 MB app" "$adb" -s "emulator-$port" install --no-incremental -r "$out/app-100.apk"
      sleep 15
      stop
      if boot later; then
        sleep 15
        timed "install a 100 MB app" "$adb" -s "emulator-$port" install --no-incremental -r "$out/app-100.apk"
        timed "install a 1 GB app" "$adb" -s "emulator-$port" install --no-incremental -r "$out/app-1000.apk"
        # An incremental install would return before the app is written: the whole file must be there.
        mb=$(g 'su 0 du -m $(pm path dev.simee.size1000 | cut -d: -f2) | cut -f1')
        note "MB of the 1 GB app on the disk" "${mb:-failed}"
        timed "push a 1 GB file" "$adb" -s "emulator-$port" push "$out/app-1000.apk" /data/local/tmp/big
        timed "copy a 1 GB file in the guest and sync" gdo 'cp /data/local/tmp/big /data/local/tmp/big2 && sync'
        timed "2000 settings changed" gdo 'i=0; while [ $i -lt 2000 ]; do i=$((i+1)); echo "put global simee_$((i % 50)) $i"; done | while read -r l; do cmd settings $l; done'
        timed "compile Settings" gdo 'cmd package compile -f -m speed com.android.settings'
        timed "uninstall both apps" gdo 'pm uninstall dev.simee.size100 && pm uninstall dev.simee.size1000'
      fi
      stop
    else
      note "first boot" failed
      stop
    fi
    "${run[@]}" "$bin" -delete-avd "$avd" >/dev/null 2>&1
  done
done
python3 -I - "$data" <<'P' | tee "$out/table.md"
import collections, statistics as st, sys
d, failed = collections.defaultdict(list), collections.Counter()
rows, arms = {}, {}
for line in open(sys.argv[1]):
    arm, _, what, v = line.rstrip("\n").split("\t")
    rows[what] = arms[arm] = 1
    if v == "failed": failed[what, arm] += 1
    else: d[what, arm].append(float(v))
print("| Seconds, median (range) | " + " | ".join(arms) + " |\n|---|" + "---|" * len(arms))
def cell(w, a):
    v = d[w, a]
    s = f"{st.median(v):.2f} ({min(v):.2f} to {max(v):.2f}, n {len(v)})" if v else "none"
    return s + (f", {failed[w, a]} failed" if failed[w, a] else "")
for w in rows: print(f"| {w} | " + " | ".join(cell(w, a) for a in arms) + " |")
P
