#!/usr/bin/env bash
# scripts/issues.py and its hook on planted hostile issues: scripts/pytests/test_issue_gate.py.
set -euo pipefail
cd "$(dirname "$0")/.."
command -v python3 >/dev/null 2>&1 || {
  echo "test-issue-gate: skipped: python3 not installed"
  exit 0
}
python3 -I -B scripts/pytests/test_issue_gate.py
