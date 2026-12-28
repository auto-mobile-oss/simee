#!/usr/bin/env bash
# One-off, not for merging: what each Vulkan driver reports and draws (#4031, #4159).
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
# NAME BUILD LIMIT [VAR=VALUE...] -- FLAGS
boot() {
  local name=$1 build=$2 limit=$3 vars=() log rc=running size
  shift 3
  while [ "$1" != -- ]; do vars+=("$1") && shift; done
  shift
  log=$out/$name.log
  [ ${#vars[@]} -eq 0 ] || export "${vars[@]}"
  BENCH_EMU=$PWD/bin/$build/emu
  if BOOT_TIMEOUT=$limit android_boot emu "$avd" "$port" "$log" "$@"; then r=${BOOT_S}s; else r=NOBOOT; fi
  for v in "${vars[@]}"; do unset "${v%%=*}"; done
  if [ "$r" != NOBOOT ]; then
    sleep 15
    with_timeout "$BENCH_ADB" -s "$serial" exec-out screencap -p >"$out/$name.png"
    size=$(python3 -c 'import sys,zlib,struct
d=open(sys.argv[1],"rb").read(); i=8; z=b""
while i<len(d):
    n,=struct.unpack(">I",d[i:i+4]); z+=d[i+8:i+8+n] if d[i+4:i+8]==b"IDAT" else b""; i+=n+12
print("bytes=%d values=%d"%(len(d),len(set(zlib.decompress(z)))))' "$out/$name.png" 2>&1 | tail -1)
  fi
  kill -0 "$BOOT_PID" 2>/dev/null || { wait "$BOOT_PID"; rc=exited_$?; }
  echo "RESULT $name $r emu=$rc screen: ${size:-none} crashes=$(sh_ logcat -d -b crash | grep -c 'Fatal signal') | $(grep -aE '^emu: rendering on' "$log" | xargs)"
  grep -aE "share its memory|does not support the memory|Selecting Vulkan|externalMemoryMode|^emu: Vulkan driver|panicked|^Error" "$log" | sort -u | head -8 | sed 's/^/    /' | cut -c1-330
  [ "$rc" != running ] || android_stop "$BOOT_PID" "$port"
}
for n in 1 2; do
  boot default-$n fix 240 --
  boot swiftshader-$n fix 240 -- -gpu swiftshader
  boot named-$n fix 240 -- -gpu-driver "$lib/vk_swiftshader_icd.json"
  boot sdk-lavapipe-$n fix 240 SIMEE_RENDERER_SOURCE=prebuilt -- -gpu lavapipe
done
boot asked-dmabuf-swiftshader-main main 60 EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf -- -gpu swiftshader
boot asked-dmabuf-swiftshader fix 60 EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf -- -gpu swiftshader
boot asked-dmabuf-swiftshader-tcg fix 60 EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf -- -gpu swiftshader -accel off
boot asked-dmabuf-lavapipe fix 240 EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf --
sudo modprobe udmabuf 2>/dev/null; sudo chmod a+rw /dev/udmabuf
boot udmabuf-lavapipe fix 240 --
boot udmabuf-asked-lavapipe fix 240 EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf --
