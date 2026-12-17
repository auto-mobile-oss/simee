#!/usr/bin/env bash
# needs: grep
# Whether a change reaches the Windows jobs (ci.yml's `windows` and `windows-openh264`), as the
# `paths-ignore` of the old windows.yml said: a change made only of docs/, website/, desktop/
# (their own workspaces; `desktop-windows` checks the desktop on Windows) and Markdown skips them.
#
#   scripts/ci/windows-scope.sh <changed-files>
#
# <changed-files> is one path per line (git diff --name-only). Prints `windows=true` or
# `windows=false`. A missing or empty list prints true: whatever can't be read runs the jobs.
set -euo pipefail

[[ $# -eq 1 ]] || {
  echo "usage: windows-scope.sh <changed-files>" >&2
  exit 2
}
if [[ -s "$1" ]] && ! grep -qvE '^(docs|website|desktop)/|\.md$' "$1"; then
  echo "windows=false"
else
  echo "windows=true"
fi
