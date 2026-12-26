#!/usr/bin/env bash
# simee's own x86-64 CPU against the patched QEMU, in use, on a Linux machine without KVM: everything from a fresh checkout,
# with one command. Made for a Hive worker (Ubuntu 22.04, 4 vCPUs, 16 GB, 40 GB free), as root or with sudo.
#
#   .github/x86-use/hive.sh start PART   start PART in the background; it goes on when the shell that started it ends
#   .github/x86-use/hive.sh wait PART    wait up to 9 minutes for its end and print its last lines; 0 once it is done
#   .github/x86-use/hive.sh PART         the same as start, in the foreground
#   .github/x86-use/hive.sh table PART   the table and the records again, from what is there
#
# PART is boot, ui, work (each: QEMU, simee's own CPU as shipped, and with copied blocks; 3 rounds) or pulls (transfers with 1 vCPU,
# without QEMU; 8 rounds), or access (#5367: the boots and `adb push` of two commits of simee's own CPU, without QEMU; 8 rounds, then one
# boot of each that counts and isn't timed; needs none of the other builds). One at a time on a machine. A second start goes on where the first one stopped: steps that are done and rounds
# that are finished stay. Everything is below $X86_HIVE_DIR (~/x86-hive): progress-PART.log, whose last line is `HIVE DONE <exit code>`,
# and out/PART with table.md, check.txt, records/, boots.tsv and samples.tsv.
#
# Between `start` and the end, leave the machine alone: every boot waits for scripts/bench/quiet.sh's gate, and a host that doesn't get quiet
# ends the run. Which rows count, and when an arm is faster, stands at the top of .github/x86-use.py and was fixed before the first run.
#
# ROUNDS=N changes the number of rounds, which a published result needs 3 of. ARMS="qemu soft" leaves arms out.
set -euo pipefail

# What is compared. `soft` is also the build that starts QEMU.
SOFT=a6bcd51aa656abdc0f31546b9cd8162cb3f66b28   # work/4841-soft-default: the switch, what users get
COPIES=8e9917b36b86864af40f7126645dbec59caa2483 # work/4837-copies
# For `access`: main, and work/5367-device-access, which has that main merged in.
BASE=ea98abeb727b6832badc5d49567445efeeb32674
HEAD=059f43cac616152cb94cedaed7fbd34cc00bdbdc
# The guest's load programs (run 51953754805, `use-more`) and the apps (run 51797311094, `ondevice-android-apks`).
FILES=refs/x86-hive/files
REPO=https://github.com/auto-mobile-oss/simee.git

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
work=${X86_HIVE_DIR:-$HOME/x86-hive}
command=${1:-}
case $command in
  start | wait | table) part=${2:-} ;;
  *) part=$command command=run ;;
esac
maker=soft
case $part in
  access) arms="soft-base soft-head" rounds=8 maker=soft-base ;;
  boot | ui | work) arms="qemu soft soft-copies" rounds=3 ;;
  pulls) arms="soft soft-copies" rounds=8 ;;
  *)
    awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"
    exit 2
    ;;
esac
log=$work/progress-$part.log
mkdir -p "$work"

case $command in
  start)
    if pid=$(cat "$work/running" 2>/dev/null) && grep -q hive.sh "/proc/$pid/cmdline" 2>/dev/null; then
      echo "already running (pid $pid): $(tail -n 1 "$work"/progress-*.log)"
      exit 1
    fi
    rm -f "$work/running"
    setsid nohup "$0" "$part" >/dev/null 2>&1 </dev/null &
    echo "started $part: $log"
    exit 0
    ;;
  wait)
    for _ in $(seq 27); do
      if [[ $(tail -n 1 "$log" 2>/dev/null) == 'HIVE DONE'* ]]; then
        tail -n 6 "$log"
        exit 0
      fi
      sleep 20
    done
    tail -n 2 "$log"
    echo "not done yet: run the same command again"
    exit 1
    ;;
  *) ;;
esac

if [ "$command" = run ]; then
  exec 9>"$work/lock"
  flock -n 9 || {
    echo "another part is running here: $(cat "$work/running")" >&2
    exit 1
  }
  echo $$ >"$work/running"
  # A pipe to `tee` could lose the last line: the file is written directly.
  echo "--- $(date -u +%FT%TZ) $part" >>"$log"
  exec >>"$log" 2>&1
  ended() {
    local code=$?
    trap - EXIT
    rm -f "$work/running"
    if [ "$code" != 0 ] && [ -n "$building" ]; then tail -n 30 "$building"; fi
    echo "HIVE DONE $code"
    exit "$code"
  }
  building=
  trap ended EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
fi

say() { echo "[$(date +%H:%M:%S)] $*"; }
fail() {
  say "FAILED: $*"
  exit 1
}
sudo=()
[ "$(id -u)" = 0 ] || sudo=(sudo -n)

export ANDROID_HOME=$work/sdk ANDROID_SDK_ROOT=$work/sdk ANDROID_AVD_HOME=$work/avd
export RUNNER_TEMP=$work/tmp USE_DIR=$work
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 EMU_TIMEOUT_MULTIPLIER=10
mkdir -p "$ANDROID_HOME" "$ANDROID_AVD_HOME" "$RUNNER_TEMP" "$work/done" "$work/bins" "$work/apks"

# step NAME COMMAND...: runs it unless an earlier start finished it. Not in an `if`, so that a failing line ends the run.
step() {
  local name=$1
  shift
  if [ -e "$work/done/$name" ]; then return; fi
  say "$name"
  "$@"
  touch "$work/done/$name"
}

packages() {
  local list=(build-essential pkg-config clang cmake nasm git curl ca-certificates xz-utils unzip python3 util-linux
    libx11-6 libxcb1 libpulse0 libgl1 libxkbfile1 libx11-xcb1)
  "${sudo[@]}" env DEBIAN_FRONTEND=noninteractive apt-get update -q >"$work/apt.log" 2>&1 || true
  "${sudo[@]}" env DEBIAN_FRONTEND=noninteractive apt-get install -yq --no-install-recommends "${list[@]}" >>"$work/apt.log" 2>&1 ||
    fail "apt-get install: $(tail -n 5 "$work/apt.log")"
}

files() {
  git -C "$root" fetch -q --depth 1 "$REPO" "$FILES"
  git -C "$root" archive FETCH_HEAD | tar -x -C "$RUNNER_TEMP"
  (cd "$RUNNER_TEMP/files" && sha256sum -c --quiet "$root/.github/x86-use/files.sha256")
  mv "$RUNNER_TEMP/files"/*.apk "$work/apks/"
  mv "$RUNNER_TEMP/files"/{load,load.dex,libfresh.so} "$work/bins/"
}

# build NAME COMMIT PACKAGES...: `dist` builds from a tree and a target folder of their own, which go when they are done.
build() {
  local name=$1 commit=$2 tree=$work/src-$1
  shift 2
  export PATH=${CARGO_HOME:-$HOME/.cargo}/bin:$PATH
  if ! command -v rustup >/dev/null; then
    curl -fsSL --retry 3 https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain none
  fi
  rm -rf "$tree" "$work/target"
  git -C "$root" worktree prune
  git -C "$root" fetch -q --depth 1 "$REPO" "$commit"
  git -C "$root" worktree add -q --force --detach "$tree" "$commit"
  # The toolchain that the tree's rust-toolchain.toml names. A failing build ends the run by `set -e`.
  building=$work/build-$name.log
  (
    cd "$tree"
    rustup toolchain install --profile minimal "$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)"
    export CARGO_TARGET_DIR=$work/target
    cargo build --locked --profile dist "$@"
    if [ "$name" = soft ]; then cargo build --locked --profile dist -p simee-api --example input_latency; fi
  ) >"$building" 2>&1
  building=
  if [ "$name" = soft ]; then
    cp "$work/target/dist/emu" "$work/target/dist/simee" "$work/target/dist/examples/input_latency" "$work/bins/"
  else
    cp "$work/target/dist/emu" "$work/bins/emu-$name"
    # Which name this tree's emu has for simee's own board.
    if grep -q 'Pick::Soft' "$tree/apps/emu/src/software.rs"; then
      echo native
    elif grep -q '"EMU_X86_BOARD=qemu runs"' "$tree/apps/emu/src/software.rs"; then
      echo soft
    else echo native; fi >"$work/bins/emu-$name.board"
  fi
  echo "$name = $commit" >>"$work/bins/builds"
  git -C "$root" worktree remove --force "$tree"
  rm -rf "$work/target"
}

# For `access`: the image and each build's own renderer, and no QEMU. The arms that count are the same programs by another name.
provision_access() {
  local a
  EMU_X86_BOARD=native EMU_X86_CPU=soft "$work/bins/emu-base" -provision 36 -tag default -abi x86_64 -no-renderer
  for a in base head; do
    "$work/bins/emu-$a" -provision-renderer
    cp "$work/bins/emu-$a" "$work/bins/emu-count-$a"
    cp "$work/bins/emu-$a.board" "$work/bins/emu-count-$a.board"
  done
  rm -rf "$ANDROID_AVD_HOME/bench.avd" "$ANDROID_AVD_HOME/bench.virgin"
  EMU_X86_BOARD=native EMU_X86_CPU=soft "$work/bins/emu-base" -create-avd bench -sysdir system-images/android-36/default/x86_64 -no-golden -cores 4 -memory 2048 -lcd 720x1280@320
  mv "$ANDROID_AVD_HOME/bench.avd" "$ANDROID_AVD_HOME/bench.virgin"
}

provision() {
  local emu
  EMU_X86_BOARD=qemu "$work/bins/emu" -provision 36 -tag default -abi x86_64 -accel off
  compgen -G "$ANDROID_HOME/simee/qemu/*/bin/qemu-system-x86_64" >/dev/null || fail "the patched QEMU isn't there"
  for emu in "$work"/bins/emu "$work"/bins/emu-copies; do "$emu" -provision-renderer; done
  # What the runs on GitHub's runners had too.
  "$work/bins/emu" -provision-package 'build-tools;36.0.0'
  "$work/bins/emu" -provision-package 'platforms;android-36'
  rm -rf "$ANDROID_AVD_HOME/bench.avd" "$ANDROID_AVD_HOME/bench.virgin"
  "$work/bins/emu" -create-avd bench -sysdir system-images/android-36/default/x86_64 -no-golden -cores 4 -memory 2048 -lcd 720x1280@320
  mv "$ANDROID_AVD_HOME/bench.avd" "$ANDROID_AVD_HOME/bench.virgin"
}

SETTINGS=$(printf '{"arms": "%s", "rounds": "%s", "windows": "", "loads": "", "gate": "yes", "prepare": "%s"}' "${ARMS:-$arms}" "${ROUNDS:-$rounds}" "$maker")
export SETTINGS
cd "$root"
if [ "$command" = table ]; then exec python3 -B .github/x86-use.py table "$part"; fi

say "$part on $(uname -r), $(nproc) CPUs, $(free -g | awk '/^Mem/ { print $2 }') GB, $(df -BG --output=avail "$work" | tail -n 1 | tr -d ' ') free; tree $(git rev-parse HEAD)"
[ "$(uname -m)" = x86_64 ] || fail "this needs an x86-64 host"
[ ! -e /dev/kvm ] || say "this host has /dev/kvm: its rights are taken away for each boot"
if [ ! -e "$work/done/provision" ] && [ ! -e "$work/done/provision-access" ] && [ "$(df -BG --output=avail "$work" | tail -n 1 | tr -dc 0-9)" -lt 25 ]; then fail "less than 25 GB free"; fi

step packages packages
step files files
if [ "$part" = access ]; then
  step build-base build base "$BASE" -p simee-emu
  step build-head build head "$HEAD" -p simee-emu
  step provision-access provision_access
else
  step build-soft build soft "$SOFT" -p simee-emu -p simee
  step build-copies build copies "$COPIES" -p simee-emu
  step provision provision
fi
"$ANDROID_HOME/platform-tools/adb" start-server >/dev/null 2>&1 9>&-

say "measuring: $SETTINGS"
# Whoever waits for this run is not a foreign process.
BENCH_QUIET_ALLOW_PIDS="$$ ${BENCH_QUIET_ALLOW_PIDS:-}" python3 -B -u .github/x86-use.py "$part"
if [ "$part" = access ]; then
  SETTINGS=$(printf '{"arms": "soft-count-base soft-count-head", "rounds": "1", "windows": "", "loads": "", "gate": "no", "prepare": "%s"}' "$maker") \
    python3 -B -u .github/x86-use.py counted
  python3 -B .github/x86-use.py table access
fi
say "the results: $work/out/$part (table.md, check.txt, boots.tsv, records/)"
