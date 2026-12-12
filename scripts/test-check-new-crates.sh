#!/usr/bin/env bash
# Tests for scripts/check-new-crates.sh (#1430) against a local fake crates.io index: a missing
# crate stops with the steps, a complete index passes, an unreachable index only warns.
#
#   scripts/test-check-new-crates.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-check-new-crates.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then
    echo "ok   $1"
  else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }

# A fake index served over HTTP: a crate is present when its index file exists.
mkdir "$work/index"
names=$(cd "$here/.." && cargo metadata --no-deps --format-version 1 --locked |
  python3 -c '
import json, sys
for p in json.load(sys.stdin)["packages"]:
    if p["publish"] is None or p["publish"]:
        print(p["name"])')
victim=$(echo "$names" | sed -n 1p)
path_of() {
  local n="$1"
  case ${#n} in
    1) echo "1/$n" ;; 2) echo "2/$n" ;; 3) echo "3/${n:0:1}/$n" ;;
    *) echo "${n:0:2}/${n:2:2}/$n" ;;
  esac
}
while read -r n; do
  [ "$n" = "$victim" ] && continue
  mkdir -p "$work/index/$(dirname "$(path_of "$n")")"
  echo '{}' >"$work/index/$(path_of "$n")"
done <<<"$names"
port=$(python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
python3 -I -m http.server "$port" --bind 127.0.0.1 --directory "$work/index" >/dev/null 2>&1 &
server=$!
trap 'kill $server 2>/dev/null; rm -rf "$work"' EXIT
for _ in $(seq 50); do
  curl -s -o /dev/null "http://127.0.0.1:$port/" && break
  sleep 0.1
done

out=$(SIMEE_CRATES_INDEX="http://127.0.0.1:$port" "$here/check-new-crates.sh" 2>&1)
rc=$?
check "a missing crate fails" "$(is test $rc -eq 1)"
check "it names the crate" "$(is grep -q "^  $victim\$" <<<"$out")"
check "it says how to publish and add the trusted publisher" "$(is grep -q 'environment crates-io' <<<"$out")"

mkdir -p "$work/index/$(dirname "$(path_of "$victim")")"
echo '{}' >"$work/index/$(path_of "$victim")"
out=$(SIMEE_CRATES_INDEX="http://127.0.0.1:$port" "$here/check-new-crates.sh" 2>&1)
check "a complete index passes" "$(is test $? -eq 0)"

out=$(SIMEE_CRATES_INDEX="http://127.0.0.1:1" "$here/check-new-crates.sh" 2>&1)
rc=$?
check "an unreachable index passes" "$(is test $rc -eq 0)"
check "an unreachable index warns" "$(is grep -q '^warning:' <<<"$out")"

out=$(SIMEE_CRATES_INDEX="http://127.0.0.1:1" "$here/check-new-crates.sh" --strict 2>&1)
rc=$?
check "an unreachable index fails a strict (release) check" "$(is test $rc -ne 0)"
check "the strict failure says the index couldn't be asked" "$(is grep -q '^error: could not ask' <<<"$out")"

# The new-crate checklist (#3380): every publishable crate has its MAP.md and a line in AGENTS.md's
# map (scripts/check-map.py). `.config/macos-tests.txt` is `scripts/ci-scope.py check`'s. `cargo publish` orders a multi-crate publish by dependency, so
# there is no list to add a crate to.
root="$here/.."
while read -r n; do
  [ -n "$n" ] || continue
  dir=$(cd "$root" && cargo metadata --no-deps --format-version 1 --locked | python3 -c '
import json, sys, os
for p in json.load(sys.stdin)["packages"]:
    if p["name"] == sys.argv[1]:
        print(os.path.relpath(os.path.dirname(p["manifest_path"]), sys.argv[2]))' "$n" "$(cd "$root" && pwd)")
  case "$dir" in crates/*) ;; *) continue ;; esac
  check "$n has a MAP.md" "$(is test -f "$root/$dir/MAP.md")"
  check "$n is in AGENTS.md's map" "$(is grep -q "^- \`$dir\`:" "$root/AGENTS.md")"
done <<<"$names"

if [ "$fails" -gt 0 ]; then
  echo "test-check-new-crates: $fails failed"
  exit 1
fi
echo "test-check-new-crates: all passed"
