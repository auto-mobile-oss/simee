#!/usr/bin/env bash
# needs: cargo-nextest, and on Linux /dev/kvm, Chromium, Node, sqlite3 and the Android SDK
# The workspace tests that mek's machines can't run: these pass there without testing anything, because the program or
# device they need isn't there and they skip themselves (measured 2026-12-26: 44 tests that run on GitHub's or
# Namespace's runners and not on mek's). ci.yml's `linux-host` runs them on a GitHub runner when mek has `linux`.
#
# A test that skips itself here fails the job: nowhere else runs it before the merge.
#
#   scripts/ci/linux-host-tests.sh            run them
#   scripts/ci/linux-host-tests.sh --filter   print the nextest filterset
#
# Whole modules and binaries, so a new test beside these is in without a change here. When a test starts to need a
# program that mek/pull-request.js's machines don't have, add its module.
set -uo pipefail

filter="package(=simee-emu-x86diff)"
filter+=" + binary_id(=simee-whep-tests::mcp_view)"
filter+=" + (package(=simee-android) & test(/^(ui|settings_agent|compose_inspector)::tests::/))"
filter+=" + (package(=simee-api) & test(/^db::tests::/))"
filter+=" + (package(=simee-mcp) & test(/^app::tests::/))"

case ${1:-} in
  --filter)
    echo "$filter"
    exit 0
    ;;
  "") ;;
  *)
    echo "usage: linux-host-tests.sh [--filter]" >&2
    exit 2
    ;;
esac

log=$(mktemp)
trap 'rm -f "$log"' EXIT
# `linux`'s own selection and features, so the crates its cache entry holds are the ones this builds.
SIMEE_REQUIRE_CHROME=1 SIMEE_REQUIRE_NODE=1 cargo nextest run --locked --workspace --tests \
  --features simee/openh264,simee/hevc,simee/vp9,simee/av1 --cargo-profile ci --hide-progress-bar \
  --test-threads 8 --success-output immediate -E "$filter" 2>&1 | tee "$log"
rc=${PIPESTATUS[0]}
((rc == 0)) || exit "$rc"

# What a kernel counts differs from runner to runner (crates/emu-x86diff/tests/kvm.rs), so that one may.
skips=$(grep -E '^ *(SKIP|SKIPPED|skipped|skipping)([ :]|$)' "$log" | grep -v "this kernel doesn't count what KVM emulates")
if [[ -n $skips ]]; then
  echo "::error::a test skipped itself, and mek can't run it either: install what it needs"
  sort -u <<<"$skips"
  exit 1
fi
