#!/usr/bin/env bash
# scripts/cores.sh (any host): the grant's cores when there is one, else the default or the CPUs;
# and lint.sh, script-tests.sh and coverage-prune.sh keep to them.
set -uo pipefail
repo="$(cd "$(dirname "$0")/.." && pwd)"
work=$(mktemp -d "${TMPDIR:-/tmp}/simee-test-cores.XXXXXX")
trap 'rm -rf "$work"' EXIT
unset WAAAGH_BUILD_CORES SCRIPT_TESTS_JOBS COVERAGE_PRUNE_JOBS

failures=0
is() { # what, got, want
  if [[ $2 == "$3" ]]; then
    echo "ok: $1"
  else
    echo "FAIL: $1: got '$2', want '$3'"
    failures=$((failures + 1))
  fi
}

mkdir "$work/bin"
printf '#!/bin/sh\necho 11\n' >"$work/bin/getconf"
# Says how many processes it was told to run, and runs nothing.
# shellcheck disable=SC2016
printf '#!/bin/sh\nwhile [ $# -gt 0 ]; do [ "$1" = -P ] && echo "$2" >>"$XARGS_LOG"; shift; done\ncat >/dev/null\n' >"$work/bin/xargs"
for tool in shellcheck shfmt; do printf '#!/bin/sh\nexit 0\n' >"$work/bin/$tool"; done
chmod +x "$work/bin/"*

# shellcheck source=cores.sh
. "$repo/scripts/cores.sh"
is "no grant: one per CPU" "$(PATH="$work/bin:$PATH" cores)" 11
is "no grant: the caller's default" "$(cores 4)" 4
is "a grant" "$(WAAAGH_BUILD_CORES=3 cores)" 3
is "a grant over the caller's default" "$(WAAAGH_BUILD_CORES=6 cores 4)" 6
for bad in "" 0 -2 two 3.5 "4 -n 1"; do
  is "WAAAGH_BUILD_CORES='$bad' is no grant" "$(WAAAGH_BUILD_CORES=$bad cores 4)" 4
done

# What each script hands `xargs -P`, with that xargs and getconf first on the PATH.
export XARGS_LOG="$work/xargs"
told() { # VAR=value... -- command...
  : >"$XARGS_LOG"
  local vars=()
  while [[ $1 != -- ]]; do
    vars+=("$1")
    shift
  done
  shift
  env ${vars[@]+"${vars[@]}"} PATH="$work/bin:$PATH" "$@" >/dev/null 2>&1
  sort -u "$XARGS_LOG" | tr '\n' ' '
}
root="$work/root"
mkdir -p "$root/scripts" "$work/profiles"
printf '#!/bin/sh\n' >"$root/scripts/test-a.sh"
: >"$work/none.txt"
: >"$work/profiles/a.profraw"
script_tests=(bash "$repo/scripts/script-tests.sh" --root "$root" --exceptions "$work/none.txt" --slow "$work/none.txt")
prune=(bash "$repo/scripts/coverage-prune.sh" "$work/profiles" "$work/bin/shfmt")

is "lint.sh: one shellcheck per CPU" "$(told -- bash "$repo/scripts/lint.sh" shellcheck)" "11 "
is "lint.sh in a grant" "$(told WAAAGH_BUILD_CORES=3 -- bash "$repo/scripts/lint.sh" shellcheck)" "3 "
is "script-tests.sh: 4" "$(told -- "${script_tests[@]}")" "4 "
is "script-tests.sh in a grant" "$(told WAAAGH_BUILD_CORES=3 -- "${script_tests[@]}")" "3 "
is "script-tests.sh: SCRIPT_TESTS_JOBS over the grant" "$(told WAAAGH_BUILD_CORES=3 SCRIPT_TESTS_JOBS=5 -- "${script_tests[@]}")" "5 "
is "coverage-prune.sh: one per CPU" "$(told -- "${prune[@]}")" "11 "
is "coverage-prune.sh in a grant" "$(told WAAAGH_BUILD_CORES=3 -- "${prune[@]}")" "3 "
is "coverage-prune.sh: COVERAGE_PRUNE_JOBS over the grant" "$(told WAAAGH_BUILD_CORES=3 COVERAGE_PRUNE_JOBS=5 -- "${prune[@]}")" "5 "

[[ $failures == 0 ]] || exit 1
