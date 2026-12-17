#!/usr/bin/env bash
# scripts/check-feature-unification.py on unit graphs written here: equal feature sets pass; a
# dependency with another feature in one command fails and is named; a workspace crate's own
# features and a crate only one command builds are not differences.
set -euo pipefail
command -v python3 >/dev/null 2>&1 || {
  echo "test-check-feature-unification: skipped: python3 not installed"
  exit 0
}
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

reg='registry+https://github.com/rust-lang/crates.io-index'
unit() { printf '{"pkg_id":"%s","target":{"kind":["%s"]},"features":[%s]}' "$1" "$2" "$3"; }
graph() { printf '{"units":[%s]}' "$1" >"$2"; }

base="$(unit "$reg#num-traits@0.2.19" lib '"std"'),$(unit 'path+file:///w/crates/a#simee-a@1.0.0' lib '')"
graph "$base" "$tmp/base.json"
graph "$base" "$tmp/same.json"
# The same dependency with one more feature, a workspace crate with another feature set, and a
# dependency only this command builds.
graph "$(unit "$reg#num-traits@0.2.19" lib '"std","i128"'),$(unit 'path+file:///w/crates/a#simee-a@1.0.0' lib '"x"'),$(unit "$reg#extra@1.0.0" lib '')" "$tmp/more.json"
graph "$(unit "$reg#num-traits@0.2.19" lib '"std"'),$(unit "$reg#extra@1.0.0" lib '')" "$tmp/other.json"

check() { python3 -I "$here/check-feature-unification.py" --compare "$@" 2>&1; }

check "$tmp/base.json" "$tmp/same.json" "$tmp/other.json" >/dev/null || {
  echo "test-check-feature-unification: agreeing graphs failed" >&2
  exit 1
}
if out=$(check "$tmp/base.json" "$tmp/more.json"); then
  echo "test-check-feature-unification: expected a failure for a feature one command adds" >&2
  exit 1
fi
grep -q "num-traits@0.2.19 (lib): first has \[\], second has \['i128'\]" <<<"$out" || {
  echo "test-check-feature-unification: wrong message: $out" >&2
  exit 1
}
grep -q 'simee-a' <<<"$out" && {
  echo "test-check-feature-unification: reported a workspace crate: $out" >&2
  exit 1
}
echo "test-check-feature-unification: ok"
