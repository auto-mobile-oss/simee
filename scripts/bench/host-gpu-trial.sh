#!/usr/bin/env bash
# One-off for #4032: Android on a host GPU's own Vulkan driver, against SwiftShader, on a throwaway
# Ubuntu 24.04 x86_64 machine with KVM. Installs what it needs system-wide: never run it on a
# machine you keep.
#
#   scripts/bench/host-gpu-trial.sh [--nvidia] [--manifest FILE] [--lavapipe DIR] [--rounds N]
#
# --nvidia      install NVIDIA's 580 server driver first, with its Vulkan half
# --manifest F  the Vulkan driver to try (default: NVIDIA's with --nvidia, else Mesa's lavapipe, which
#               rehearses the same path without a GPU)
# --lavapipe D  an unpacked lavapipe archive of the gfxstream fork (#4157): its driver replaces the
#               SDK's in a copy of lib64, for the arms mesa (gfxstream's default memory) and mesadma
#               (dma-bufs) of GPU_ARMS, and is the manifest for the renderer alone
#
# Order: the driver alone, then the renderer alone on it (no guest), then booted Android. A step that
# fails is recorded and the next one still runs: where it stops is the result.
set -euo pipefail
cd "$(dirname "$0")/../.."
nvidia=0 manifest="" lavapipe="" lavapipe_old="" rounds=1
while [ $# -gt 0 ]; do
  case $1 in
    --nvidia) nvidia=1; shift ;;
    --manifest) manifest=$2; shift 2 ;;
    --lavapipe) lavapipe=$2 manifest=$2/lib64/vulkan/lvp_icd.json; shift 2 ;;
    # With RENDERER_OLD_TGZ: mesaold gets this lavapipe, and the arm mesamid is the new renderer on it.
    --lavapipe-old) lavapipe_old=$2; shift 2 ;;
    --rounds) rounds=$2; shift 2 ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
done
work=${GPU_TRIAL_WORK:-$HOME/gpu-trial}
out="$PWD/bench/results/host-gpu"
mkdir -p "$work" "$out"
export ANDROID_HOME=$work/sdk ANDROID_SDK_ROOT=$work/sdk ANDROID_AVD_HOME=$work/avd
export EMU_QEMU=$work/qemu/bin/qemu-system-x86_64
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 CARGO_INCREMENTAL=0
mkdir -p "$ANDROID_HOME" "$ANDROID_AVD_HOME"
step() { echo "== $(date -u +%T) $*"; }

step "packages"
sudo apt-get update -q
sudo apt-get install -yq --no-install-recommends build-essential pkg-config curl git jq unzip ninja-build libglib2.0-dev \
  libpixman-1-dev libslirp-dev libfdt-dev flex bison python3-venv libx11-6 libxext6 libxcb1 libpulse0 libasound2t64 \
  libgl1 libnss3 libxkbfile1 libx11-xcb1 vulkan-tools mesa-vulkan-drivers gdb
if [ "${PERF_PROFILE:-0}" = 1 ]; then
  sudo apt-get install -yq --no-install-recommends linux-tools-common "linux-tools-$(uname -r)" ||
    sudo apt-get install -yq --no-install-recommends linux-tools-common linux-tools-generic || true
  PERF_BIN=
  for p in /usr/lib/linux-tools-"$(uname -r)"/perf /usr/lib/linux-tools/*/perf; do
    if [ -x "$p" ]; then PERF_BIN=$p; break; fi
  done
  if [ -n "$PERF_BIN" ]; then
    export PERF_BIN
    sudo sysctl -q kernel.perf_event_paranoid=-1 kernel.kptr_restrict=0
    for so in ${PERF_SYMBOLS:-}; do sudo "$PERF_BIN" buildid-cache -a "$so" || true; done
  else
    echo "no perf for kernel $(uname -r): no profiles" >&2
  fi
fi
if [ "$nvidia" = 1 ]; then
  sudo apt-get install -yq --no-install-recommends "linux-headers-$(uname -r)" nvidia-headless-580-server \
    nvidia-utils-580-server libnvidia-gl-580-server
  sudo modprobe nvidia
  sudo modprobe nvidia-drm
  nvidia-smi | tee "$out/nvidia-smi.txt"
fi
if [ -z "$manifest" ]; then
  if [ "$nvidia" = 1 ]; then pattern='nvidia_icd*.json'; else pattern='lvp_icd*.json'; fi
  manifest=$(find /usr/share/vulkan/icd.d /etc/vulkan/icd.d -name "$pattern" 2>/dev/null | sort | head -1)
fi
[ -f "$manifest" ] || { echo "no Vulkan driver manifest ('$manifest')" >&2; exit 1; }
# This machine is thrown away: open the devices instead of logging in again for the groups.
for d in /dev/kvm /dev/udmabuf /dev/dri/renderD*; do [ ! -e "$d" ] || sudo chmod 666 "$d"; done
{ ls -l /dev/kvm /dev/udmabuf /dev/dri /dev/nvidia* 2>&1 || true; lscpu; uname -a; cat "$manifest"; } >"$out/host.txt"

step "the driver alone"
VK_DRIVER_FILES=$manifest vulkaninfo --summary 2>&1 | tee "$out/vulkaninfo.txt" | grep -E 'deviceName|driverInfo|apiVersion' || true
VK_DRIVER_FILES=$manifest vulkaninfo >"$out/vulkaninfo-full.txt" 2>&1 || true

step "QEMU"
if [ ! -x "$EMU_QEMU" ]; then
  version=11.1.3 sum=5a8289c7940dc77d3873c81a6c29ba3afe1446fc9d36e77fa1658cdbecb84b22
  curl -sSfLo "$work/qemu.tar.xz" "https://download.qemu.org/qemu-$version.tar.xz"
  echo "$sum  $work/qemu.tar.xz" | sha256sum -c
  tar xf "$work/qemu.tar.xz" -C "$work"
  (
    cd "$work/qemu-$version"
    if [ "${QEMU_SLOW_MAP:-0}" = 1 ]; then # widen the gap between SHMEM_MAP's answer and the mapping
      python3 -I - <<'PY'
p = "hw/virtio/vhost-user.c"
s = open(p).read()
a = "    memory_region_transaction_commit();\n    return 0;\n\nsend_reply:"
assert s.count(a) == 1
open(p, "w").write(s.replace(a, "    g_usleep(2000);\n" + a))
PY
    fi
    ./configure --prefix="$work/qemu" --target-list=x86_64-softmmu --disable-docs --disable-werror --enable-slirp \
      --enable-fdt=system --disable-gtk --disable-sdl --disable-opengl --disable-spice --disable-vnc --disable-xen \
      --disable-debug-info
    make -j"$(nproc)"
    make install
  ) >"$out/qemu-build.txt" 2>&1 || { tail -30 "$out/qemu-build.txt"; exit 1; }
fi

step "emu and simee"
if ! command -v cargo >/dev/null; then
  curl -sSfL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi
if [ "${WAIT_FIX:-0}" = 1 ]; then git apply scripts/bench/wait-for-mapping.patch; fi
git diff --stat
cargo build --locked --release -p simee-emu -p simee
cargo build --locked --release -p simee-emu-gfxstream --example renderer_caps
emu=target/release/emu
"$emu" -provision 36 -tag default -abi x86_64
"$emu" -provision-renderer
"$emu" -accel-check

step "gfxstream simee-2026.12.13"
google=$(find "$ANDROID_HOME/simee/renderer" -maxdepth 2 -type d -name lib64 | sort | tail -1)
tag=simee-2026.12.13 name=gfxstream-backend-simee-2026.12.13-linux-x86_64
# RENDERER_OLD_TGZ and RENDERER_NEW_TGZ: two renderer builds to compare, in place of that release.
if [ -n "${RENDERER_NEW_TGZ:-}" ]; then
  for arm in old new; do
    tgz=RENDERER_${arm^^}_TGZ
    mkdir -p "$work/unpacked-$arm"
    tar -xzf "${!tgz}" -C "$work/unpacked-$arm"
    scripts/bench/renderer-compare.sh overlay "$google" "$(find "$work/unpacked-$arm" -mindepth 1 -maxdepth 1 -type d | head -1)" "$work/$arm"
    sha256sum "$work/$arm/lib64/libgfxstream_backend.so"
  done
elif [ ! -d "$work/new/lib64" ]; then
  curl -sSfLo "$work/$name.tar.gz" "https://github.com/auto-mobile-oss/gfxstream/releases/download/$tag/$name.tar.gz"
  echo "2841355602be67c958a458e8b358747007de83f4e8cde87ec25e861d2b4c733d  $work/$name.tar.gz" | sha256sum -c
  mkdir -p "$work/unpacked"
  tar -xzf "$work/$name.tar.gz" -C "$work/unpacked"
  scripts/bench/renderer-compare.sh overlay "$google" "$work/unpacked/$name" "$work/new"
fi

mesa=()
if [ -n "$lavapipe" ]; then
  mkdir -p "$work/pinned"
  cp -a "$work/new/lib64" "$work/pinned/lib64"
  for f in libvulkan_lvp.so lvp_icd.json; do
    cp --remove-destination "$lavapipe/lib64/vulkan/$f" "$work/pinned/lib64/vulkan/$f"
  done
  mesa=(--mesa "$work/pinned/lib64")
  if [ -d "$work/old/lib64" ]; then
    mkdir -p "$work/pinned-old"
    cp -a "$work/old/lib64" "$work/pinned-old/lib64"
    for f in libvulkan_lvp.so lvp_icd.json; do
      cp --remove-destination "${lavapipe_old:-$lavapipe}/lib64/vulkan/$f" "$work/pinned-old/lib64/vulkan/$f"
    done
    if [ -n "$lavapipe_old" ]; then
      mkdir -p "$work/pinned-mid"
      cp -a "$work/new/lib64" "$work/pinned-mid/lib64"
      for f in libvulkan_lvp.so lvp_icd.json; do
        cp --remove-destination "$lavapipe_old/lib64/vulkan/$f" "$work/pinned-mid/lib64/vulkan/$f"
      done
      export MESA_MID=$work/pinned-mid/lib64
    fi
    mesa+=(--mesa-old "$work/pinned-old/lib64")
  fi
  cat "$lavapipe/BUILD-INFO.json" "$work/pinned/lib64/vulkan/lvp_icd.json"
  sha256sum "$work"/{new,pinned*}/lib64/vulkan/libvulkan_lvp.so | tee "$out/lavapipe.sha256"
  sha256sum "$work"/pinned*/lib64/libgfxstream_backend.so | tee "$out/renderer.sha256"
fi

step "the renderer alone on $manifest"
for mode in default DmaBuf; do
  features=""
  [ "$mode" = default ] || features="VulkanExternalMemoryMode:$mode"
  rc=0
  EMU_TRIAL_VK_MANIFEST=$manifest EMU_RENDERER_FEATURES=$features timeout 120 \
    target/release/examples/renderer_caps -emu "$work/new/lib64" >"$out/renderer-$mode.txt" 2>&1 || rc=$?
  echo "renderer alone, $mode memory: exit $rc"
  tail -4 "$out/renderer-$mode.txt"
done

step "Android on it, against SwiftShader"
ulimit -c unlimited
echo 0x31 >/proc/self/coredump_filter # no shared memory: the guest's RAM
mkdir -p "$work/cores"
sudo sysctl -qw "kernel.core_pattern=$work/cores/%e.%p"
rc=0
GOOGLE_LIB64="$google" BOOT_TIMEOUT=240 scripts/bench/fork-renderer-trial.sh --old "$work/$([ -d "$work/old/lib64" ] && echo old || echo new)/lib64" --new "$work/new/lib64" --gpu "$manifest" ${mesa[@]+"${mesa[@]}"} \
  --rounds "$rounds" --no-quiet-gate --out bench/results || rc=$?
n=0
for c in "$work"/cores/*; do
  [ -f "$c" ] && [ "$n" -lt 3 ] || continue
  n=$((n + 1))
  timeout 300 gdb -batch -ex bt "$emu" "$c" >"$out/$(basename "$c").gdb.txt" 2>&1 || true
  grep -E '^#|SIG' "$out/$(basename "$c").gdb.txt" | head -20 || true
done
tar -czf "$work/results.tar.gz" bench/results
step "done (trial exit $rc): $work/results.tar.gz"
