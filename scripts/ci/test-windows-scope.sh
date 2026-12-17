#!/usr/bin/env bash
# needs: mktemp
# scripts/ci/windows-scope.sh on fixture change lists: what the old windows.yml's paths-ignore skipped.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

check() { # <expected> <name> <path>...
  local want=$1 name=$2
  shift 2
  printf '%s\n' "$@" >"$tmp/list"
  local got
  got="$(bash "$here/windows-scope.sh" "$tmp/list")"
  [[ "$got" == "windows=$want" ]] || {
    echo "test-windows-scope: $name: want windows=$want, got $got" >&2
    exit 1
  }
}

check false "docs only" docs/development.md docs/api.md
check false "website, desktop and Markdown" website/src/main.rs desktop/src/main.rs README.md crates/sim-core/MAP.md
check true "a crate" crates/sim-core/src/lib.rs
check true "a crate beside docs" docs/development.md crates/sim-core/src/lib.rs
check true "the workflow" .github/workflows/ci.yml
check true "a script" scripts/check.sh
check true "a path that only starts like docs" docsx/a.rs

: >"$tmp/list"
[[ "$(bash "$here/windows-scope.sh" "$tmp/list")" == windows=true ]] || {
  echo "test-windows-scope: empty list must run" >&2
  exit 1
}
[[ "$(bash "$here/windows-scope.sh" "$tmp/missing")" == windows=true ]] || {
  echo "test-windows-scope: missing list must run" >&2
  exit 1
}
echo "test-windows-scope: ok"
