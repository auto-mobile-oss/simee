#!/usr/bin/env bash
# needs: mktemp
# scripts/ci/windows-scope.sh on fixture change lists: what the old windows.yml's paths-ignore skipped.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

check() { # <expected> <name> <path>...   (the event is $EVENT_NAME, the label $WINDOWS_LABEL)
  local want=$1 name=$2
  shift 2
  printf '%s\n' "$@" >"$tmp/list"
  local got
  got="$(bash "$here/windows-scope.sh" "$tmp/list")"
  [[ "$got" == "windows=$want" ]] || {
    echo "test-windows-scope: $name ($EVENT_NAME, label ${WINDOWS_LABEL:-none}): want windows=$want, got $got" >&2
    exit 1
  }
}

# Pushes, the nightly run and manual runs: every change, docs included.
for EVENT_NAME in push schedule workflow_dispatch ""; do
  export EVENT_NAME
  check true "docs only" docs/development.md docs/api.md
  check true "a crate" crates/sim-core/src/lib.rs
  check true "a crate beside docs" docs/development.md crates/sim-core/src/lib.rs
  check true "the workflow" .github/workflows/ci.yml
  check true "a path that only starts like docs" docsx/a.rs
done

# Pull requests and merge groups: only a Windows-only file or the label.
for EVENT_NAME in pull_request merge_group; do
  export EVENT_NAME
  unset WINDOWS_LABEL
  check false "docs only" docs/development.md
  check false "shared code" crates/sim-core/src/lib.rs
  check false "the workflow" .github/workflows/ci.yml
  check false "a script" scripts/check.sh
  check false "a doc about windows" docs/design/desktop-windows.md
  check true "host_windows.rs" apps/emu/src/host_windows.rs
  check true "sim-winpipe" crates/sim-winpipe/src/lib.rs
  check true "emu-whpx" crates/emu-whpx/src/lib.rs
  check true "a windows module" crates/emu-sparse/src/windows.rs
  check true "a windows workflow" .github/workflows/windows.yml
  check true "a windows file beside shared code" crates/sim-core/src/lib.rs scripts/ci/windows-scope.sh
  check false "a path that only holds 'win'" crates/winit-shim/src/lib.rs
  export WINDOWS_LABEL=true
  check true "the label on shared code" crates/sim-core/src/lib.rs
  check true "the label on docs only" docs/development.md
  unset WINDOWS_LABEL
done
unset EVENT_NAME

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
