#!/usr/bin/env bash
# scripts/check-package-files.py on a workspace written here: a crate whose package has every file
# passes; a file `include` leaves out (included, a module, the build script, what the build script
# names) and one outside the crate fail and are named; what only a test build reads does not.
set -euo pipefail
for tool in python3 cargo; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "test-check-package-files: skipped: $tool not installed"
    exit 0
  }
done
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

mkdir -p "$tmp/a/src/deep" "$tmp/a/data" "$tmp/a/native" "$tmp/private"
printf '[workspace]\nresolver = "3"\nmembers = ["a", "private"]\n' >"$tmp/Cargo.toml"
manifest() { # include list
  printf '[package]\nname = "a"\nversion = "1.0.0"\nedition = "2024"\ndescription = "x"\nlicense = "MIT"\ninclude = [%s]\n' "$1" >"$tmp/a/Cargo.toml"
}
# Not published, so what its package leaves out doesn't matter.
printf '[package]\nname = "private"\nversion = "1.0.0"\nedition = "2024"\npublish = false\ninclude = ["/lib.rs"]\n[lib]\npath = "lib.rs"\n' >"$tmp/private/Cargo.toml"
echo 'const X: &str = include_str!("gone.txt");' >"$tmp/private/lib.rs"
touch "$tmp/private/gone.txt" "$tmp/outside.txt" "$tmp/a/native/x.c" "$tmp/a/data/"{plain,root,attr,feature,test,test2}.txt
cat >"$tmp/a/build.rs" <<'RS'
fn main() { println!("cargo:rerun-if-changed=native/x.c"); }
RS
cat >"$tmp/a/src/lib.rs" <<'RS'
// include_str!("../data/comment.txt") /* and */
/* include_str!("../data/comment.txt") /* nested */ include_str!("../data/comment.txt") */
#![doc = include_str!("../data/attr.txt")]
pub const TEXT: &str = "include_str!(\"../data/string.txt\")";
pub const RAW: &str = r#"include_str!("../data/string.txt")"#;
pub const QUOTE: char = '"';
pub const PLAIN: &str = include_str!("../data/plain.txt");
pub const ROOT: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/data/root.txt"));
#[cfg(any(test, feature = "x"))]
pub const FEATURE: &[u8] = include_bytes!("../data/feature.txt");
pub mod deep;
#[path = "elsewhere.rs"]
mod named;
#[cfg(test)]
const TEST: &str = include_str!("../../outside.txt");
#[cfg(all(test, unix))]
mod tests;
RS
echo 'pub mod inner { mod leaf; }' >"$tmp/a/src/deep/mod.rs"
mkdir -p "$tmp/a/src/deep/inner"
touch "$tmp/a/src/deep/inner/leaf.rs" "$tmp/a/src/elsewhere.rs"
echo 'const T: &str = include_str!("../../outside.txt");' >"$tmp/a/src/tests.rs"

check() { python3 -I "$here/check-package-files.py" --manifest-path "$tmp/Cargo.toml" 2>&1; }
fail() {
  echo "test-check-package-files: $1" >&2
  exit 1
}

manifest '"/build.rs", "/data", "/native", "/src"'
out=$(check) || fail "a complete package failed: $out"
grep -q '1 published crates package the 10 files' <<<"$out" || fail "it didn't find every file: $out"

manifest '"/src/lib.rs", "/data/root.txt"'
out=$(check) && fail "expected a failure for the files left out"
for file in build.rs native/x.c data/plain.txt data/attr.txt data/feature.txt src/deep/mod.rs src/deep/inner/leaf.rs src/elsewhere.rs; do
  grep -qF "a: $file is not in the package" <<<"$out" || fail "$file is not named: $out"
done
[ "$(wc -l <<<"$out")" -eq 9 ] || fail "it named something else too: $out"

manifest '"/build.rs", "/data", "/native", "/src"'
echo 'pub const OUT: &str = include_str!("../../outside.txt");' >>"$tmp/a/src/elsewhere.rs"
out=$(check) && fail "expected a failure for a file outside the crate"
grep -qF "a: ../outside.txt is outside the crate (\`include_str!\` in src/elsewhere.rs)" <<<"$out" || fail "wrong message: $out"
echo "test-check-package-files: ok"
