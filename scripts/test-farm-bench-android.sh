#!/usr/bin/env bash
# Tests for scripts/farm-bench-android.sh's `settle_at` (#2718): when a device counts as settled,
# replayed on synthetic CPU traces. A tumbling 5 s window, restarted after each busy one, made
# single-device settle time bimodal (about 18 s or about 24 s): a guest tail a fraction of a
# second longer cost a whole window. A trailing window checked on every sample moves with it.
#
#   scripts/test-farm-bench-android.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1${3:+: $3}"
    fails=$((fails + 1))
  fi
}
eval "$(sed -n '/^settle_at() {/,/^}/p' "$here/farm-bench-android.sh")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
# A trace from boot (t=0), a sample every 0.25 s for 40 s: the emu process at 200% of a core
# until $1 s, then 10%. Lines are "t cpu_seconds".
busy_until() {
  awk -v e="$1" 'BEGIN { c = 0; for (i = 0; i <= 160; i++) { t = i * 0.25; printf "%.2f %.4f\n", t, c; c += (t < e ? 2.0 : 0.1) * 0.25 } }' >"$2"
}
near() { awk -v a="$1" -v b="$2" -v d="$3" 'BEGIN { x = a - b; if (x < 0) x = -x; exit !(a != "" && x <= d) }'; }

# Busy until 11.2 s against 11.5 s: the 60% mean over the trailing 5 s is first reached about
# 3.7 s after the busy part ends (200a + 10(5 - a) < 300 for a < 1.32 s of it in the window).
busy_until 11.2 "$tmp/a"
busy_until 11.5 "$tmp/b"
a=$(settle_at "$tmp/a" 5 60)
b=$(settle_at "$tmp/b" 5 60)
check "settles about 3.7 s after the busy part ends" "$(near "$a" 14.9 0.3 && echo ok)" "got '$a', want 14.9"
check "a tail 0.3 s longer settles about 0.3 s later, not a window later" "$(near "$b" 15.2 0.3 && echo ok)" "got '$b' after '$a'"

busy_until 0 "$tmp/idle"
check "an idle device settles one window after boot, not before" "$(near "$(settle_at "$tmp/idle" 5 60)" 5 0.01 && echo ok)"
busy_until 100 "$tmp/busy"
check "a device busy throughout never settles" "$([ -z "$(settle_at "$tmp/busy" 5 60)" ] && echo ok)"
: >"$tmp/empty"
check "no samples, no settle" "$([ -z "$(settle_at "$tmp/empty" 5 60)" ] && echo ok)"
# Sparse samples (a loaded host polls late): the window is the latest sample at least S old.
# At 9 s: from 3 s, 5% (settled); from boot it would be 70%.
printf '0 0\n3 6\n7 6.2\n9 6.3\n' >"$tmp/sparse"
check "a late sample measures from the latest sample at least S old" "$(near "$(settle_at "$tmp/sparse" 5 60)" 9 0.01 && echo ok)"

[ "$fails" -eq 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
