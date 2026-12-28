#!/usr/bin/env bash
# needs: grep, python3
# Whether a pull request waits for `ci.yml`'s macOS `lint-test` (#4220). A push to main runs it in
# `post-merge-mac.yml`, scoped by push-mac-scope.sh; a pull request starts it only when it needs a Mac
# to tell: the `ci:mac` label (MAC_LABEL=true), or a change to code only a Mac can check: the
# crates of ci-scope.py's MAC_ONLY_CRATES (CoreSimulator, Hypervisor.framework, audio, gfxstream), the
# on-device iOS projects, and the macOS CI files themselves (the Mac workflows, actions, scripts and
# the list of crates the Mac tests). Everything else a Mac could tell apart is linted for macOS by
# `mac-cross-lint` and tested on Linux; the post-merge run covers the rest. The merge queue, the nightly run and
# manual runs are unchanged: they always start it (its own scope conditions still apply).
#
# `lint-test`'s `if:` ANDs this with the scopes it already read (`mac`, `desktop_mac`, ...), so
# the label never starts a job for a change that reaches nothing on the Mac.
#
#   [EVENT_NAME=<event>] [MAC_LABEL=true] [SCOPE_PY=...] scripts/ci/mac-pr-scope.sh <changed-files>
#
# <changed-files> is one path per line. Prints `pr_mac=true` or `pr_mac=false`. A missing or empty
# list, or a ci-scope.py that fails, prints true: whatever can't be read keeps the guard.
set -uo pipefail

[[ $# -eq 1 ]] || {
  echo "usage: mac-pr-scope.sh <changed-files>" >&2
  exit 2
}
[[ ${EVENT_NAME:-} == pull_request ]] || {
  echo "pr_mac=true"
  exit 0
}
if [[ ! -s "$1" || ${MAC_LABEL:-} == true ]]; then
  echo "pr_mac=true"
  exit 0
fi
if ! dirs=$(python3 "${SCOPE_PY:-scripts/ci-scope.py}" mac-only-dirs) || [[ -z $dirs ]]; then
  echo "mac-pr-scope: ci-scope.py mac-only-dirs failed: running the Mac job" >&2
  echo "pr_mac=true"
  exit 0
fi
# Crate directories (with the slash, so `crates/sim-audio-x` doesn't match), then the fixed paths.
pattern="^($(paste -sd'|' - <<<"$dirs"))/"
pattern+='|^ondevice/ios/'
pattern+='|^\.github/workflows/post-merge-mac\.yml$|^\.github/actions/(macos-lint|self-hosted-mac)/'
pattern+='|^scripts/ci/([a-z-]*mac[a-z-]*)\.sh$|^scripts/(xcode-env|ondevice-build)\.sh$|^\.config/macos-tests\.txt$'
if grep -qE "$pattern" "$1"; then
  echo "pr_mac=true"
else
  echo "pr_mac=false"
fi
