#!/usr/bin/env bash
# needs: python3
# scripts/bench/arm64-trap.sh without a guest or a Linux host: its parser, and the runs it refuses.
set -euo pipefail
cd "$(dirname "$0")/../.."

python3 -I scripts/bench/arm64-trap.py test >/dev/null

fail() {
  echo "test-arm64-trap: $*" >&2
  exit 1
}
status() {
  local got=0
  "$@" >/dev/null 2>&1 || got=$?
  echo "$got"
}
[ "$(status scripts/bench/arm64-trap.sh --help)" = 0 ] || fail "--help failed"
[ "$(status scripts/bench/arm64-trap.sh --arms nonsense)" = 2 ] || fail "an unknown arm was taken"
[ "$(status scripts/bench/arm64-trap.sh --calls)" = 2 ] || fail "--calls with no number was taken"
if [ "$(uname -s)-$(uname -m)" != Linux-aarch64 ]; then
  [ "$(status scripts/bench/arm64-trap.sh --build-only)" = 3 ] || fail "a host that can't measure wasn't skipped"
fi
echo "test-arm64-trap: ok"
