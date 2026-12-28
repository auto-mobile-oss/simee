#!/usr/bin/env bash
# One-off, not for merging: API 33 with Vulkan memory in blobs, with a renderer that says how large they are (#5317).
#   touch-lost.sh API TAG ROUNDS
set -uo pipefail
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 BENCH_EMU=$PWD/bin/fix/emu BENCH_SIMEE=$PWD/bin/fix/simee
. scripts/bench/lib.sh
bench_opt --no-quiet-gate
android_env
image_dir "system-images/android-$1/$2/x86_64"
port=5760 out=$PWD/out serial=emulator-5760 avd=uwb
android_port "$port"
bench_start uwb
emu_ready
"$BENCH_ADB" start-server >/dev/null 2>&1
sh_() { with_timeout "$BENCH_ADB" -s "$serial" shell "$@" 2>&1 | tr -d '\r'; }
lib=$(dirname "$(find "$ANDROID_HOME" -path '*renderer-fork*' -name vk_swiftshader_icd.json | head -1)")
[ -f "$lib/vk_swiftshader_icd.json" ] || lib=$(dirname "$(find "$ANDROID_HOME" -name vk_swiftshader_icd.json | head -1)")
emu_not_simees_renderer() { return 1; }
echo "HOST swiftshader manifest in $lib; udmabuf: $(ls -l /dev/udmabuf 2>&1)"
avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 720x1280@320
# The pinned renderer, and a copy of it with the fork branch's library.
pinned=$(dirname "$(find "$ANDROID_HOME/simee/renderer-fork" -name libgfxstream_backend.so | head -1)")
mkdir -p "$PWD/new"
cp -RL "$pinned" "$(dirname "$pinned")/fork.properties" "$PWD/new/"
cp "$(find lib -name libgfxstream_backend.so | head -1)" "$PWD/new/lib64/libgfxstream_backend.so"
sha256sum "$pinned/libgfxstream_backend.so" "$PWD/new/lib64/libgfxstream_backend.so"
# NAME LIB64 LIMIT [VAR=VALUE...]: boots, runs the program that maps memory, copies on the GPU and reads back.
look() {
  local name=$1 lib64=$2 limit=$3 vars rc=running r log
  shift 3
  vars=$(IFS=,; echo "SIMEE_RENDERER=$lib64${*:+,$*}")
  log=$out/$name.log BENCH_EMU=$PWD/bin/fix/emu avd=vk-$name
  avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 720x1280@320
  if BOOT_TIMEOUT=$limit android_boot "emu:$vars" "$avd" "$port" "$log"; then r=${BOOT_S}s; else r=NOBOOT; fi
  [ "$r" = NOBOOT ] || sleep 15
  with_timeout "$BENCH_ADB" -s "$serial" push vk /data/local/tmp/vk >/dev/null 2>&1
  sh_ 'chmod 755 /data/local/tmp/vk; timeout 60 /data/local/tmp/vk one' >"$out/$name-vk.txt"
  with_timeout "$BENCH_ADB" -s "$serial" exec-out screencap -p >"$out/$name.png"
  with_timeout "$BENCH_SIMEE" screenshot "$avd" "$out/$name-host.png" >/dev/null 2>&1
  sh_ logcat -d -b crash >"$out/$name-crash.txt"
  sh_ logcat -d >"$out/$name-logcat.txt"
  kill -0 "$BOOT_PID" 2>/dev/null || { wait "$BOOT_PID"; rc=exited_$?; }
  echo "RESULT $name $r emu=$rc crashes=$(grep -cE 'FATAL EXCEPTION|Fatal signal' "$out/$name-crash.txt") screen=$(stat -c %s "$out/$name.png") host=$(stat -c %s "$out/$name-host.png" 2>/dev/null) | $(grep -aE '^emu: rendering on' "$log" | xargs)"
  grep -E "copied|mapped at|= -|Abort|end" "$out/$name-vk.txt" | head -12 | cut -c1-200
  grep -E "Abort message|>>>" "$out/$name-crash.txt" | sort | uniq -c | sort -rn | head -6 | cut -c1-220
  grep -aE "Vulkan memory can|blob.*(size|error|fail)|panicked|^emu: guest fault" "$log" | sort | uniq -c | sort -rn | head -6 | cut -c1-300
  [ "$rc" != running ] || android_stop "$BOOT_PID" "$port"
}
A=EMU_GUEST_EGL=angle OFF=EMU_RENDERER_FEATURES=GlDirectMem:disabled
look pinned "$pinned" 120 $A
look pinned-blobs "$pinned" 120 $A $OFF
look new-blobs "$PWD/new/lib64" 240 $A $OFF
look new-blobs-again "$PWD/new/lib64" 240 $A $OFF
