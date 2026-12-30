#!/usr/bin/env bash
# Trial only (#210): container-prepare.sh ROOTFS ROOT_UID. Changes an unpacked Redroid so that its packages come up without
# loop devices: unpacks every APEX under /simee/apex, and preloads container-apexshim.c into apexd. Needs sudo and an NDK.
set -euo pipefail
rootfs=$1 uid=$2
here=$(cd "$(dirname "$0")" && pwd)
sudo test -e "$rootfs/simee/done" && exit 0
ndk=${ANDROID_NDK_LATEST_HOME:-$ANDROID_NDK_HOME}
work=$(mktemp -d)
"$ndk"/toolchains/llvm/prebuilt/linux-x86_64/bin/clang --target="$(uname -m)-linux-android35" -O2 -Wall -Werror -shared -fPIC \
  -Wl,-soname,libsimee_apexshim.so -o "$work/shim.so" "$here/container-apexshim.c"
sudo install -m 644 "$work/shim.so" "$rootfs/system/lib64/libsimee_apexshim.so"
sudo mkdir -p "$rootfs/simee/apex" "$work/mnt"
while IFS= read -r apex; do
  to=$rootfs/simee/apex${apex#"$rootfs"}
  sudo unzip -q -o -j "$apex" apex_payload.img -d "$work"
  sudo mount -o loop,ro "$work/apex_payload.img" "$work/mnt"
  sudo mkdir -p "$to"
  sudo cp -a "$work/mnt/." "$to/"
  sudo umount "$work/mnt"
done < <(sudo find "$rootfs"/{system,system_ext,product,vendor}/apex -maxdepth 1 -name '*.apex' 2>/dev/null)
# The container's ids are the host's from ROOT_UID up. chown drops file capabilities; none are expected in an APEX.
sudo python3 -I - "$rootfs/simee" "$uid" <<'PY'
import os, sys
top, base = sys.argv[1], int(sys.argv[2])
for d, dirs, files in os.walk(top):
    for p in [d] + [os.path.join(d, f) for f in files] + [os.path.join(d, x) for x in dirs if os.path.islink(os.path.join(d, x))]:
        s = os.lstat(p)
        os.lchown(p, s.st_uid + base, s.st_gid + base)
        if not os.path.islink(p):
            os.chmod(p, s.st_mode & 0o7777)
PY
sudo sed -i '/^service apexd/a\    setenv LD_PRELOAD /system/lib64/libsimee_apexshim.so' "$rootfs/system/etc/init/apexd.rc"
sudo chown "$uid:$uid" "$rootfs/system/lib64/libsimee_apexshim.so"
sudo cat "$rootfs/system/etc/init/apexd.rc"
sudo grep -rnE 'reboot_on_failure|bpfloader|netbpfload' "$rootfs"/{system,vendor}/etc/init || true
# Limits above the user's own, which only the host's root may give: init doesn't start a service that asks for one.
sudo grep -rnE '^[[:space:]]+rlimit ' "$rootfs"/{system,vendor}/etc/init || true
sudo find "$rootfs"/{system,vendor}/etc/init -name '*.rc' -exec sed -i -E '/^[[:space:]]+rlimit /d' {} +
# Loading BPF programs is the host root's too. This only says they are loaded, to see what misses them.
sudo sed -n '/^service/,$p' "$rootfs/system/etc/init/netbpfload.rc" | grep -vE '^[[:space:]]*#'
sudo tee "$rootfs/system/etc/init/netbpfload.rc" >/dev/null <<'RC'
service bpfloader /system/bin/setprop bpf.progs_loaded 1
    user root
    oneshot
    disabled
RC
sudo touch "$rootfs/simee/done"
sudo du -sh "$rootfs/simee"
