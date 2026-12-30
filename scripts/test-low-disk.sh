#!/usr/bin/env bash
# Tests for scripts/low-disk.sh (#1769): when the mode applies, what it sets, what it prunes,
# and the preflight's refusal.
#
#   scripts/test-low-disk.sh
# shellcheck disable=SC2016 # the fixture command expands its variables in the child shell
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tool=$here/low-disk.sh
work=$(mktemp -d "${TMPDIR:-/tmp}/test-low-disk.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then
    echo "ok   $1"
  else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }

cd "$work" || exit 1
unset SIMEE_LOW_DISK CARGO_INCREMENTAL CARGO_PROFILE_DEV_DEBUG CARGO_BUILD_JOBS
export SIMEE_LOW_DISK_CPUS=4 SIMEE_LOW_DISK_MEM_KB=3984588 # 3.8 GiB

GB=1048576
export SIMEE_LOW_DISK_OS=Linux
SIMEE_LOW_DISK_FREE_KB=$((40 * GB)) "$tool" active
check "plenty of disk: mode off" "$(is test $? -eq 1)"
SIMEE_LOW_DISK_FREE_KB=$((9 * GB)) "$tool" active
check "9 GB free: mode on" "$(is test $? -eq 0)"
SIMEE_LOW_DISK_FREE_KB=$((20 * GB)) SIMEE_LOW_DISK_THRESHOLD_GB=25 "$tool" active
check "the threshold is configurable" "$(is test $? -eq 0)"
SIMEE_LOW_DISK=1 SIMEE_LOW_DISK_FREE_KB=$((40 * GB)) "$tool" active
check "SIMEE_LOW_DISK=1 forces the mode" "$(is test $? -eq 0)"
SIMEE_LOW_DISK=0 SIMEE_LOW_DISK_FREE_KB=$((1 * GB)) "$tool" active
check "SIMEE_LOW_DISK=0 turns it off" "$(is test $? -eq 1)"

SIMEE_LOW_DISK_OS=Darwin SIMEE_LOW_DISK_FREE_KB=$((9 * GB)) "$tool" active
check "a Mac is not switched on by low disk" "$(is test $? -eq 1)"
SIMEE_LOW_DISK_OS=Darwin SIMEE_LOW_DISK=1 "$tool" active
check "a Mac can opt in" "$(is test $? -eq 0)"

out=$(SIMEE_LOW_DISK=1 "$tool" env)
check "env sets incremental off" "$(is grep -qx 'export CARGO_INCREMENTAL=0' <<<"$out")"
check "env drops debuginfo" "$(is grep -qx 'export CARGO_PROFILE_DEV_DEBUG=0' <<<"$out")"
check "3.8 GiB of RAM gets 2 jobs" "$(is grep -qx 'export CARGO_BUILD_JOBS=2' <<<"$out")"
out=$(SIMEE_LOW_DISK=1 SIMEE_LOW_DISK_MEM_KB=262144 "$tool" env)
check "tiny RAM still gets 1 job" "$(is grep -qx 'export CARGO_BUILD_JOBS=1' <<<"$out")"
out=$(SIMEE_LOW_DISK=1 SIMEE_LOW_DISK_MEM_KB=$((64 * GB)) "$tool" env)
check "jobs never exceed the CPU count" "$(is grep -qx 'export CARGO_BUILD_JOBS=4' <<<"$out")"
out=$(SIMEE_LOW_DISK=1 SIMEE_LOW_DISK_MEM_KB='' "$tool" env)
check "unknown RAM leaves the jobs unset" "$(is test "$(grep -c CARGO_BUILD_JOBS <<<"$out")" -eq 0)"
out=$(SIMEE_LOW_DISK=1 CARGO_BUILD_JOBS=3 CARGO_INCREMENTAL=1 "$tool" env)
check "a variable the caller set is kept" "$(is test "$(grep -c 'CARGO_BUILD_JOBS\|CARGO_INCREMENTAL' <<<"$out")" -eq 0)"
out=$(SIMEE_LOW_DISK=0 "$tool" env)
check "env prints nothing when off" "$(is test -z "$out")"

# check.sh and check-merge.sh keep no incremental caches on a Mac, unless the caller asks for them.
incremental() { # script, uname, the caller's value
  local line
  line=$(grep -E '^\[\[ .*export CARGO_INCREMENTAL=' "$here/$1") || return 1
  UNAME=$2 bash -uc 'uname() { echo "$UNAME"; }; [[ -z $2 ]] || export CARGO_INCREMENTAL=$2; eval "$1"; env | grep "^CARGO_INCREMENTAL=" || echo unset' _ "$line" "$3"
}
for script in check.sh check-merge.sh; do
  check "$script on a Mac: incremental off" "$(is test "$(incremental "$script" Darwin '')" = CARGO_INCREMENTAL=0)"
  check "$script on a Mac: the caller's value is kept" "$(is test "$(incremental "$script" Darwin 1)" = CARGO_INCREMENTAL=1)"
  check "$script on Linux: left alone" "$(is test "$(incremental "$script" Linux '')" = unset)"
done

# prune: incremental dirs of the host and of other triples go; the rest stays.
mkdir -p target/debug/incremental/a target/debug/deps target/x86_64-pc-windows-msvc/debug/incremental/b target/release/incremental/c
touch target/debug/deps/keep
CARGO_TARGET_DIR=target "$tool" prune >/dev/null
check "prune removes host incremental" "$(is test ! -e target/debug/incremental)"
check "prune removes other-triple incremental" "$(is test ! -e target/x86_64-pc-windows-msvc/debug/incremental)"
check "prune removes release incremental" "$(is test ! -e target/release/incremental)"
check "prune keeps deps" "$(is test -e target/debug/deps/keep)"

# run: the command sees the mode, its status passes through, --record writes the need.
out=$(SIMEE_LOW_DISK=1 "$tool" run -- sh -c 'echo "$CARGO_INCREMENTAL $CARGO_PROFILE_DEV_DEBUG $CARGO_BUILD_JOBS"')
check "run exports the mode to the command" "$(is grep -qx '0 0 2' <<<"$out")"
check "run prints free disk at both ends" "$(is test "$(grep -c 'GB free' <<<"$out")" -eq 2)"
SIMEE_LOW_DISK=1 "$tool" run -- sh -c 'exit 7' >/dev/null
check "run passes the exit status through" "$(is test $? -eq 7)"
SIMEE_LOW_DISK=1 "$tool" run --record -- true >/dev/null
check "--record writes the need" "$(is test -f target/.simee-disk-need)"
SIMEE_LOW_DISK=1 "$tool" run --record -- false >/dev/null
check "a failed run keeps the earlier record" "$(is test -f target/.simee-disk-need)"

# preflight.
out=$(SIMEE_LOW_DISK_FREE_KB=$((2 * GB)) "$tool" preflight 5 2>&1)
check "preflight stops when short" "$(is test $? -eq 1)"
check "preflight says what is short" "$(is grep -q 'need 5.0 GB free, have 2.0 GB' <<<"$out")"
SIMEE_LOW_DISK_FREE_KB=$((8 * GB)) "$tool" preflight 5 >/dev/null
check "preflight passes with room" "$(is test $? -eq 0)"
echo $((6 * GB)) >target/.simee-disk-need
SIMEE_LOW_DISK_FREE_KB=$((5 * GB)) "$tool" preflight >/dev/null 2>&1
check "preflight reads the recorded need" "$(is test $? -eq 1)"
"$tool" preflight abc >/dev/null 2>&1
check "a bad NEED_GB is a usage error" "$(is test $? -eq 2)"

exit $((fails > 0))
