#!/usr/bin/env bash
# scripts/check-map.py on a fixture tree: a named module passes; a missing MAP.md, an unnamed
# module, a bullet for a deleted file and a stale baseline line each fail.
set -euo pipefail
command -v python3 >/dev/null 2>&1 || {
  echo "test-check-map: skipped: python3 not installed"
  exit 0
}
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
root="$tmp/r"
mkdir -p "$root/crates/a/src" "$root/apps" "$root/player/p/src" "$root/desktop/src" "$root/website/src" "$root/tear/src" "$root/xtask/src" "$root/scripts"
touch "$root/crates/a/Cargo.toml" "$root/crates/a/src/lib.rs" "$root/crates/a/src/foo.rs"
mkdir -p "$root/crates/a/src/bar"
# shellcheck disable=SC2016 # the fixture's backticks are MAP.md's bullet syntax; nothing to expand
printf '# map\n\n- `bar/`: bar\n- `foo.rs`: foo\n' >"$root/crates/a/MAP.md"
touch "$root/player/p/Cargo.toml"
for d in desktop website player player/p tear xtask scripts; do printf '# map\n' >"$root/$d/MAP.md"; done
{
  # shellcheck disable=SC2016 # the bullet's backticks are MAP.md's syntax; nothing to expand
  echo '- `crates/a`: a; [crates/a/MAP.md](crates/a/MAP.md)'
  for d in desktop website player player/p tear xtask scripts; do echo "- \`$d\`: x; [$d/MAP.md]($d/MAP.md)"; done
} >"$root/AGENTS.md"
: >"$root/scripts/check-map-baseline.txt"
check() { SIMEE_MAP_ROOT="$root" python3 "$here/check-map.py" 2>&1; }
fails() {
  if out=$(check); then
    echo "test-check-map: expected a failure: $1" >&2
    exit 1
  fi
  grep -q "$2" <<<"$out" || {
    echo "test-check-map: wrong message for $1: $out" >&2
    exit 1
  }
}
check >/dev/null || {
  echo "test-check-map: clean tree failed" >&2
  exit 1
}
touch "$root/crates/a/src/baz.rs"
fails "unnamed module" "baz.rs: not named"
echo 'crates/a/baz.rs' >"$root/scripts/check-map-baseline.txt"
check >/dev/null || {
  echo "test-check-map: baselined module failed" >&2
  exit 1
}
# shellcheck disable=SC2016 # the fixture's backticks are MAP.md's bullet syntax; nothing to expand
printf '# map\n\n- `bar/`: bar\n- `baz.rs`: baz\n- `foo.rs`: foo\n' >"$root/crates/a/MAP.md"
fails "stale baseline" "delete it from"
: >"$root/scripts/check-map-baseline.txt"
touch "$root/player/p/src/new.rs"
fails "unnamed module of a player crate" "player/p/new.rs: not named"
rm "$root/player/p/src/new.rs"
rm "$root/crates/a/src/foo.rs"
fails "deleted file" "names \`foo.rs\`"
rm "$root/crates/a/MAP.md"
fails "no map" "no MAP.md"
echo "test-check-map: ok"
