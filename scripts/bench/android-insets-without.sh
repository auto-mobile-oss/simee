#!/usr/bin/env bash
# Builds the simee that android-insets.py compares against (#4587 item 3): this checkout with a
# native reader that skips the window manager's dump, so `observe` has no `insets`.
#
#   scripts/bench/android-insets-without.sh DIR
#
# DIR (new) gets a worktree of HEAD with that one change, its rebuilt dex and a release build; the
# binary's path is the last line printed. Needs what crates/sim-android/native/build.sh does (JDK 21).
# Remove it with `git worktree remove --force DIR`. A product build is never made this way.
set -euo pipefail
[ $# = 1 ] && [ ! -e "$1" ] || {
  echo "usage: $0 DIR (which must not exist)" >&2
  exit 2
}
repo=$(cd "$(dirname "$0")/../.." && pwd)
git -C "$repo" worktree add -q --detach "$1" HEAD
dir=$(cd "$1" && pwd)
java="$dir/crates/sim-android/native/SimeeUi.java"
head='    static void addInsets(TreeMap<Integer, Object> described, Map<Integer, Display> shown) {'
[ "$(grep -cF "$head" "$java")" = 1 ] || {
  echo "$0: addInsets is not where it was in SimeeUi.java" >&2
  exit 1
}
awk -v head="$head" '{ print } $0 == head { print "        if (described != null) {\n            return;\n        }" }' "$java" >"$java.new"
mv "$java.new" "$java"
"$dir/crates/sim-android/native/build.sh" >&2
(cd "$dir" && CARGO_TARGET_DIR="$dir/target" cargo build -q --release -p simee)
echo "$dir/target/release/simee"
