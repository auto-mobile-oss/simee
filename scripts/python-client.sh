#!/usr/bin/env bash
# The Python client's linters (clients/python, #4126): ruff, its formatter and mypy, at the versions and hashes in its
# uv.lock, installed into clients/python/.venv. Without uv it says so and passes; `--require` (CI) fails.
# `--fix` applies what ruff can fix and formats. The tests are a step of their own and need neither.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../clients/python"
if ! command -v uv >/dev/null 2>&1; then
  echo "python-client: uv isn't installed; nothing checked"
  [[ ${1:-} != --require ]]
  exit
fi
# `--locked` fails when uv.lock is stale. mypy needs 3.11; uv takes one this host has and never downloads one.
uv sync --quiet --locked --only-group dev --no-install-project --python '>=3.11' --no-python-downloads
if [[ ${1:-} == --fix ]]; then
  .venv/bin/ruff check --fix .
  .venv/bin/ruff format .
fi
.venv/bin/ruff check .
.venv/bin/ruff format --check .
.venv/bin/mypy
