#!/usr/bin/env bash
# needs: cargo rustfmt
# Tests the `fmt (tear)` and `tear lockfile` steps of scripts/check.sh (#3778): the exact command
# of each, read out of the script, passes on a clean fixture workspace shaped like tear/ and fails
# on an unformatted model and on a stale Cargo.lock; the `tear clippy` step is there and, in the
# script's fix_hint, says how to fix. No dependencies are fetched: the fixture has none.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fails=0
check() {
  local name="$1"
  shift
  if "$@"; then
    echo "ok: $name"
  else
    echo "FAIL: $name"
    fails=$((fails + 1))
  fi
}

# The step's command as check.sh writes it (`step "<label>" <command...>`).
step_cmd() { sed -n "s/^step \"$1\" //p" "$repo/scripts/check.sh"; }
fmt_cmd=$(step_cmd 'fmt (tear)')
lock_cmd=$(step_cmd 'tear lockfile')
check "check.sh has the format step" test -n "$fmt_cmd"
check "check.sh has the lockfile step" test -n "$lock_cmd"
check "check.sh lints tear/ with --locked and -D warnings" \
  grep -q 'step "tear clippy" cargo clippy --locked --manifest-path tear/Cargo.toml --all-targets .*-D warnings' "$repo/scripts/check.sh"
check "check.sh's fix hint for the lint says how to refresh the lock" \
  grep -q "\"tear clippy\") echo '.*cargo metadata --format-version 1 --manifest-path tear/Cargo.toml" "$repo/scripts/check.sh"

# The fixture lives outside the repository: pin the same toolchain, or rustup picks the host's default.
cp "$repo/rust-toolchain.toml" "$work/"

# A fixture workspace: tear/src/main.rs with a model module, no dependencies.
mkdir -p "$work/tear/src"
cat >"$work/tear/Cargo.toml" <<'TOML'
[package]
name = "tear-fixture"
version = "0.0.0"
edition = "2024"

[workspace]

[[bin]]
name = "tear-fixture"
path = "src/main.rs"
TOML
printf 'mod model;\n\nfn main() {\n    model::run();\n}\n' >"$work/tear/src/main.rs"
printf 'pub fn run() {}\n' >"$work/tear/src/model.rs"
(cd "$work" && cargo generate-lockfile --manifest-path tear/Cargo.toml --offline -q)

# eval in the fixture: the commands name tear/... relative to the repository root.
passes() { (cd "$work" && eval "$1" >/dev/null 2>&1); }
fails_on() { ! passes "$1"; }

check "a formatted model passes the format step" passes "$fmt_cmd"
check "a clean lock passes the lockfile step" passes "$lock_cmd"

printf 'pub fn run()   {  }\n' >"$work/tear/src/model.rs"
check "an unformatted model (a mod of main.rs) fails the format step" fails_on "$fmt_cmd"
printf 'pub fn run() {}\n' >"$work/tear/src/model.rs"
check "formatting it again passes" passes "$fmt_cmd"

# A stale lock: a dependency the lock doesn't have, with the network off so nothing is fetched.
printf '\n[dependencies]\nnot-in-the-lock = { path = "dep" }\n' >>"$work/tear/Cargo.toml"
mkdir -p "$work/tear/dep/src"
printf '[package]\nname = "not-in-the-lock"\nversion = "0.0.0"\nedition = "2024"\n' >"$work/tear/dep/Cargo.toml"
: >"$work/tear/dep/src/lib.rs"
check "a stale tear/Cargo.lock fails the lockfile step" fails_on "$lock_cmd"
(cd "$work" && cargo metadata --format-version 1 --manifest-path tear/Cargo.toml >/dev/null 2>&1)
check "refreshing the lock as the hint says passes" passes "$lock_cmd"

[ "$fails" = 0 ] || exit 1
echo "all check-tear tests passed"
