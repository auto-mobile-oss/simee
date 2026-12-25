#!/usr/bin/env bash
# What .github/workflows/x86-stubs-lab.yml runs. Each lab branch has its own. This one: the miss stub's prototype against the tests.
set -euo pipefail
cargo test --locked --no-fail-fast -p simee-emu-x86run -p simee-emu-x86soft
