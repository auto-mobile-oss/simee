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
tab android-xr 36 timed-out "boot (image provisioned)" - android-xr-36 >"$tmp/e.tsv"
out="$(bash "$here/windows-matrix-summary.sh" "$tmp")"
# The patterns below hold markdown backticks on purpose: single quotes keep them literal.
# shellcheck disable=SC2016
grep -q '| `google_apis` | 36 | provisioned | 6/11 probe' <<<"$out" || fail "ok cell missing: $out"
# shellcheck disable=SC2016
grep -q '| `android-wear` | 33 | no x86_64 image published |' <<<"$out" || fail "no-image cell missing"
# shellcheck disable=SC2016
grep -q '| `android-tv` | 34 | provisioning failed |' <<<"$out" || fail "failed cell missing"
# shellcheck disable=SC2016
grep -q '| `default` | 29 | provisioned, no kernel-ranchu |' <<<"$out" || fail "no-kernel cell missing"
# shellcheck disable=SC2016
grep -q '| `android-xr` | 36 | timed out (boot (image provisioned)) | - | - |' <<<"$out" || fail "timed-out cell missing: $out"
mkdir "$tmp/empty"
# Greps read a captured string, not a pipe: under pipefail `grep -q` closing early would
# SIGPIPE the writer and fail the line.
empty="$(bash "$here/windows-matrix-summary.sh" "$tmp/empty")"
failed="$(BUILD_RESULT=failure bash "$here/windows-matrix-summary.sh" "$tmp/empty")"
grep -q 'no cell reported' <<<"$empty" || fail "empty dir"
grep -q 'build job failure' <<<"$failed" || fail "build failure not named"
# The timed-out form: no row yet, an interim "booting" row, and a finished row left alone.
bash "$here/windows-matrix-cell.sh" --timed-out t1 30 "$tmp/to"
grep -q $'timed-out\tprovisioning' <<<"$(cut -f3,4 "$tmp/to/t1-30.tsv")" || fail "no-row timeout"
tab t2 30 ok booting 5 t2-30 >"$tmp/to/t2-30.tsv"
bash "$here/windows-matrix-cell.sh" --timed-out t2 30 "$tmp/to"
grep -q $'timed-out\tboot' "$tmp/to/t2-30.tsv" || fail "booting timeout"
tab t3 30 ok "6/11 x" 5 t3-30 >"$tmp/to/t3-30.tsv"
bash "$here/windows-matrix-cell.sh" --timed-out t3 30 "$tmp/to"
grep -q $'\tok\t6/11' "$tmp/to/t3-30.tsv" || fail "finished row overwritten"
if bash "$here/windows-matrix-summary.sh" "$tmp/missing" 2>/dev/null; then fail "a missing directory passed"; fi
echo "test-windows-matrix-summary: ok"
