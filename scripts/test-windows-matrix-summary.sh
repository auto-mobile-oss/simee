#!/usr/bin/env bash
# scripts/windows-matrix-summary.sh on fixture cell files: every result kind renders, an empty
# directory says no cell reported, a missing directory fails.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fail() {
  echo "test-windows-matrix-summary: $1" >&2
  exit 1
}
tab() { printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$@"; }
tab google_apis 36 ok "6/11 probe /init wrote to /dev/console (x86_boot exit 0)" 12 google_apis-36 >"$tmp/a.tsv"
tab android-wear 33 no-image - 3 android-wear-33 >"$tmp/b.tsv"
tab android-tv 34 failed - 9 android-tv-34 >"$tmp/c.tsv"
tab default 29 no-kernel - 20 default-29 >"$tmp/d.tsv"
out="$(bash "$here/windows-matrix-summary.sh" "$tmp")"
grep -q '| `google_apis` | 36 | provisioned | 6/11 probe' <<<"$out" || fail "ok cell missing: $out"
grep -q '| `android-wear` | 33 | no x86_64 image published |' <<<"$out" || fail "no-image cell missing"
grep -q '| `android-tv` | 34 | provisioning failed |' <<<"$out" || fail "failed cell missing"
grep -q '| `default` | 29 | provisioned, no kernel-ranchu |' <<<"$out" || fail "no-kernel cell missing"
mkdir "$tmp/empty"
bash "$here/windows-matrix-summary.sh" "$tmp/empty" | grep -q 'no cell reported' || fail "empty dir"
if bash "$here/windows-matrix-summary.sh" "$tmp/missing" 2>/dev/null; then fail "a missing directory passed"; fi
echo "test-windows-matrix-summary: ok"
