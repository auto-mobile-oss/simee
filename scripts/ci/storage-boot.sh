#!/usr/bin/env bash
# One device, booted where storage options put it (#5611, #5612, #5613, #5614):
#
#   scripts/ci/storage-boot.sh <simee> <output dir>
#
# Linux with KVM, root through sudo, and ANDROID_HOME with an API 36 image.
#   1. Every directory simee has an option for is redirected. The device is made, booted, written to and shut
#      down, and nothing may appear in the home, temporary and runtime directories but what other tools own.
#   2. Android's own tools see the same devices as simee: `adb` the running one, `avdmanager` (in the SDK, with
#      ANDROID_AVD_HOME as docs/api.md says) simee's, and simee and `emu` the one `avdmanager` makes (#5612).
#   3. `simee relocate` moves it to a volume of its own with XFS, then to one with exFAT, which has no holes,
#      sockets or private files. On each it boots with its data, and nothing is left where it was.
set -euo pipefail
simee=$(realpath "${1:?simee}") out=${2:?output dir}
mkdir -p "$out"
out=$(realpath "$out")
adb=${ANDROID_HOME:?}/platform-tools/adb
work=$(mktemp -d "${RUNNER_TEMP:-/tmp}/storage.XXXXXX")
fail() {
  echo "::error::$1"
  exit 1
}
volumes=()
cleanup() {
  cp "$work"/*/*/one.avd/simee/emu.log "$out/" 2>/dev/null || true
  "$simee" shutdown one 2>/dev/null || true
  "$adb" kill-server 2>/dev/null || true
  for v in "${volumes[@]}"; do sudo umount "$v" || true; done
}
trap cleanup EXIT

mkdir -p "$work"/{home,tmp,xdg,dirs/avd}
chmod 700 "$work/xdg"
export HOME=$work/home TMPDIR=$work/tmp XDG_RUNTIME_DIR=$work/xdg
unset XDG_STATE_HOME XDG_CACHE_HOME XDG_CONFIG_HOME
export SIMEE_STATE_DIR=$work/dirs/state SIMEE_CACHE_DIR=$work/dirs/cache SIMEE_DOWNLOAD_DIR=$work/dirs/downloads
export SIMEE_RUN_DIR=$work/dirs/run SIMEE_AVD_DIR=$work/dirs/avd SIMEE_ANDROID_SDK_DIR=$ANDROID_HOME
unset ANDROID_AVD_HOME ANDROID_USER_HOME ANDROID_SDK_ROOT
touch "$work/start"

# What other tools read at a fixed place, or adb writes: docs/api.md, "Directories".
theirs() {
  grep -vE \
    -e "^$HOME/\.android(/(adbkey|adbkey\.pub|adb\.[0-9]+)?)?$" \
    -e "^$HOME/\.emulator_console_auth_token$" \
    -e "^$HOME/Library(/Caches(/TemporaryItems(/avd(/running(/pid_[0-9]+\.ini)?)?)?)?)?$" \
    -e "^$XDG_RUNTIME_DIR/avd(/running(/pid_[0-9]+\.ini)?)?$" \
    -e "^$TMPDIR/adb\.[0-9]+\.log$" || true
}
# strays WHEN: fails on anything of simee's outside its directories.
strays() {
  find "$HOME" "$TMPDIR" "$XDG_RUNTIME_DIR" -mindepth 1 | sort >"$out/outside-$1.txt"
  # The machine's own temporary directory too: what this user made there since the start.
  find /tmp -mindepth 1 -user "$(id -u)" -newer "$work/start" -not -path "$work*" 2>/dev/null | sort >>"$out/outside-$1.txt" || true
  theirs <"$out/outside-$1.txt" >"$out/strays-$1.txt"
  [ ! -s "$out/strays-$1.txt" ] || {
    cat "$out/strays-$1.txt"
    fail "$1: simee wrote outside the directories it was given"
  }
}
serial() { "$adb" devices | sed -n 's/^\(emulator-[0-9]*\).*/\1/p'; }
sh_in() { "$adb" -s "$(serial)" shell "$@" | tr -d '\r'; }

# has WHAT NAME COMMAND...: the command's output names it.
has() {
  local what=$1 name=$2 got
  shift 2
  got=$("$@" 2>&1) || fail "$what failed: $got"
  grep -qw -- "$name" <<<"$got" || fail "$what doesn't show $name: $got"
}
# In a home of its own: what these tools write there isn't simee's.
tools() {
  local manager=$ANDROID_HOME/cmdline-tools/latest/bin/avdmanager home=$work/tools-home
  mkdir "$home"
  # Java's performance file would be in /tmp, whatever TMPDIR says.
  local theirs=(env HOME="$home" ANDROID_AVD_HOME="$SIMEE_AVD_DIR" JAVA_TOOL_OPTIONS=-XX:-UsePerfData "$manager")
  has "adb devices" "$(serial)" "$adb" devices
  has "avdmanager list avd" "Name: one" "${theirs[@]}" list avd
  has "avdmanager list avd" "$SIMEE_AVD_DIR/one.avd" "${theirs[@]}" list avd
  "${theirs[@]}" create avd -n theirs \
    -k "system-images;android-36;google_apis;x86_64" -d pixel_7 </dev/null
  has "simee list" theirs "$simee" list
  has "emu -list-avds" theirs "$(dirname "$simee")/emu" -list-avds
  has "emu -list-avds" one "$(dirname "$simee")/emu" -list-avds
  "$simee" delete theirs
  [ ! -e "$SIMEE_AVD_DIR/theirs.avd" ] || fail "simee left files of the AVD that avdmanager made"
}

"$simee" create one --platform android --system-image 36 --ram-mb 2048
"$simee" boot one --timeout 300
sh_in "settings put global simee_storage kept"
"$simee" screenshot one "$out/first.png"
strays running
tools
# Android writes a changed setting to its file up to 2 s later. The file is written right before the shutdown,
# with no `sync`: that it lasts is simee's to see to.
sleep 3
sh_in "echo kept >/data/local/tmp/storage"
"$simee" shutdown one
strays stopped
for d in state cache run; do
  [ -n "$(find "$work/dirs/$d" -type f -print -quit)" ] || echo "::notice::nothing was written to the $d directory"
done
{
  echo "| Where | File system | The device |"
  echo "|---|---|---|"
  echo "| redirected directories | $(stat -f -c %T "$SIMEE_AVD_DIR") | made and booted; nothing written elsewhere; adb and avdmanager see it |"
} | tee "$out/table.md"

# moved NAME MKFS...: to a new volume, and up there with its data.
moved() {
  local name=$1 from=$SIMEE_AVD_DIR options=""
  shift
  truncate -s 24G "$work/$name.img"
  "$@" "$work/$name.img" >/dev/null
  mkdir "$work/$name"
  [ "$name" != exfat ] || options=",uid=$(id -u),gid=$(id -g)"
  sudo mount -o "loop$options" "$work/$name.img" "$work/$name"
  volumes+=("$work/$name")
  [ "$name" = exfat ] || sudo chown "$(id -u):$(id -g)" "$work/$name"
  "$simee" relocate one "$work/$name/avd" --run --json >"$out/relocate-$name.json"
  [ -z "$(find "$from" -name 'one.*')" ] || fail "$name: something of the device was left behind"
  export SIMEE_AVD_DIR=$work/$name/avd
  "$simee" boot one --timeout 600 || fail "$name: the device didn't boot"
  local setting file
  setting=$(sh_in settings get global simee_storage) file=$(sh_in cat /data/local/tmp/storage)
  [ "$setting/$file" = kept/kept ] || fail "$name: the device lost data: the setting is '$setting', the file '$file'"
  "$simee" screenshot one "$out/$name.png"
  "$simee" shutdown one
  strays "$name"
  echo "| moved to a volume of its own | $name, $(du -sh "$SIMEE_AVD_DIR" | cut -f1) taken | booted with its data |" | tee -a "$out/table.md"
}
moved xfs mkfs.xfs -q
moved exfat mkfs.exfat
