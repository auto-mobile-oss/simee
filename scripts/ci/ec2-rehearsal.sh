#!/usr/bin/env bash
# Tries scripts/ec2/on-instance.sh without EC2 (#5619): scripts/ci/ec2-rehearsal.sh <dir of simee and emu> <output dir>
#
# Linux with KVM and systemd, root through sudo, on a machine that is thrown away. Loop devices are the volumes,
# scripts/ci/spot-metadata.py gives the notice, and the "next instance" is a new home with the same volume mounted
# again. What only EC2 has stays untried: its devices' names, its own notice, and the end of the machine.
set -euo pipefail
programs=$(realpath "${1:?dir of simee and emu}") out=${2:?output dir}
mkdir -p "$out"
out=$(realpath "$out")
work=$(mktemp -d "${RUNNER_TEMP:-/tmp}/ec2.XXXXXX")
export SIMEE_EC2_ROOT=$work/mnt
unset ANDROID_HOME ANDROID_SDK_ROOT SIMEE_STATE_DIR ANDROID_AVD_HOME
fail() {
  echo "::error::$1"
  exit 1
}
device() {
  truncate -s "$2" "$work/$1.img"
  sudo losetup --find --show "$work/$1.img"
}
# instance NAME WORDS...: on-instance.sh with a home of its own.
instance() {
  local home=$work/$1
  shift
  if [ ! -d "$home" ]; then
    mkdir -p "$home/bin" "$home/tree/scripts/ci" "$home/tree/packaging"
    cp "$programs/simee" "$programs/emu" "$home/bin/"
    cp scripts/ec2/on-instance.sh "$home/tree/"
    cp scripts/ci/shutdown-all.sh "$home/tree/scripts/ci/"
    cp -R packaging/systemd "$home/tree/packaging/"
  fi
  HOME=$home "$home/tree/on-instance.sh" "$@"
}
ssd=$(device ssd 40G) nvme=$(device nvme 30G)
trap 'cp -R "$work/first/out" "$out/first" || true; cp -R "$work/second/out" "$out/second" || true' EXIT

instance first prepare "ssd=$ssd" "nvme=$nvme"
instance first measure nvme 2 1
"$SIMEE_EC2_ROOT/nvme/sdk/platform-tools/adb" kill-server || true
sudo umount "$SIMEE_EC2_ROOT/nvme"
sudo losetup -d "$nvme"
rm "$work/nvme.img"
python3 -I scripts/ci/spot-metadata.py "$work/notice" 2>"$out/metadata.log" &
metadata=$!
sudo mkdir -p /etc/systemd/system/simee-spot.service.d
sudo tee /etc/systemd/system/simee-spot.service.d/test.conf >/dev/null <<'EOF'
[Service]
Environment=SIMEE_SPOT_METADATA=http://127.0.0.1:8169
EOF
instance first arm 2
instance first watch >"$out/watch.log" 2>&1 &
watch=$!
sleep 3
echo '{"action": "terminate", "time": "2026-01-01T00:02:00Z"}' >"$work/notice"
for _ in $(seq 120); do
  [[ ! $(systemctl is-active simee-devices.service) =~ ^(inactive|failed)$ ]] || break
  sleep 1
done
sleep 2
kill "$watch" "$metadata"
cat "$out/watch.log"
grep -q '2 devices run' "$out/watch.log" || fail "the watch didn't see the devices run"
grep -q ' 0 devices run' "$out/watch.log" || fail "the watch didn't see them stop"
# Its server holds the volume, and the first home's key.
"$SIMEE_EC2_ROOT/ssd/sdk/platform-tools/adb" kill-server || true
sudo umount "$SIMEE_EC2_ROOT/ssd"
instance second prepare "ssd=$ssd"
instance second takeover 2
echo "Two devices moved to the next instance with what was written before the notice." | tee "$out/table-ec2.md"
