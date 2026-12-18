#!/usr/bin/env bash
# needs: grep
# Whether a change starts `ci.yml`'s Windows test jobs (`windows` and `windows-openh264`), #4219.
# Pushes to main, the nightly run and manual runs always run them. A pull request (and a merge
# queue group) runs them only when it needs Windows to tell: the `ci:windows` label
# (WINDOWS_LABEL=true), or a change to a Windows-only file: `host_windows.rs`, `sim-winpipe`,
# `emu-whpx`, or any path with `windows` in it (the Windows workflows, scripts and modules).
# Shared code is linted for Windows by the Linux `windows-cross-lint` job, so it doesn't wait on a
# Windows runner; main tests it after the merge. A change of only docs, website, desktop and
# Markdown never matches a path (`desktop-windows` checks the desktop).
#
#   [EVENT_NAME=<event>] [WINDOWS_LABEL=true] scripts/ci/windows-scope.sh <changed-files>
#
# <changed-files> is one path per line (git diff --name-only). Prints `windows=true` or
# `windows=false`. A missing or empty list prints true: whatever can't be read runs the jobs.
set -euo pipefail

[[ $# -eq 1 ]] || {
  echo "usage: windows-scope.sh <changed-files>" >&2
  exit 2
}
case "${EVENT_NAME:-}" in
  pull_request | merge_group) ;;
  *)
    echo "windows=true"
    exit 0
    ;;
esac
if [[ ! -s "$1" || ${WINDOWS_LABEL:-} == true ]]; then
  echo "windows=true"
  exit 0
fi
# What is left once docs, website, desktop and Markdown are set aside.
rest=$(grep -vE '^(docs|website|desktop)/|\.md$' "$1" || true)
if grep -qiE '^(crates/sim-winpipe|crates/emu-whpx)/|windows' <<<"$rest"; then
  echo "windows=true"
else
  echo "windows=false"
fi
