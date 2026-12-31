#!/usr/bin/env bash
# needs: python3, cargo
# clippy and the Rust tests on grotz (docs/bazel.md "Rust tests from a Mac"), or here when grotz fails.
#
#   scripts/rust-grotz-test.sh                    # every package that Bazel covers
#   scripts/rust-grotz-test.sh -p simee-core ...  # only these packages
#   scripts/rust-grotz-test.sh --no-fallback ...  # exit 90 instead of running here when grotz fails
#   scripts/rust-grotz-test.sh --list             # which packages it covers and which it leaves out; runs nothing
#
# Built for Linux x86_64: the end of the output names what it left out, so that a green run isn't
# read as "everything passed". Needs grotz's address and key in the checkout's user.bazelrc or
# ~/.config/simee/grotz.bazelrc; without them, with SIMEE_GROTZ=off, without Bazel, or when grotz fails, the same packages'
# clippy and unit tests run here with cargo, for this machine. Both go through the owner's build scheduler (`waaagh build run`) where it is
# installed; WAAAGH_WAIT is how long to wait for a turn (default 60m). Inside a turn already (WAAAGH_BUILD_CORES) they ask for none.
#
# A run on grotz where nothing finishes for SIMEE_GROTZ_STILL seconds (default 1200) is ended: grotz failed, nothing was judged.
#
# Exit: the tests' own code; 90 with --no-fallback when grotz can't run them; 69 or 75 when the scheduler ran nothing.
set -uo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root" || exit 1

list="" fallback=1 chosen=""
while [[ $# -gt 0 ]]; do
  case $1 in
    --list) list=1 ;;
    --no-fallback) fallback="" ;;
    -p)
      [[ -n ${2:-} ]] || {
        echo "rust-grotz-test.sh: -p needs a package" >&2
        exit 2
      }
      chosen+="$2"$'\n'
      shift
      ;;
    *)
      echo "usage: rust-grotz-test.sh [--list] [--no-fallback] [-p PACKAGE]..." >&2
      exit 2
      ;;
  esac
  shift
done

packages=$(python3 scripts/bazel-gen.py --packages) || exit 1
# Playback tests that need Chromium on this machine: Bazel builds them, but never on grotz.
packages=" $packages "
packages=${packages/ -p simee-whep-tests / }
packages=${packages/ -p xtask / } # built on the client, which a Mac can't for Linux
covered=$(tr ' ' '\n' <<<"$packages" | grep -v '^-p$' | grep . | sort)
# Each package and its directory.
dirs=$(cargo metadata --no-deps --format-version 1 | python3 -c '
import json, os, sys
m = json.load(sys.stdin)
for p in sorted(m["packages"], key=lambda p: p["name"]):
    print(p["name"], os.path.relpath(os.path.dirname(p["manifest_path"]), m["workspace_root"]))') || exit 1
all=$(cut -d' ' -f1 <<<"$dirs" | sort)
targets=(//crates/... //apps/... -//crates/sim-whep-tests/...)
if [[ -n $chosen ]]; then
  all=$(sort -u <<<"${chosen%$'\n'}")
  unknown=$(comm -13 <(cut -d' ' -f1 <<<"$dirs" | sort) <(echo "$all"))
  if [[ -n $unknown ]]; then
    echo "rust-grotz-test.sh: no such package: ${unknown//$'\n'/ }" >&2
    exit 2
  fi
  covered=$(comm -12 <(echo "$covered") <(echo "$all"))
  packages="-p ${all//$'\n'/ -p }"
  targets=()
  while read -r name dir; do
    command grep -qx "$name" <<<"$covered" && targets+=("//$dir/...")
  done <<<"$dirs"
fi
left=$(comm -13 <(echo "$covered") <(echo "$all"))
count() { grep -c . <<<"$1"; }

# The few tests Bazel leaves out of the packages it covers.
skips="the tests scripts/bazel-gen.py lists as skipped, "
left_out() { # system, what else, packages
  echo "Not tested by this run: ${2:-}code for another system than $1, and $(count "$3") of $(count "$all") packages${3:+:}"
  [[ -n $3 ]] || return 0
  tr '\n' ' ' <<<"$3" | fold -s -w 110 | sed 's/^/  /; s/ *$//'
  echo
}

if [[ -n $list ]]; then
  echo "Tested on grotz: $(count "$covered") of $(count "$all") packages:"
  tr '\n' ' ' <<<"$covered" | fold -s -w 110 | sed 's/^/  /; s/ *$//'
  echo
  left_out "Linux x86_64" "$skips" "$left"
  exit 0
fi

# In a turn of the build scheduler, where there is one. $1: cores at most, $2: memory in MB, or empty for its own guess.
turn() {
  local cores=$1 memory=$2
  shift 2
  if [[ -z ${WAAAGH_BUILD_CORES:-} ]] && command -v waaagh >/dev/null; then
    waaagh build run --wait "${WAAAGH_WAIT:-60m}" --priority "${priority:-normal}" ${cores:+--cores-max "$cores"} ${memory:+--mem-peak-mb "$memory"} -- "$@"
  else
    "$@"
  fi
}

why="" rc="" bazel=""
for b in bazel bazelisk; do
  command -v "$b" >/dev/null && bazel=$b && break
done
for f in "$root/user.bazelrc" "$HOME/.config/simee/grotz.bazelrc"; do
  if [[ -f $f ]] && grep -q '^build:rbe --remote_executor=' "$f"; then
    rc=$f
    break
  fi
done
if [[ ${SIMEE_GROTZ:-} == off ]]; then
  why="SIMEE_GROTZ=off"
elif [[ -z $bazel ]]; then
  why="no bazel or bazelisk"
elif [[ -z $rc ]]; then
  why="no grotz address on this machine"
elif [[ -z $covered ]]; then
  why="Bazel covers none of these packages"
else
  echo "rust tests: on grotz, $(count "$covered") packages" >&2
  startup=()
  [[ $rc == "$root/user.bazelrc" ]] || startup=("--bazelrc=$rc") # .bazelrc reads the checkout's own
  # First in line for a turn: it takes a tenth of a core here for minutes, where a build beside it takes them all.
  # The output filter hides the warnings of code that compiles; an error is printed all the same.
  # grotz-watch.py reads the progress and shows none of it.
  still=${SIMEE_GROTZ_STILL:-1200}
  priority=review turn 1 4000 python3 scripts/grotz-watch.py "$still" -- "$bazel" ${startup[@]+"${startup[@]}"} test --config=rbe-rust --config=clippy \
    --show_progress --curses=no --color=no --show_progress_rate_limit=10 --output_filter=NONE \
    --keep_going -- "${targets[@]}"
  status=$?
  # Bazel's exit codes for a remote service that failed or can't be reached, or lost a file, and grotz-watch.py's.
  if [[ ! $status =~ ^(32|34|39|91)$ ]]; then
    case $status in
      0) echo "rust tests: PASSED on grotz (Linux x86_64)" ;;
      69 | 75) echo "rust tests: NOT RUN, the build scheduler gave no turn (exit $status)" ;;
      *) echo "rust tests: FAILED on grotz (Bazel's exit code $status)" ;;
    esac
    left_out "Linux x86_64" "$skips" "$left"
    exit "$status"
  fi
  why="grotz failed, Bazel's exit code $status"
  [[ $status != 91 ]] || why="nothing finished on grotz for $still s, and nothing was judged"
fi

if [[ -z $fallback ]]; then
  echo "rust tests: NOT RUN on grotz: $why"
  exit 90
fi
echo "rust tests: here with cargo ($why)" >&2
host="$(uname -s) $(uname -m)"
# Everything runs, also after a failure, as on grotz.
# shellcheck disable=SC2086 # a list of -p flags
turn "" "" cargo clippy --locked $packages --all-targets --quiet -- -D warnings
clippy=$?
# shellcheck disable=SC2086 # a list of -p flags
if cargo nextest --version >/dev/null 2>&1; then
  turn "" "" cargo nextest run --locked $packages --lib --bins --no-fail-fast --status-level fail --final-status-level fail --hide-progress-bar
else
  turn "" "" cargo test --locked $packages --lib --bins --no-fail-fast
fi
status=$?
[[ $status -ne 0 ]] || status=$clippy
case $status in
  0) echo "rust tests: PASSED here with cargo ($host), not on grotz: $why" ;;
  69 | 75) echo "rust tests: NOT RUN, the build scheduler gave no turn (exit $status)" ;;
  *) echo "rust tests: FAILED here with cargo ($host), not on grotz: $why" ;;
esac
# Of chosen packages all ran here, also those that Bazel doesn't cover.
[[ -z $chosen ]] || left=""
left_out "$host" "integration tests, " "$left"
exit "$status"
