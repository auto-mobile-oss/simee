#!/usr/bin/env bash
# Checks each tracked Cargo.lock against the RustSec advisory database with cargo-deny (#3944).
#
#   scripts/ci/audit.sh [LOCKFILE...]
#
# With no argument it finds every tracked Cargo.lock (`git ls-files`): the root's, desktop/, website/
# and tear/. Each runs `cargo deny --locked --all-features --manifest-path DIR/Cargo.toml --config
# deny.toml check advisories` (the flags go before `check`; after it cargo-deny rejects them).
# `--all-features`: without it cargo-deny leaves out the optional crates, the codecs among them. The
# result of each lockfile is one of:
#   clean       exit 0
#   advisories  cargo-deny failed and its JSON diagnostics name at least one advisory
#   not checked cargo-deny failed with no advisory named: a config or tool failure (a bad deny.toml,
#               no network for the advisory database), which must never read as an advisory
# Every lockfile is checked and reported; the worst result wins: exit 0 all clean, 1 advisories,
# 2 not checked. docs/development.md "Advisory audit".
#
# Env: AUDIT_CONFIG (default deny.toml at the repo root), GITHUB_OUTPUT (when set, `result=`
#      clean|advisories|not-checked and `advisories=` the IDs, comma separated, are appended to it).
set -uo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
config=${AUDIT_CONFIG:-$root/deny.toml}
cd "$root" || exit 2

if [ $# -gt 0 ]; then
  lockfiles=("$@")
else
  mapfile -t lockfiles < <(git ls-files '*Cargo.lock')
fi
[ ${#lockfiles[@]} -gt 0 ] || {
  echo "audit: no Cargo.lock found" >&2
  exit 2
}

worst=0
all_ids=()
summary=()
for lock in "${lockfiles[@]}"; do
  dir=$(dirname "$lock")
  out=$(mktemp "${TMPDIR:-/tmp}/audit.XXXXXX")
  cargo deny --locked --all-features --manifest-path "$dir/Cargo.toml" --config "$config" --format json \
    check advisories >"$out" 2>&1
  rc=$?
  # Diagnostics are JSON lines; the ones for advisories carry `fields.advisory.id` and `.package`.
  ids=$(jq -Rr 'fromjson? | select(.type == "diagnostic") | .fields.advisory.id // empty' "$out" 2>/dev/null |
    sort -u | paste -sd, -)
  crates=$(jq -Rr 'fromjson? | select(.type == "diagnostic" and .fields.advisory) |
    .fields.advisory.id + " " + (.fields.graphs[0].Krate.name // "?") + " " + (.fields.graphs[0].Krate.version // "")' \
    "$out" 2>/dev/null | sort -u)
  if [ "$rc" -eq 0 ]; then
    status=clean
    level=0
  elif [ -n "$ids" ]; then
    status=advisories
    level=1
  else
    status="not checked"
    level=2
  fi
  echo "$lock: $status${ids:+ ($ids)}"
  if [ "$level" -eq 2 ]; then
    echo "  cargo-deny failed (exit $rc) without naming an advisory; last lines:"
    tail -n 5 "$out" | cut -c1-300 | sed 's/^/    /'
  elif [ -n "$crates" ]; then
    printf '  %s\n' "${crates//$'\n'/$'\n'  }"
  fi
  [ -z "$ids" ] || {
    IFS=, read -ra new <<<"$ids"
    all_ids+=("${new[@]}")
  }
  summary+=("$lock: $status")
  rm -f "$out"
  [ "$level" -le "$worst" ] || worst=$level
done

case $worst in
  0) result=clean ;;
  1) result=advisories ;;
  *) result=not-checked ;;
esac
echo "audit: $result"
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  {
    echo "result=$result"
    echo "advisories=$(printf '%s\n' "${all_ids[@]:-}" | sort -u | paste -sd, -)"
  } >>"$GITHUB_OUTPUT"
fi
exit "$worst"
