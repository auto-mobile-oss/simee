#!/usr/bin/env bash
# Does Android's graphics fail to start on simee's own x86-64 CPU, when two threads of a new process start it at the same moment, and does it on
# KVM (#4841)? Everything from a fresh checkout, with one command: builds emu and the test app, boots 36 Play again and again, and counts.
# The rule by which it is judged stands at the top of scripts/ci/x86-starts-check.py, and was fixed before the first run.
#
# Made for a Hive worker (Ubuntu 22.04, x86-64, 4 CPUs, 16 GB, 40 GB free, no KVM), as root or with sudo; kvm-N needs a host with KVM.
#
#   .github/x86-starts.sh start PART   start PART in the background; it goes on when the shell that started it ends
#   .github/x86-starts.sh wait PART    wait up to 9 minutes for its end and print its last lines; 0 once it is done
#   .github/x86-starts.sh PART         the same as start, in the foreground
#   .github/x86-starts.sh table        what all parts that are here have found, by the rule; `try` is not among them
#   .github/x86-starts.sh pack PART    PART's logs in one file, to be judged together with those of other machines
#
# PART is
#   try       the translator, and KVM where there is one, with 64 processes each: whether all of this works on the machine
#   both-N    the translator and KVM in turns, a boot each, until each has 7,000 processes with two threads. Three of them, on three
#             machines, are what the rule asks for
#   soft-N    the translator alone, 7,000, on a machine without KVM
#   check-N   the translator, each block of code compared with the interpreter in its first 3 runs: 500, and the boot alone takes about an hour
#   kvm-N     KVM alone, 10,000
#
# One at a time on a machine. A second start goes on where the first one stopped. Everything is below $X86_HIVE_DIR (~/x86-hive):
# starts-PART.log, whose last line is `HIVE DONE <exit code>`, and starts/PART-<boot>/ with every log, tombstone and memory map.
#
# STARTS=N changes how many processes with two threads each arm of PART is to have, IMAGE=36:default the image, RUNS=N those first runs, COMMIT=
# the commit that emu is built from, and MINUTES=N ends it after so long, with what there is by then.
set -euo pipefail

# main, for every arm. The soak that saw two crashes ran ef2bf2fc4.
commit=${COMMIT:-bb3707539e4f63e03c7c3ef8625abf9255f9ff8d}
REPO=https://github.com/auto-mobile-oss/simee.git

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
work=${X86_HIVE_DIR:-$HOME/x86-hive}
image=${IMAGE:-36:google_apis_playstore}
command=${1:-}
case $command in
  start | wait | pack) part=${2:-} ;;
  table) part=try ;;
  *) part=$command command=run ;;
esac
# most: processes on one boot.
case $part in
  try) arms=(soft) starts=40 most=64 ;;
  both-[1-9]) arms=(soft kvm) starts=7000 most=800 ;;
  soft-[1-9]) arms=(soft) starts=7000 most=800 ;;
  check-[1-9]) arms=("check@${RUNS:-3}") starts=500 most=700 ;;
  kvm-[1-9]) arms=(kvm) starts=10000 most=2000 ;;
  *)
    awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"
    exit 2
    ;;
esac
starts=${STARTS:-$starts}
shard=${part##*-}
if [ "$part" = try ]; then
  shard=1
  [ ! -w /dev/kvm ] || arms+=(kvm)
fi
# The machine may favor who comes first after a build, or last: every other one begins with KVM.
[ "$part" != "both-$((shard / 2 * 2))" ] || arms=(kvm soft)
log=$work/starts-$part.log
check=$root/scripts/ci/x86-starts-check.py
mkdir -p "$work/starts"

case $command in
  start)
    if pid=$(cat "$work/starts-running" 2>/dev/null) && grep -q x86-starts.sh "/proc/$pid/cmdline" 2>/dev/null; then
      echo "already running (pid $pid): $(tail -q -n 1 "$work"/starts-*.log)"
      exit 1
    fi
    rm -f "$work/starts-running"
    setsid nohup "$0" "$part" >/dev/null 2>&1 </dev/null &
    echo "started $part: $log"
    exit 0
    ;;
  wait)
    for _ in $(seq 27); do
      if [[ $(tail -n 1 "$log" 2>/dev/null) == 'HIVE DONE'* ]]; then
        tail -n 60 "$log"
        exit 0
      fi
      sleep 20
    done
    tail -n 3 "$log"
    echo "not done yet: run the same command again"
    exit 1
    ;;
  table)
    shopt -s nullglob
    exec python3 -I "$check" "$work"/starts/{both,soft,check,kvm}-*/
    ;;
  pack)
    find "$work/starts" -mindepth 1 -maxdepth 1 -type d -name "$part-*" -printf '%f\n' | tar -C "$work/starts" -czf "$work/starts-$part.tar.gz" -T -
    ls -lh "$work/starts-$part.tar.gz"
    exit 0
    ;;
  *) ;;
esac

until=$(($(date +%s) + ${MINUTES:-100000} * 60))
exec 9>"$work/lock"
flock -n 9 || {
  echo "something else runs here" >&2
  exit 1
}
echo $$ >"$work/starts-running"
echo "--- $(date -u +%FT%TZ) $part" >>"$log"
if [ -z "${FOREGROUND:-}" ]; then exec >>"$log" 2>&1; else exec > >(tee -a "$log") 2>&1; fi
child='' building=''
ended() {
  local code=$?
  trap - EXIT
  if [ -n "$child" ]; then
    kill "$child" 2>/dev/null || true
    wait "$child" || true
  fi
  rm -f "$work/starts-running"
  if [ "$code" != 0 ] && [ -n "$building" ]; then tail -n 30 "$building"; fi
  echo "HIVE DONE $code"
  exit "$code"
}
trap ended EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

say() { echo "[$(date +%H:%M:%S)] $*"; }
fail() {
  say "FAILED: $*"
  exit 1
}
sudo=()
[ "$(id -u)" = 0 ] || sudo=(sudo -n)

export ANDROID_HOME=$work/sdk ANDROID_SDK_ROOT=$work/sdk ANDROID_AVD_HOME=$work/avd SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1
emu=$work/bins/starts-${commit:0:9}/emu
app=$work/bins/starts-app/soak.apk
mkdir -p "$ANDROID_HOME" "$ANDROID_AVD_HOME" "$work/done" "$work/bins"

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
  local list=(build-essential pkg-config clang lld cmake nasm git curl ca-certificates xz-utils unzip zip python3 util-linux openjdk-17-jdk-headless
    libx11-6 libxcb1 libpulse0 libgl1 libxkbfile1 libx11-xcb1)
  "${sudo[@]}" env DEBIAN_FRONTEND=noninteractive apt-get update -q >"$work/apt.log" 2>&1 || true
  "${sudo[@]}" env DEBIAN_FRONTEND=noninteractive apt-get install -yq --no-install-recommends "${list[@]}" >>"$work/apt.log" 2>&1 ||
    fail "apt-get install: $(tail -n 5 "$work/apt.log")"
}

# `dist` builds from a tree and a target folder of their own, which go when they are done.
build() {
  local tree=$work/src-starts target=$work/target-starts
  export PATH=${CARGO_HOME:-$HOME/.cargo}/bin:$PATH
  if ! command -v rustup >/dev/null; then
    curl -fsSL --retry 3 https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain none
  fi
  rm -rf "$tree" "$target"
  git -C "$root" worktree prune
  git -C "$root" fetch -q --depth 1 "$REPO" "$commit"
  git -C "$root" worktree add -q --force --detach "$tree" "$commit"
  mkdir -p "$(dirname "$emu")"
  building=$work/starts-build.log
  (
    cd "$tree"
    rustup toolchain install --profile minimal "$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)"
    CARGO_TARGET_DIR=$target CARGO_PROFILE_DIST_STRIP=none cargo build --locked --profile dist -p simee-emu
  ) >"$building" 2>&1
  building=''
  cp "$target/dist/emu" "$emu"
  git -C "$root" log -1 --format='%H %s' "$commit" >"$emu.commit"
  git -C "$root" worktree remove --force "$tree"
  rm -rf "$target"
}

app() {
  "$emu" -provision-package 'build-tools;36.0.0'
  "$emu" -provision-package 'platforms;android-36'
  "$root/scripts/ci/x86-soak-app/build.sh" "$work/bins/starts-app"
}

say "$part on $(uname -r), $(nproc) CPUs, $(free -g | awk '/^Mem/ { print $2 }') GB, $(df -BG --output=avail "$work" | tail -n 1 | tr -d ' ') free; tree $(git -C "$root" rev-parse HEAD)"
grep -m1 'model name' /proc/cpuinfo
[ "$(uname -m)" = x86_64 ] || fail "this needs an x86-64 host"
[[ " ${arms[*]} " != *" kvm "* ]] || [ -w /dev/kvm ] || fail "$part needs /dev/kvm"
if [ ! -x "$emu" ] && [ "$(df -BG --output=avail "$work" | tail -n 1 | tr -dc 0-9)" -lt 14 ]; then fail "less than 14 GB free"; fi

step starts-packages packages
step "starts-build-${commit:0:9}" build
step "starts-renderer-${commit:0:9}" "$emu" -provision-renderer
# By the app's sources: another version of them is another app.
step "starts-app-$(git -C "$root" rev-parse --short=12 HEAD:scripts/ci/x86-soak-app)" app
# The driver gets the image itself. adb's server outlives this script, and must not keep the lock.
step starts-adb "$emu" -provision-package platform-tools
"$ANDROID_HOME/platform-tools/adb" start-server >/dev/null 2>&1 9>&-

# boots ARM: the directories of its boots.
boots() { find "$work/starts" -mindepth 1 -maxdepth 1 -type d -name "$part-${1/@/-}-*" | sort -V; }

# one ARM: another boot of it, unless it has enough. 1 if it has.
declare -A lost
one() {
  local arm=$1 have two egl out need left code now
  mapfile -t have < <(boots "$arm")
  read -r two egl < <(python3 -I "$check" --count "${have[@]}")
  say "$arm: $two of $starts processes with two threads, $egl whose EGL failed, in ${#have[@]} boots"
  if [ "$two" -ge "$starts" ] || [ "$egl" -ge 10 ]; then return 1; fi
  left=$(((until - $(date +%s)) / 60))
  if [ "$left" -lt 15 ]; then
    say "no time for another boot"
    return 1
  fi
  [ "${lost[$arm]:-0}" -lt 3 ] || fail "three boots of $arm in a row gave nothing"
  out=$work/starts/$part-${arm/@/-}-$((${#have[@]} + 1))
  # One of four has one thread, and some don't count.
  need=$(((starts - two) * 4 / 3 + 8))
  python3 -I -u "$root/scripts/ci/x86-soak.py" --emu "$emu" --app "$app" --out "$out" --arm "$arm" --image "$image" --cores 4 --memory 2048 \
    --shard "$shard" --starts "$((need < most ? need : most))" --most "$((left < 330 ? left : 330))" --store off 9>&- &
  child=$!
  code=0
  wait "$child" || code=$?
  child=''
  say "$arm: the driver ended with $code"
  find "$out" -maxdepth 1 \( -name '*.logcat*' -o -name 'boot-*.log*' \) ! -name '*.gz' -exec gzip -f {} +
  read -r now _ < <(python3 -I "$check" --count "${have[@]}" "$out")
  if [ "$now" -gt "$two" ]; then lost[$arm]=0; else lost[$arm]=$((${lost[$arm]:-0} + 1)); fi
}

more=1
while [ -n "$more" ]; do
  more=
  for arm in "${arms[@]}"; do
    if one "$arm"; then more=1; fi
  done
done
shopt -s nullglob
python3 -I "$check" "$work/starts/$part"-*/ || say "by the rule: code $? (1 ours or a difference, 3 open)"
