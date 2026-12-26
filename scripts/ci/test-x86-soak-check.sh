#!/usr/bin/env bash
# Tests for scripts/ci/x86-soak-check.py on excerpts of real logs (scripts/ci/testdata/x86-soak/provenance.jsonc), and for
# scripts/ci/x86-starts-check.py:
#
#   bash scripts/ci/test-x86-soak-check.sh
set -euo pipefail
if ! command -v python3 >/dev/null 2>&1; then
  echo "skip x86-soak-check test: python3 not installed"
  exit 0
fi
python3 -I "$(dirname "$0")/x86-starts-check-tests.py"
exec python3 -I "$(dirname "$0")/x86-soak-check-tests.py"
