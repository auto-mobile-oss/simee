#!/usr/bin/env bash
# main's last commits replayed in order over one target directory: what a build costs when the
# previous commit's workspace artifacts are still there.
#   MODE=mtime  no incremental; only changed files get a new mtime (a cache that keeps workspace
#               crates, plus restored mtimes): cargo rebuilds the changed crates and their dependents.
#   MODE=incr   incremental on; every source touched before each build (a fresh checkout over a
#               cache that keeps workspace crates and target/ci/incremental).
set -euo pipefail
source .ci-speed/lib.sh
MODE=${MODE:?}
N=${N:-12}
BUILD=(cargo nextest run --locked --workspace --cargo-profile ci --no-run --timings)
if [ "$MODE" = incr ]; then export CARGO_INCREMENTAL=1 CARGO_PROFILE_CI_INCREMENTAL=true; fi
size() { printf '%s\t%s\n' "$1" "$(du -sm "$2" | cut -f1)" | tee -a "$OUT/sizes-mb.tsv"; }
packed() {
  local start end
  start=$(now)
  tar -C "$2" -cf - . | zstd -T0 -3 -q -o "$RUNNER_TEMP/pack.tar.zst"
  end=$(now)
  printf '%s\t%s\t%s\n' "$1-zstd" "$(du -sm "$RUNNER_TEMP/pack.tar.zst" | cut -f1)" "$(awk -v a="$start" -v b="$end" 'BEGIN { printf "%.1fs", b - a }')" | tee -a "$OUT/sizes-mb.tsv"
  rm -f "$RUNNER_TEMP/pack.tar.zst"
}
# main's commits: this branch's own (subject "ci-speed: ...") sit on top of them.
mapfile -t commits < <(git log --first-parent --format='%H %s' -n 40 HEAD | grep -v '^[0-9a-f]* ci-speed: ' | head -n "$((N + 1))" | cut -d' ' -f1 | tac)
tree() { git restore --source="$1" --staged --worktree -- . ':!.ci-speed' ':!.github'; }
prev=
i=0
for c in "${commits[@]}"; do
  tree "$c"
  short=$(git rev-parse --short "$c")
  if [ -z "$prev" ]; then
    t "cold-$short" "${BUILD[@]}"
    size target-after-cold target
    packed target-after-cold target
    if [ "$MODE" = incr ]; then size incremental-after-cold target/ci/incremental; packed incremental-after-cold target/ci/incremental; fi
  else
    {
      printf '%s\t%s\t' "$i" "$short"
      git diff --name-only "$prev" "$c" -- . ':!.ci-speed' ':!.github' | awk -F/ '
        $1 == "crates" || $1 == "apps" { seen[$1 "/" $2] = 1; next }
        { seen[$1] = 1 }
        END { for (k in seen) printf "%s ", k; print "" }'
    } | tee -a "$OUT/commits.tsv"
    [ "$MODE" = incr ] && touch_workspace
    t "step$i-$short" "${BUILD[@]}"
  fi
  prev=$c
  i=$((i + 1))
done
size target-after-replay target
if [ "$MODE" = incr ]; then size incremental-after-replay target/ci/incremental; packed incremental-after-replay target/ci/incremental; fi
# The same machine's cost of what CI does today: every workspace crate rebuilt, no incremental.
touch_workspace
t all-dirty-plain env CARGO_INCREMENTAL=0 CARGO_PROFILE_CI_INCREMENTAL=false "${BUILD[@]}"
git restore --source=HEAD --staged --worktree -- .
summary
{ echo; echo '```text'; cat "$OUT/commits.tsv"; cat "$OUT/sizes-mb.tsv"; echo '```'; } >> "$GITHUB_STEP_SUMMARY"
