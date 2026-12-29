#!/usr/bin/env bash
# needs: mktemp
# scripts/ci/mac-pr-scope.sh on fixture change lists: which pull requests wait for the Mac (#4220).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
export SCOPE_PY="$here/../ci-scope.py"
cd "$here/../.."
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

check() { # <expected> <name> <path>...   (the event is $EVENT_NAME, the label $MAC_LABEL)
  local want=$1 name=$2
  shift 2
  printf '%s\n' "$@" >"$tmp/list"
  local got
  got="$(bash "$here/mac-pr-scope.sh" "$tmp/list")"
  [[ "$got" == "pr_mac=$want" ]] || {
    echo "test-mac-pr-scope: $name ($EVENT_NAME, label ${MAC_LABEL:-none}): want pr_mac=$want, got $got" >&2
    exit 1
  }
}

# The merge queue, the nightly run, dispatches and pushes: unchanged, always true.
for EVENT_NAME in merge_group schedule workflow_dispatch push ""; do
  export EVENT_NAME
  check true "docs only" docs/development.md
  check true "shared code" crates/sim-core/src/lib.rs
done

export EVENT_NAME=pull_request
unset MAC_LABEL
check false "docs only" docs/development.md
check false "shared code" crates/sim-core/src/lib.rs
check false "the desktop" desktop/src/main.rs
check false "the workflow" .github/workflows/ci.yml
check false "a Linux-only script" scripts/check.sh
check false "a crate that only starts like a Mac-only one" crates/sim-audio-extra/src/lib.rs
check false "a Windows workflow" .github/workflows/windows.yml
check true "sim-coresim" crates/sim-coresim/src/lib.rs
check true "emu-hvf" crates/emu-hvf/src/vcpu.rs
check true "sim-audio" crates/sim-audio/src/lib.rs
check true "emu-gfxstream" crates/emu-gfxstream/src/lib.rs
check true "the on-device iOS project" ondevice/ios/project.yml
check true "the post-merge Mac workflow" .github/workflows/post-merge-mac.yml
check true "the self-hosted Mac action" .github/actions/self-hosted-mac/action.yml
check false "the macOS lint action, which only the nightly run uses" .github/actions/macos-lint/action.yml
check true "the routing script" scripts/ci/mac-pool-routing.sh
check true "this script" scripts/ci/mac-pr-scope.sh
check true "the Mac's crate list" .config/macos-tests.txt
check true "a Mac file beside docs" docs/development.md crates/sim-coresim/src/lib.rs

export MAC_LABEL=true
check true "the label on shared code" crates/sim-core/src/lib.rs
check true "the label on docs only" docs/development.md
export MAC_LABEL=false
check false "a false label" docs/development.md

# An empty or missing list, and a ci-scope.py that fails, keep the guard.
unset MAC_LABEL
: >"$tmp/empty"
[[ $(bash "$here/mac-pr-scope.sh" "$tmp/empty") == pr_mac=true ]] || {
  echo "test-mac-pr-scope: empty list must run" >&2
  exit 1
}
[[ $(bash "$here/mac-pr-scope.sh" "$tmp/none") == pr_mac=true ]] || {
  echo "test-mac-pr-scope: missing list must run" >&2
  exit 1
}
printf 'docs/a.md\n' >"$tmp/list"
[[ $(SCOPE_PY=/bin/false bash "$here/mac-pr-scope.sh" "$tmp/list" 2>/dev/null) == pr_mac=true ]] || {
  echo "test-mac-pr-scope: a failing ci-scope must run" >&2
  exit 1
}
echo "test-mac-pr-scope: ok"
