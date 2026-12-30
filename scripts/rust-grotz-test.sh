#!/usr/bin/env bash
# needs: python3, cargo
# The full Rust unit tests on grotz (docs/bazel.md "Rust tests from a Mac"), or here when grotz fails.
#
#   scripts/rust-grotz-test.sh            # every package that Bazel covers
#   scripts/rust-grotz-test.sh --list     # which packages it covers and which it leaves out; runs nothing
#
# Only the unit tests, built for Linux x86_64: the end of the output names what it left out, so that a green run isn't
# read as "everything passed". Needs grotz's address and key in the checkout's user.bazelrc or
# ~/.config/simee/grotz.bazelrc; without them, with SIMEE_GROTZ=off, without Bazel, or when grotz fails, the same packages'
# unit tests run here with cargo, for this machine. Both go through the owner's build scheduler (`waaagh build run`) where it is
# installed; WAAAGH_WAIT is how long to wait for a turn (default 60m).
#
# Exit: the tests' own code; 69 or 75 when the scheduler ran nothing.
set -uo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root" || exit 1

case ${1:-} in
  '' | --list) ;;
  *)
    echo "usage: rust-grotz-test.sh [--list]" >&2
    exit 2
    ;;
esac

packages=$(python3 scripts/bazel-gen.py --packages) || exit 1
# Playback tests that need Chromium on this machine: Bazel builds them, but never on grotz.
packages=" $packages "
packages=${packages/ -p simee-whep-tests / }
packages=${packages/ -p xtask / } # built on the client, which a Mac can't for Linux
covered=$(tr ' ' '\n' <<<"$packages" | grep -v '^-p$' | grep . | sort)
all=$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json, sys; print("\n".join(sorted(p["name"] for p in json.load(sys.stdin)["packages"])))') || exit 1
left=$(comm -13 <(echo "$covered") <(echo "$all"))
count() { grep -c . <<<"$1"; }

left_out() {
  echo "Not tested by this run: ${2:-}clippy, code for another system than $1, and $(count "$left") of $(count "$all") packages:"
  tr '\n' ' ' <<<"$left" | fold -s -w 110 | sed 's/^/  /; s/ *$//'
  echo
}

if [[ ${1:-} == --list ]]; then
  echo "Tested on grotz: $(count "$covered") of $(count "$all") packages:"
  tr '\n' ' ' <<<"$covered" | fold -s -w 110 | sed 's/^/  /; s/ *$//'
  echo
  left_out "Linux x86_64"
  exit 0
fi

# In a turn of the build scheduler, where there is one. $1: cores at most, $2: memory in MB, or empty for its own guess.
turn() {
  local cores=$1 memory=$2
  shift 2
  if command -v waaagh >/dev/null; then
    waaagh build run --wait "${WAAAGH_WAIT:-60m}" ${cores:+--cores-max "$cores"} ${memory:+--mem-peak-mb "$memory"} -- "$@"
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
else
  echo "rust tests: on grotz, $(count "$covered") packages" >&2
  startup=()
  [[ $rc == "$root/user.bazelrc" ]] || startup=("--bazelrc=$rc") # .bazelrc reads the checkout's own
  turn 1 4000 "$bazel" ${startup[@]+"${startup[@]}"} test --config=rbe-rust --noshow_progress --keep_going -- \
    //crates/... //apps/... -//crates/sim-whep-tests/...
  status=$?
  # Bazel's exit codes for a remote service that failed or can't be reached, or lost a file.
  if [[ ! $status =~ ^(32|34|39)$ ]]; then
    case $status in
      0) echo "rust tests: PASSED on grotz (Linux x86_64)" ;;
      69 | 75) echo "rust tests: NOT RUN, the build scheduler gave no turn (exit $status)" ;;
      *) echo "rust tests: FAILED on grotz (Bazel's exit code $status)" ;;
    esac
    left_out "Linux x86_64"
    exit "$status"
  fi
  why="grotz failed, Bazel's exit code $status"
fi

echo "rust tests: here with cargo ($why)" >&2
host="$(uname -s) $(uname -m)"
# Every test runs, also after a failure, as on grotz.
# shellcheck disable=SC2086 # a list of -p flags
if cargo nextest --version >/dev/null 2>&1; then
  turn "" "" cargo nextest run --locked $packages --lib --bins --no-fail-fast --status-level fail --final-status-level fail --hide-progress-bar
else
  turn "" "" cargo test --locked $packages --lib --bins --no-fail-fast
fi
status=$?
case $status in
  0) echo "rust tests: PASSED here with cargo ($host), not on grotz: $why" ;;
  69 | 75) echo "rust tests: NOT RUN, the build scheduler gave no turn (exit $status)" ;;
  *) echo "rust tests: FAILED here with cargo ($host), not on grotz: $why" ;;
esac
left_out "$host" "integration tests, "
exit "$status"
