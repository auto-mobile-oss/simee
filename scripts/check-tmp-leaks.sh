#!/usr/bin/env bash
# Runs a command (the workspace tests) with a private $TMPDIR and fails if it leaves test
# directories behind (#2754): tests that name a directory under the temp directory themselves
# leave one per run, and self-hosted runners never reboot.
#
#   scripts/check-tmp-leaks.sh -- cargo nextest run --workspace --no-fail-fast
#
# What counts as a leak: an entry named simee-*, sa-*, tlc-*, emu-* or sim-*, except
# `simee-state-*` (a test process's private state directory: a static is never dropped, so the
# next process that makes one removes it, `private_state_dir` in sim-api) and
# `simee-ui-classes-*` (the Java UI server's harness classes, content-addressed and shared by the
# tests of every process, `harness_classes` in sim-android). Fix a leak with a
# guard that removes the directory on drop (`sim_core::scratch::Scratch`, `sim_api::TestStore`).
# The command's own exit status wins when it fails.
set -uo pipefail

[[ ${1:-} == -- ]] && shift
if [[ $# -eq 0 ]]; then
  echo "usage: scripts/check-tmp-leaks.sh -- command [args...]" >&2
  exit 2
fi

# Short on purpose: a long TMPDIR breaks the tests that bind Unix sockets.
tmp=$(mktemp -d /tmp/simee-leaks.XXXXXX) || exit 2
trap 'rm -rf "$tmp"' EXIT

env TMPDIR="$tmp" "$@"
status=$?
[[ $status -eq 0 ]] || exit "$status"

shopt -s nullglob dotglob
leaked=()
for e in "$tmp"/simee-* "$tmp"/sa-* "$tmp"/tlc-* "$tmp"/emu-* "$tmp"/sim-*; do
  case $(basename "$e") in simee-state-* | simee-ui-classes-*) ;; *) leaked+=("$(basename "$e")") ;;
  esac
done
if [[ ${#leaked[@]} -gt 0 ]]; then
  echo "check-tmp-leaks: the run left ${#leaked[@]} test director(ies) in \$TMPDIR (#2754):" >&2
  printf '  %s\n' "${leaked[@]}" | sort | head -40 >&2
  echo "  fix: have the test hold a guard that removes its directory on drop (sim_core::scratch::Scratch)" >&2
  exit 1
fi
echo "check-tmp-leaks: no test directory left behind"
