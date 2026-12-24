#!/usr/bin/env bash
# Tests for scripts/automobile-direct.py (#4749), with no device: its rows are the harness lists'
# calls, and only a call that was read back and used no stock tool passes.
#
#   scripts/test-automobile-direct.sh
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
exec python3 -I "$here/automobile-direct/test_direct.py"
