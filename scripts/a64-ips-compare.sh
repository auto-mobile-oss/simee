#!/usr/bin/env bash
# The arm64 interpreter's instructions a second before and after a change, on this host, alternating
# the two builds so that the host's drift lands on both (crates/emu-a64interp/tests/ips.rs):
#
#   scripts/a64-ips-compare.sh [BASE_REF] [ROUNDS]
#
# BASE_REF (default origin/main) is built in a temporary worktree with this tree's benchmark files copied
# over it, so a base that predates the benchmark runs the same programs. Each build first runs the benchmark's
# checks, so a speed-up that changes what the interpreter computes fails here. Prints one row per program:
# the median of ROUNDS (default 5) rounds for each build and their ratio. Not publishable on a shared host
# (docs/research/bench-protocol.md).
set -euo pipefail
cd "$(dirname "$0")/.."

base_ref=${1:-origin/main}
rounds=${2:-5}
package=simee-emu-a64interp
files=(crates/emu-a64interp/tests/ips.rs crates/emu-a64interp/tests/ips)

work=$(mktemp -d)
cleanup() {
  git worktree remove --force "$work/base" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

git worktree add -q --detach "$work/base" "$base_ref"
for f in "${files[@]}"; do
  mkdir -p "$work/base/$(dirname "$f")"
  rm -rf "${work:?}/base/$f"
  cp -R "$f" "$work/base/$f"
done

# The test binary a build leaves, after its checks pass.
build() {
  local dir=$1 target=$2
  (cd "$dir" && CARGO_TARGET_DIR=$target cargo test --release -p "$package" --test ips >&2 &&
    CARGO_TARGET_DIR=$target cargo test --release -p "$package" --test ips --no-run --message-format=json |
    sed -n 's/.*"executable":"\([^"]*\/ips-[0-9a-f]*\)".*/\1/p' | tail -1)
}
before=$(build "$work/base" "$work/target-base")
after=$(build "$PWD" "${CARGO_TARGET_DIR:-$PWD/target}")

for round in $(seq "$rounds"); do
  for pair in "before:$before" "after:$after"; do
    which=${pair%%:*}
    bin=${pair#*:}
    SIMEE_IPS_ROUNDS=1 "$bin" --ignored --nocapture 2>/dev/null | sed -n "s/^ips \([a-z0-9]*\) \([0-9.]*\).*/\1 $which \2/p" >>"$work/rates"
  done
  echo "round $round of $rounds done" >&2
done

python3 -I - "$work/rates" <<'PY'
import statistics
import sys

rates = {}
order = []
for line in open(sys.argv[1]):
    name, which, rate = line.split()
    if name not in order:
        order.append(name)
    rates.setdefault((name, which), []).append(float(rate))
print(f"{'program':<8} {'before':>8} {'after':>8} {'ratio':>6}   (million guest instructions a second, median)")
for name in order:
    before = statistics.median(rates[(name, "before")])
    after = statistics.median(rates[(name, "after")])
    print(f"{name:<8} {before:>8.1f} {after:>8.1f} {after / before:>6.2f}")
PY
