#!/usr/bin/env bash
# needs: jq
# Tests for scripts/ci/cache-mtimes.sh in a scratch git repository, with a fake `cargo` that
# names two packages and logs its `clean` calls:
#
#   bash scripts/ci/test-cache-mtimes.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-cache-mtimes.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
pass() { echo "ok   $1"; }
fail() {
  echo "FAIL $1 (exit $rc): $out"
  fails=$((fails + 1))
}
mtime() { stat -c %Y "$1" 2>/dev/null || stat -f %m "$1"; }

cat >"$work/cargo" <<'CARGO'
#!/usr/bin/env bash
case "$1" in
  metadata) echo '{"packages":[{"name":"simee-a"},{"name":"simee-b"}]}' ;;
  clean)
    echo "clean $*" >>"$CARGO_LOG"
    # As cargo does: a directory without the marker is refused.
    while [ $# -gt 0 ] && [ "$1" != --target-dir ]; do shift; done
    grep -qs '^Signature: 8a477f597d28d172789f06886806bc55' "$2/CACHEDIR.TAG" || exit 101
    [ -z "${CLEAN_FAILS:-}" ] || exit 101
    ;;
  *) exit 3 ;;
esac
CARGO
chmod +x "$work/cargo"
export CARGO="$work/cargo" CARGO_LOG="$work/cargo.log"

repo="$work/repo"
git init -q "$repo"
git -C "$repo" config user.email t@example.com
git -C "$repo" config user.name t
commit() { git -C "$repo" add -A && git -C "$repo" commit -q -m "$1"; }
mkdir -p "$repo/crates/a/src" "$repo/crates/a/tests" "$repo/crates/b/src" "$repo/desktop" "$repo/tear" "$repo/target/ci"
printf '[package]\nname = "simee-a"\n' >"$repo/crates/a/Cargo.toml"
echo 'pub fn a() {}' >"$repo/crates/a/src/lib.rs"
echo 'pub fn util() {}' >"$repo/crates/a/src/util.rs"
echo '#[test] fn t() {}' >"$repo/crates/a/tests/t.rs"
echo 'pub fn b() {}' >"$repo/crates/b/src/lib.rs"
echo '[package]' >"$repo/desktop/Cargo.toml"
printf '[[package]]\nname = "desktop-app"\nversion = "0.1.0"\n\n[[package]]\nname = "simee-a"\nversion = "0.1.0"\n\n[[package]]\nname = "serde"\nversion = "1.0.0"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n' >"$repo/desktop/Cargo.lock"
echo '[package]' >"$repo/tear/Cargo.toml"
echo '# lock' >"$repo/tear/Cargo.lock"
echo /target >"$repo/.gitignore"
commit base
base=$(git -C "$repo" rev-parse HEAD)
stamp="$work/stamp"

# Runs the script in the repository; the outcome is in $rc, $out and the cargo log.
run() {
  rm -f "$CARGO_LOG"
  touch "$CARGO_LOG"
  out=$(cd "$repo" && bash "$here/cache-mtimes.sh" "$@" 2>&1)
  rc=$?
}
purged() { grep -q -- "clean --profile ci --target-dir target -p simee-a -p simee-b" "$CARGO_LOG"; }
stamp_at() {
  mkdir -p "$stamp"
  echo "$1" >"$stamp/sha"
}
# Commits one change on a branch from base, runs the script with the stamp at base, and resets.
with_change() { # description, expect purge (1/0), change command
  git -C "$repo" checkout -q -B t "$base"
  (cd "$repo" && eval "$3")
  commit "$1"
  stamp_at "$base"
  run --stamp "$stamp" target
  if [ "$rc" = 0 ] && { [ "$2" = 1 ] && purged || { [ "$2" = 0 ] && ! purged; }; }; then pass "$1"; else fail "$1"; fi
}

run --stamp "$stamp"
if [ "$rc" = 2 ]; then pass "no target dir is a usage error"; else fail "no target dir is a usage error"; fi
run --stamp "$stamp" --save-if yes target
if [ "$rc" = 2 ]; then pass "--save-if takes only true or false"; else fail "--save-if takes only true or false"; fi

rm -rf "$stamp"
run --stamp "$stamp" target
if [ "$rc" = 0 ] && purged && [[ $out == *"no cached commit"* ]]; then pass "no stamp purges"; else fail "no stamp purges"; fi

stamp_at "not a sha"
run --stamp "$stamp" target
if [ "$rc" = 0 ] && purged; then pass "a malformed stamp purges"; else fail "a malformed stamp purges"; fi

stamp_at 0123456789abcdef0123456789abcdef01234567
run --stamp "$stamp" target
if [ "$rc" = 0 ] && purged && [[ $out == *"could not be fetched"* ]]; then pass "an unfetchable commit purges"; else fail "an unfetchable commit purges"; fi

rm -rf "$stamp"
run --stamp "$stamp" --save-if true target missing-dir
if [ "$rc" = 0 ] && purged && [ "$(cat "$stamp/sha")" = "$base" ] && ! grep -q missing-dir "$CARGO_LOG"; then
  pass "--save-if true purges the existing target dirs and records HEAD"
else
  fail "--save-if true purges the existing target dirs and records HEAD"
fi
# The saving run dates tracked files as a restore does, so a package whose build script prints no
# rerun-if line (cargo records its newest mtime) matches the next run.
old2000=$(TZ=UTC date -j -f %Y%m%d%H%M%S 20000101000000 +%s 2>/dev/null || date -u -d 2000-01-01 +%s)
if [ "$(mtime "$repo/crates/b/src/lib.rs")" = "$old2000" ]; then
  pass "--save-if true dates tracked files 2000-01-01"
else
  fail "--save-if true dates tracked files 2000-01-01"
fi

# cargo clean failing (a changed Cargo.lock naming crates the registry lacks): the profile goes.
rm -rf "$stamp"
mkdir -p "$repo/target/ci/deps"
CLEAN_FAILS=1 run --stamp "$stamp" --save-if true target
if [ "$rc" = 0 ] && purged && [ ! -e "$repo/target/ci" ] && [[ $out == *"cargo clean failed"* ]]; then
  pass "a failing cargo clean removes the profile dir"
else
  fail "a failing cargo clean removes the profile dir"
fi
mkdir -p "$repo/target/ci"

# An entry that lost its CACHEDIR.TAG (or holds a broken one) keeps its dependencies.
for tag in missing broken; do
  rm -rf "$stamp" "$repo/target/CACHEDIR.TAG"
  [ $tag = missing ] || echo "not a signature" >"$repo/target/CACHEDIR.TAG"
  mkdir -p "$repo/target/ci/deps"
  run --stamp "$stamp" --save-if true target
  if [ "$rc" = 0 ] && purged && [ -d "$repo/target/ci/deps" ] && [[ $out != *"cargo clean failed"* ]] && [[ $out == *"has no CACHEDIR.TAG"* ]]; then
    pass "a $tag CACHEDIR.TAG is written before cargo clean"
  else
    fail "a $tag CACHEDIR.TAG is written before cargo clean"
  fi
done

# A change to one source file: only it is new, every other tracked file is dated 2000.
git -C "$repo" checkout -q -B t "$base"
echo 'pub fn a() { let _ = 1; }' >"$repo/crates/a/src/lib.rs"
commit "change a"
stamp_at "$base"
touch "$repo/target/ci/marker"
untracked=$(mtime "$repo/target/ci/marker")
before=$(date +%s)
run --stamp "$stamp" --save-if false target
a=$(mtime "$repo/crates/a/src/lib.rs")
b=$(mtime "$repo/crates/b/src/lib.rs")
lock=$(mtime "$repo/crates/a/Cargo.toml")
if [ "$rc" = 0 ] && ! purged && [ "$a" -ge "$before" ] && [ "$b" = 946684800 ] && [ "$lock" = 946684800 ]; then
  pass "a changed file is new and the rest are dated 2000-01-01"
else
  fail "a changed file is new and the rest are dated 2000-01-01 (a=$a b=$b manifest=$lock)"
fi
# Untracked files (the target dir) keep their mtimes.
if [ "$(mtime "$repo/target/ci/marker")" = "$untracked" ]; then
  pass "untracked files are left alone"
else
  fail "untracked files are left alone"
fi

stamp_at "$(git -C "$repo" rev-parse HEAD)"
run --stamp "$stamp" target
if [ "$rc" = 0 ] && ! purged && [ "$(mtime "$repo/crates/a/src/lib.rs")" = 946684800 ] && [[ $out == *"0 files changed"* ]]; then
  pass "a stamp at HEAD dates every file 2000-01-01"
else
  fail "a stamp at HEAD dates every file 2000-01-01"
fi

with_change "a manifest change purges" 1 'echo "version = \"1.0.0\"" >>crates/a/Cargo.toml'
with_change "a lockfile change purges" 1 'echo "# lock" >Cargo.lock'
with_change "a .cargo change purges" 1 'mkdir -p .cargo && echo "[build]" >.cargo/config.toml'
with_change "a removed test target purges" 1 'git rm -q crates/a/tests/t.rs'
with_change "a renamed test target purges" 1 'git mv crates/a/tests/t.rs crates/a/tests/u.rs'
with_change "a removed module does not purge" 0 'git rm -q crates/a/src/util.rs'
with_change "the desktop's manifest does not purge" 0 'echo "# d" >>desktop/Cargo.toml'
with_change "the tear workspace's manifest does not purge" 0 'echo "# t" >>tear/Cargo.toml'
with_change "the tear workspace's lockfile does not purge" 0 'echo "# t" >>tear/Cargo.lock'
with_change "an added file does not purge" 0 'echo x >crates/b/src/new.rs'

# A cached `desktop/target` belongs to the desktop workspace, and a cross target is named to cargo.
purged_desktop() { grep -q -- "clean --manifest-path desktop/Cargo.toml --profile ci --target-dir desktop/target -p desktop-app -p simee-a --target aarch64-apple-darwin" "$CARGO_LOG"; }
mkdir -p "$repo/desktop/target/ci"
rm -rf "$stamp"
run --stamp "$stamp" --save-if true --target aarch64-apple-darwin target desktop/target
if [ "$rc" = 0 ] && purged_desktop && grep -q -- "--target-dir target -p simee-a -p simee-b --target aarch64-apple-darwin" "$CARGO_LOG"; then
  pass "a saving run purges each workspace's crates for the cross target"
else
  fail "a saving run purges each workspace's crates for the cross target"
fi
git -C "$repo" checkout -q -B t "$base"
echo "# d" >>"$repo/desktop/Cargo.toml"
commit "desktop manifest"
stamp_at "$base"
run --stamp "$stamp" target desktop/target
if [ "$rc" = 0 ] && grep -q -- "--manifest-path desktop/Cargo.toml" "$CARGO_LOG" && [[ $out == *"desktop/Cargo.toml changed"* ]]; then
  pass "the desktop's manifest purges when its target dir is cached"
else
  fail "the desktop's manifest purges when its target dir is cached"
fi

# The desktop builds player/scene, which inherits from player/Cargo.toml: both count with it, and the rest of player/ doesn't.
player_purges() { # description, path, 1 when it purges
  git -C "$repo" checkout -q -B t "$base"
  mkdir -p "$repo/$(dirname "$2")"
  echo "# p" >"$repo/$2"
  commit "$2"
  stamp_at "$base"
  run --stamp "$stamp" target desktop/target
  local got=0
  grep -q -- "clean" "$CARGO_LOG" && got=1
  if [ "$rc" = 0 ] && [ "$got" = "$3" ]; then pass "$1"; else fail "$1"; fi
}
player_purges "the 3D scene's manifest purges the desktop's target dir" player/scene/Cargo.toml 1
player_purges "the manifest the 3D scene inherits from purges it too" player/Cargo.toml 1
player_purges "the web player's own manifest doesn't" player/core-web/Cargo.toml 0

# `--purge` deletes the crates built from this repository, dates no file and records no commit.
rm -rf "$stamp"
before=$(mtime "$repo/crates/a/src/lib.rs")
run --purge desktop/target
if [ "$rc" = 0 ] && grep -q -- "clean --manifest-path desktop/Cargo.toml --profile ci --target-dir desktop/target -p desktop-app -p simee-a$" "$CARGO_LOG" &&
  [ "$(mtime "$repo/crates/a/src/lib.rs")" = "$before" ] && [ ! -e "$stamp" ]; then
  pass "--purge only deletes the desktop's and the root's crates"
else
  fail "--purge only deletes the desktop's and the root's crates"
fi
# A failing `cargo clean` must not leave an entry without its dependencies.
mkdir -p "$repo/desktop/target/ci/deps"
CLEAN_FAILS=1 run --purge desktop/target
if [ "$rc" = 0 ] && [ -d "$repo/desktop/target/ci/deps" ] && [[ $out == *"::warning::"* ]]; then
  pass "--purge leaves the target dir alone when cargo clean fails"
else
  fail "--purge leaves the target dir alone when cargo clean fails"
fi
run --purge --stamp "$stamp" target
if [ "$rc" = 2 ]; then pass "--purge takes no stamp"; else fail "--purge takes no stamp"; fi
run --purge
if [ "$rc" = 2 ]; then pass "--purge needs a target dir"; else fail "--purge needs a target dir"; fi

[ "$fails" = 0 ] || exit 1
echo "all cache-mtimes.sh tests passed"
