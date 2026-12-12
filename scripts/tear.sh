#!/usr/bin/env bash
# Runs simee's Tear models (tear/, docs/tear.md) on a binary built from this checkout.
#
#   scripts/tear.sh test [tear test options]   build, then `tear test tear/Cargo.toml --no-build ...`
#   scripts/tear.sh plant [tear test options]  build, then every model's planted bug: each must fail
#   scripts/tear.sh build                      build only
#   scripts/tear.sh summary <log>              a run's results as markdown, replay commands first
#   scripts/tear.sh install                    install the tear CLI at the rev tear/Cargo.toml pins
#
# Why a wrapper: `tear test` decides by file times whether its host binary is fresh, and the CLI
# at the pinned rev watches only the crate's own src/ (anomalyco/tear#7): a change in a path
# dependency (sim-api, emu-vmm, ...) or in Cargo.lock runs the old binary and can pass falsely.
# So this always runs `cargo build --locked` first (a no-op when nothing changed) and passes
# `--no-build`. It also tells tear where cargo put the binary: tear looks in $CARGO_TARGET_DIR or
# <git root>/target, and doesn't read a `build.target-dir` from cargo's config.
#
# Env: TEAR (the tear CLI, default `tear`), CARGO (default `cargo`).
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
manifest="$repo/tear/Cargo.toml"
cargo="${CARGO:-cargo}"
tear="${TEAR:-tear}"

# The tear rev tear-host is pinned to: the CLI speaks its protocol, so install it at the same rev.
rev="$(sed -n 's/^tear-host = .*rev = "\([0-9a-f]\{40\}\)".*/\1/p' "$manifest")"
[[ -n $rev ]] || {
  echo "tear.sh: no tear-host rev in $manifest" >&2
  exit 3
}

usage() {
  sed -n '2,9p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

build() {
  "$cargo" build --locked --manifest-path "$manifest" || {
    echo "tear.sh: cargo build failed; if it says the lock file needs updating, run" >&2
    echo "  cargo metadata --format-version 1 --manifest-path tear/Cargo.toml >/dev/null" >&2
    echo "and commit tear/Cargo.lock (a path dependency gained a dependency)." >&2
    exit 3
  }
  local dir
  dir="$("$cargo" metadata --format-version 1 --no-deps --manifest-path "$manifest" |
    sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
  [[ -n $dir ]] || {
    echo "tear.sh: cargo metadata named no target directory" >&2
    exit 3
  }
  export CARGO_TARGET_DIR="$dir"
}

need_tear() {
  command -v "$tear" >/dev/null 2>&1 && return
  echo "tear.sh: the tear CLI isn't installed; run: scripts/tear.sh install" >&2
  exit 3
}

cmd="${1:-}"
[[ $# -eq 0 ]] || shift
case "$cmd" in
  install)
    exec "$cargo" install --locked --git https://github.com/anomalyco/tear --rev "$rev" tear-cli
    ;;
  build)
    build
    ;;
  test)
    need_tear
    build
    exec "$tear" test "$manifest" --no-build "$@"
    ;;
  plant)
    # Each model plants a bug in the code it drives (`--plant-bug`); a model whose planted bug
    # passes proves nothing, so a PASS here is the failure. tear exits 1 when any test fails.
    need_tear
    build
    log="$(mktemp)"
    trap 'rm -f "$log"' EXIT
    rc=0
    "$tear" test "$manifest" --no-build --plant-bug "$@" >"$log" 2>&1 || rc=$?
    cat "$log"
    # One line per test (`PASS test <id> (<manifest>) ...`), then a summary (`PASS test: ...`).
    mapfile -t passed < <(sed -n 's/^PASS test \([^ :]*\) .*/\1/p' "$log")
    failed="$(grep -c '^FAIL test [^:]' "$log" || true)"
    if [[ ${#passed[@]} -gt 0 ]]; then
      echo "tear.sh: these models' planted bugs passed (give each a bug that fails, docs/tear.md):" >&2
      printf '  %s\n' "${passed[@]}" >&2
      exit 1
    fi
    if [[ $rc -ne 1 || $failed -eq 0 ]]; then
      echo "tear.sh: expected every planted bug to fail (exit 1), got exit $rc and $failed failures" >&2
      exit 3
    fi
    echo "tear.sh: all $failed planted bugs failed, as they must"
    ;;
  summary)
    # For a CI job summary: each test's result line, and for a failure its assertion and the
    # command that replays it (tear prints `  failed:` and `  replay:` under the `FAIL test` line).
    [[ $# -eq 1 && -f $1 ]] || {
      echo "tear.sh: summary takes one log file" >&2
      exit 3
    }
    echo "### Tear models"
    echo
    if ! grep -q '^\(PASS\|FAIL\)' "$1"; then
      echo "No results: the run ended before tear reported (see the log)."
      exit 0
    fi
    awk '
      /^(PASS|FAIL)/ { print "- " $0; next }
      /^  failed: / { sub(/^  failed: /, ""); print "  - failed: `" $0 "`"; next }
      /^  masked: / { sub(/^  /, ""); print "  - " $0; next }
      /^  replay: / { sub(/^  replay: /, ""); print "  - replay: `scripts/tear.sh test " substr($0, index($0, "--test")) "`"; next }
    ' "$1"
    ;;
  -h | --help | help)
    usage
    ;;
  *)
    usage >&2
    exit 3
    ;;
esac
