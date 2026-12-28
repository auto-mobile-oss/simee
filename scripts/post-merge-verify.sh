#!/usr/bin/env bash
# Rebuilds origin/main in a worktree of its own, checks it, and hot reloads what runs from that build.
#
#   scripts/post-merge-verify.sh                          # verify origin/main if it moved since the last pass
#   scripts/post-merge-verify.sh --force                  # verify it even if it already passed
#   scripts/post-merge-verify.sh start NAME CMD [ARG]...  # run CMD from the worktree, restarted after each pass
#   scripts/post-merge-verify.sh stop NAME                # stop it and forget it
#
# For example: scripts/post-merge-verify.sh start serve target/release/simee serve
#
# A verify run builds release `simee` and `emu`, then runs `scripts/check.sh --quick` with the whole
# workspace's tests. It prints one line:
#   VERIFIED <sha>         built, checked, and everything started with `start` restarted (exit 0)
#   UNCHANGED <sha>        main hasn't moved since the last pass (exit 0)
#   FAILED <sha> <log>     the build or a check failed; nothing was restarted (exit 1)
#   FAILED fetch|checkout  (exit 1)
#   BUSY <pid>             another verify run is going (exit 3)
# The lock names its process, so one left by a killed run or a reboot is taken over.
#
# The worktree, logs and records live in SIMEE_VERIFY_DIR (default ${XDG_CACHE_HOME:-~/.cache}/simee/
# post-merge-verify); the worktree's target/ takes tens of GB. To remove it all: `stop` each NAME, then
# `git worktree remove --force <dir>/worktree` and delete the directory. Nothing schedules this script.
set -uo pipefail

self=post-merge-verify.sh
repo=$(cd "$(dirname "$0")/.." && pwd) || exit 1
dir=${SIMEE_VERIFY_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/simee/post-merge-verify}
usage() {
  echo "usage: scripts/$self [--force] | start NAME CMD [ARG]... | stop NAME" >&2
  exit 2
}
mkdir -p "$dir/logs" "$dir/reload" || exit 1
dir=$(cd "$dir" && pwd) || exit 1
wt=$dir/worktree

# A process's start time: with its pid it names one process, so a pid reused after a reboot is never signaled.
started() { LC_ALL=C ps -o lstart= -p "$1" 2>/dev/null; }

# reload/NAME.cmd is the command, quoted for bash; reload/NAME.pid is its pid, then its start time.
launch() { # name
  local base=$dir/reload/$1 pid
  # Job control gives it its own process group, so Ctrl-C here doesn't reach it, and leaves SIGINT
  # working in it (a plain background job ignores SIGINT).
  pid=$(
    cd "$wt" || exit 1
    set -m
    nohup bash -c "exec $(cat "$base.cmd")" >>"$base.log" 2>&1 </dev/null &
    echo $!
  ) || return 1
  sleep 1
  if ! kill -0 "$pid" 2>/dev/null; then
    rm -f "$base.pid"
    echo "$self: $1 exited at once; see $base.log" >&2
    return 1
  fi
  printf '%s\n%s\n' "$pid" "$(started "$pid")" >"$base.pid"
}
halt() { # name: SIGINT, then SIGTERM after 10 s; fails if it is still running after that
  local base=$dir/reload/$1 pid start sig i
  [[ -f $base.pid ]] || return 0
  { read -r pid && IFS= read -r start; } <"$base.pid"
  for sig in INT TERM; do
    [[ -n ${start:-} && $(started "$pid") == "$start" ]] || break
    kill -"$sig" "$pid" 2>/dev/null
    for ((i = 0; i < 100; i++)); do
      [[ $(started "$pid") == "$start" ]] || break
      sleep 0.1
    done
  done
  if [[ -n ${start:-} && $(started "$pid") == "$start" ]]; then
    echo "$self: $1 (pid $pid) did not stop" >&2
    return 1
  fi
  rm -f "$base.pid"
}

force=0
case ${1:-} in
  "") ;;
  --force)
    [[ $# -eq 1 ]] || usage
    force=1
    ;;
  start | stop)
    name=${2:-}
    [[ $name =~ ^[A-Za-z0-9_-]+$ ]] || usage
    if [[ $1 == stop ]]; then
      [[ $# -eq 2 ]] || usage
      halt "$name" && rm -f "$dir/reload/$name.cmd"
      exit
    fi
    [[ $# -ge 3 ]] || usage
    [[ -d $wt ]] || {
      echo "$self: nothing is built yet: run scripts/$self first" >&2
      exit 1
    }
    halt "$name" || exit 1
    shift 2
    printf '%q ' "$@" >"$dir/reload/$name.cmd"
    launch "$name"
    exit
    ;;
  *) usage ;;
esac

# The lock is a symlink to its holder's pid: made in one step, so it is never seen without one.
# -n: a second ln must fail, not follow the link.
lock=$dir/lock
while ! ln -sn $$ "$lock" 2>/dev/null; do
  holder=$(readlink "$lock") || {
    [[ -w $dir ]] && continue
    echo "$self: can't write to $dir" >&2
    exit 1
  }
  if [[ $(ps -o command= -p "$holder" 2>/dev/null) == *"$self"* ]]; then
    echo "BUSY $holder"
    exit 3
  fi
  rm -f "$lock"
done
trap 'rm -f "$lock"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

git -C "$repo" fetch -q origin main || {
  echo "FAILED fetch"
  exit 1
}
sha=$(git -C "$repo" rev-parse FETCH_HEAD)
short=${sha:0:9}
if [[ $force == 0 && -f $dir/verified && $(cat "$dir/verified") == "$sha" ]]; then
  echo "UNCHANGED $short"
  exit 0
fi
if [[ -d $wt ]]; then
  git -C "$wt" checkout -q --detach "$sha"
else
  # -f: the directory may have been deleted while git still lists it.
  git -C "$repo" worktree add -q -f --detach "$wt" "$sha"
fi || {
  echo "FAILED checkout"
  exit 1
}

log=$dir/logs/$short.log
if ! (
  cd "$wt" || exit 1
  echo "== build $sha $(date -u +%FT%TZ)"
  cargo build --release -p simee -p simee-emu || exit 1
  echo "== check --quick, every test"
  SIMEE_CHECK_ALL_TESTS=1 scripts/check.sh --quick
) >"$log" 2>&1 </dev/null; then
  echo "FAILED $short $log"
  exit 1
fi

for cmd in "$dir"/reload/*.cmd; do
  [[ -f $cmd ]] || continue
  name=$(basename "$cmd" .cmd)
  halt "$name" && launch "$name"
done
echo "$sha" >"$dir/verified"
echo "VERIFIED $short"
