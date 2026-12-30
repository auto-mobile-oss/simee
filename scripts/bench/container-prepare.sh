#!/usr/bin/env bash
# Trial only (#210): container-prepare.sh ROOTFS ROOT_UID. Unpacks every APEX of an unpacked Redroid under its /simee/apex,
# for container-supervisor.c to bind instead of a loop device. Needs sudo.
set -euo pipefail
rootfs=$1 uid=$2
sudo test -e "$rootfs/simee/done" && exit 0
work=$(mktemp -d)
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
sudo touch "$rootfs/simee/done"
