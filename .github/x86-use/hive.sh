#!/usr/bin/env bash
# simee's own x86-64 CPU against the patched QEMU, in use, on a Linux machine without KVM: everything from a fresh checkout,
# with one command. Made for a Hive worker (Ubuntu 22.04, 4 vCPUs, 16 GB, 40 GB free), as root or with sudo.
#
#   .github/x86-use/hive.sh start PART   start PART in the background; it goes on when the shell that started it ends
#   .github/x86-use/hive.sh wait PART    wait up to 9 minutes for its end and print its last lines; 0 once it is done
#   .github/x86-use/hive.sh PART         the same as start, in the foreground
#   .github/x86-use/hive.sh table PART   the table and the records again, from what is there
#   .github/x86-use/hive.sh build PART   only what PART needs built, in the foreground: for a machine that measures nothing itself
#
# .github/workflows/x86-use-github.yml runs boot, ui and work on GitHub's runners: one job builds, and each part has a job of its own.
#
# PART is boot, ui, work (each: QEMU, simee's own CPU as shipped, and with copied blocks; 3 rounds) or pulls (transfers with 1 vCPU,
# without QEMU; 8 rounds). Four more are about something else:
#   transfers   what copied blocks do to transfers, as `pulls`, but with builds that differ by them alone, and with main built twice; 8 rounds,
#           and then what emu counts in the pulls. answer.md has the answer
#   check   what work/4837-check-links gains in a first boot whose blocks' first 3 runs are compared with the interpreter
#           (EMU_X86_CHECK=3), against the commit it starts from; 3 rounds
#   unpatched   QEMU 11.1.3 as its release is against the same with simee's patches, both built here by scripts/qemu-build.sh: both boots, idle,
#           launcher swipes; 3 rounds
#   stock   the SDK emulator's own `-accel off` beside QEMU and simee's own CPU, both boots; 3 rounds
#
# One at a time on a machine. Each part makes the guest's disks anew, and a part whose disks another one has replaced since doesn't go on: finish
# one before the next. A second start goes on where the first one stopped: steps that are done and rounds that are finished stay.
# boot, ui, work, stock, unpatched and transfers run an arm's round again in which the host's other guests took too much, up to 6 times and after pauses
# of 10 to 30 minutes. `HIVE DONE 3`: one had all 6, so the host is too noisy, and another start changes nothing.
#
# Everything is below $X86_HIVE_DIR (~/x86-hive): progress-PART.log, whose last line is `HIVE DONE <exit code>`, and out-steal/PART (out/PART for pulls and check) with
# table.md, check.txt, records/, boots.tsv and samples.tsv.
#
# Between `start` and the end, leave the machine alone: every boot waits for scripts/bench/quiet.sh's gate, and a host that doesn't get quiet
# ends the run. Which rows count, and when an arm is faster, stands at the top of .github/x86-use.py and was fixed before the first run.
#
# ROUNDS=N changes the number of rounds, which a published result needs 3 of. ARMS="qemu soft" leaves arms out. The first start fixes both:
# give the same ones to every later start.
set -euo pipefail

# What is compared. `soft` is also the build that starts QEMU.
SOFT=a6bcd51aa656abdc0f31546b9cd8162cb3f66b28   # work/4841-soft-default: the switch, what users get
COPIES=8e9917b36b86864af40f7126645dbec59caa2483 # work/4837-copies, which work/4837-check-links starts from
MAIN=4e7f11803dab7886ab4a7c044688aff9ee85abfd   # main as it was merged into COPIES: they differ by the copied blocks alone
LINKS=e1d094382222d6a7fded0c8a483ea89495746d6a  # work/4837-check-links
# The guest's load programs (run 51953754805, `use-more`) and the apps (run 51797311094, `ondevice-android-apks`).
FILES=refs/x86-hive/files
REPO=https://github.com/auto-mobile-oss/simee.git

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
work=${X86_HIVE_DIR:-$HOME/x86-hive}
command=${1:-}
case $command in
  start | wait | table | build) part=${2:-} ;;
  *) part=$command command=run ;;
esac
case $part in
  boot | ui | work) arms="qemu soft soft-copies" rounds=3 ;;
  pulls) arms="soft soft-copies" rounds=8 ;;
  transfers) arms="soft-main soft-copies soft-again" rounds=8 maker=soft-main ;;
  check) arms="soft-base soft-links" rounds=3 ;;
  stock) arms="stock qemu soft" rounds=3 ;;
  unpatched) arms="qemu-unpatched qemu-built" rounds=3 ;;
  *)
    awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"
    exit 2
    ;;
esac
case $part in pulls | check) out="out" ;; *) out="out-steal" ;; esac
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
        tail -n 3 "$log"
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

if [ "$command" = run ] || [ "$command" = build ]; then
  exec 9>"$work/lock"
  flock -n 9 || {
    echo "another part is running here: $(cat "$work/running")" >&2
    exit 1
  }
  echo $$ >"$work/running"
  # A pipe to `tee` could lose the last line: the file is written directly.
  echo "--- $(date -u +%FT%TZ) $part" >>"$log"
  # A job on GitHub has a log of its own.
  [ "${GITHUB_ACTIONS:-}" = true ] || exec >>"$log" 2>&1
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
  # What the SDK emulator's programs link to beside these.
  if [ "$part" = stock ]; then list+=(libnss3 libnspr4 libasound2 libxcomposite1 libxcursor1 libxdamage1 libxi6 libxtst6 libxkbcommon0 libdbus-1-3 libsm6 libice6); fi
  if [ "$part" = unpatched ]; then list+=(ninja-build patch python3-venv python3-tomli libglib2.0-dev libpixman-1-dev libslirp-dev); fi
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
    if [ -e "$work/target/dist/simee" ]; then cp "$work/target/dist/simee" "$work/bins/"; fi
    # Which name this tree's emu has for simee's own board.
    if grep -q 'Pick::Soft' "$tree/apps/emu/src/software.rs"; then
      echo native
    elif grep -q '"EMU_X86_BOARD=qemu runs"' "$tree/apps/emu/src/software.rs"; then
      echo soft
    else echo native; fi >"$work/bins/emu-$name.board"
  fi
  if [ -e "$work/bins/builds" ]; then sed -i "/^$name = /d" "$work/bins/builds"; fi
  echo "$name = $commit" >>"$work/bins/builds"
  git -C "$root" worktree remove --force "$tree"
  rm -rf "$work/target"
}

# provision EMU...: the image and an AVD that never ran, by the first one, and each one's own renderer.
provision() {
  local emu first=$1
  EMU_X86_BOARD=qemu "$first" -provision 36 -tag default -abi x86_64 -accel off
  compgen -G "$ANDROID_HOME/simee/qemu/*/bin/qemu-system-x86_64" >/dev/null || fail "the patched QEMU isn't there"
  for emu in "$@"; do "$emu" -provision-renderer; done
  # What the runs on GitHub's runners had too.
  "$first" -provision-package 'build-tools;36.0.0'
  "$first" -provision-package 'platforms;android-36'
  # All of another part's: the pointer to its AVD, which keeps a new one from being made, and the disk of its second boots.
  rm -rf "$ANDROID_AVD_HOME"/bench.*
  echo "$part" >"$ANDROID_AVD_HOME/bench.part"
  "$first" -create-avd bench -sysdir system-images/android-36/default/x86_64 -no-golden -cores 4 -memory 2048 -lcd 720x1280@320
  mv "$ANDROID_AVD_HOME/bench.avd" "$ANDROID_AVD_HOME/bench.virgin"
}

# built NAME COMMIT PACKAGES...: `build`, unless this machine has that commit under that name.
built() {
  if ! grep -qxF "$1 = $2" "$work/bins/builds" 2>/dev/null; then rm -f "$work/done/build-$1"; fi
  step "build-$1" build "$@"
}

# provisioned EMU...: `provision`, unless this part did it here and no other one since.
provisioned() {
  if [ "$(cat "$ANDROID_AVD_HOME/bench.part" 2>/dev/null)" != "$part" ]; then
    if compgen -G "$work/$out/$part/cells/*.json" >/dev/null; then
      fail "$part has rounds here, and its disks are gone or of a script before this one: go on with the commit it began with, or move $work/$out/$part away"
    fi
    rm -f "$work/done/provision-$part"
  fi
  step "provision-$part" provision "$@"
}

# The SDK emulator from Google's repository, checked against its manifest, in an SDK of its own beside the images and adb that all arms use.
stock() {
  local sdk=$work/stock-sdk
  rm -rf "$sdk"
  mkdir -p "$sdk"
  ANDROID_HOME=$sdk ANDROID_SDK_ROOT=$sdk "$work/bins/emu" -provision-package emulator
  ln -s "$ANDROID_HOME/system-images" "$ANDROID_HOME/platform-tools" "$ANDROID_HOME/platforms" "$sdk/"
  echo "the SDK emulator = $(sed -n 's/^Pkg.Revision *= *//p' "$sdk/emulator/source.properties"), build $(sed -n 's/^Pkg.BuildId *= *//p' "$sdk/emulator/source.properties")" >>"$work/bins/builds"
}

# Both ways to build QEMU, by one compiler and with the same flags. 4 GB while it builds.
qemus() {
  local path
  path=$("$root/scripts/qemu-build.sh" --dest "$work/qemu" --no-patches 2>"$work/build-qemu-unpatched.log")
  echo "$path" >"$work/bins/qemu-unpatched.path"
  path=$("$root/scripts/qemu-build.sh" --dest "$work/qemu" 2>"$work/build-qemu-built.log")
  echo "$path" >"$work/bins/qemu-built.path"
  {
    echo "qemu-unpatched = $(sed 's#.*/qemu/##' "$work/bins/qemu-unpatched.path"), by $(cc --version | head -n 1)"
    echo "qemu-built = $(sed 's#.*/qemu/##' "$work/bins/qemu-built.path")"
  } >>"$work/bins/builds"
}

SETTINGS=$(printf '{"arms": "%s", "rounds": "%s", "windows": "", "loads": "", "gate": "yes", "prepare": "%s", "check": "3"}' "${ARMS:-$arms}" "${ROUNDS:-$rounds}" "${maker:-soft}")
export SETTINGS
# A guest whose blocks are compared is up to 100 times slower, and gives up on itself without this, as the soak found.
if [ "$part" = check ]; then export EMU_TIMEOUT_MULTIPLIER=100; fi
cd "$root"
if [ "$command" = table ]; then exec python3 -B .github/x86-use.py table "$part"; fi

say "$part on $(uname -r), $(nproc) CPUs, $(free -g | awk '/^Mem/ { print $2 }') GB, $(df -BG --output=avail "$work" | tail -n 1 | tr -d ' ') free; tree $(git rev-parse HEAD)"
[ "$(uname -m)" = x86_64 ] || fail "this needs an x86-64 host"
[ ! -e /dev/kvm ] || say "this host has /dev/kvm: its rights are taken away for each boot"
# Another part has left what takes most of it: the image and the packages.
need=25
if compgen -G "$work/done/provision*" >/dev/null; then need=12; fi
if [ ! -e "$work/done/provision-$part" ] && [ "$(df -BG --output=avail "$work" | tail -n 1 | tr -dc 0-9)" -lt "$need" ]; then fail "less than $need GB free"; fi

case $part in stock | unpatched) step "packages-$part" packages ;; *) step packages packages ;; esac
if [ "$part" = check ]; then
  built base "$COPIES" -p simee-emu
  built links "$LINKS" -p simee-emu
  provisioned "$work/bins/emu-base" "$work/bins/emu-links"
elif [ "$part" = transfers ]; then
  step files files
  # simee itself takes one screenshot in each boot: any build of it will do.
  more=()
  [ -e "$work/bins/simee" ] || more=(-p simee)
  built main "$MAIN" -p simee-emu ${more[@]+"${more[@]}"}
  built copies "$COPIES" -p simee-emu
  built again "$MAIN" -p simee-emu
  provisioned "$work/bins/emu-main" "$work/bins/emu-copies" "$work/bins/emu-again"
elif [ "$part" = stock ]; then
  built soft "$SOFT" -p simee-emu -p simee
  provisioned "$work/bins/emu"
  step stock-emulator stock
elif [ "$part" = unpatched ]; then
  step files files
  built soft "$SOFT" -p simee-emu -p simee
  provisioned "$work/bins/emu"
  step qemus qemus
else
  step files files
  built soft "$SOFT" -p simee-emu -p simee
  emus=("$work/bins/emu")
  if [[ " ${ARMS:-$arms} " == *" soft-copies "* ]]; then
    built copies "$COPIES" -p simee-emu
    emus+=("$work/bins/emu-copies")
  fi
  if [ "$command" = build ]; then exit 0; fi
  provisioned "${emus[@]}"
fi
"$ANDROID_HOME/platform-tools/adb" start-server >/dev/null 2>&1 9>&-

say "measuring: $SETTINGS"
# Whoever waits for this run is not a foreign process.
BENCH_QUIET_ALLOW_PIDS="$$ ${BENCH_QUIET_ALLOW_PIDS:-}" python3 -B -u .github/x86-use.py "$part"
say "the results: $work/$out/$part (thrown/, table.md, check.txt, boots.tsv, records/)"
