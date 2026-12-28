#!/usr/bin/env bash
# Runs test_session.py: session.py against a stand-in for AWS, with no network and no account.
set -euo pipefail
exec python3 "$(dirname "$0")/test_session.py"
