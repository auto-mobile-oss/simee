#!/usr/bin/env bash
# scripts/sim-core-modules.py on a fixture tree: edges from `crate::x`, `crate::{x, y::Z}` and a
# top-level file's `super::x`; comments, strings and inline test blocks don't make edges (they
# are test-only ones); a cycle and its lines, leaves, the outside crates, and stable JSON.
set -euo pipefail
command -v python3 >/dev/null 2>&1 || {
  echo "test-sim-core-modules: skipped: python3 not installed"
  exit 0
}
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
root="$tmp/r"
src="$root/crates/sim-core/src"
mkdir -p "$src/e" "$root/crates/sim-core/tests" "$root/crates/other/src" "$root/apps/app/src" "$root/crates/other/tests" "$root/player/core-web/src"
touch "$root/crates/sim-core/Cargo.toml" "$root/crates/other/Cargo.toml" "$root/apps/app/Cargo.toml" "$root/player/core-web/Cargo.toml"
printf 'pub mod a;\npub mod b;\npub mod c;\npub mod d;\npub mod e;\npub mod f;\npub use c::Thing;\n' >"$src/lib.rs"
# a <-> b is a cycle (a three-line file, b four); a's doc line names crate::z, which is no edge.
printf '//! see crate::c in prose\nuse crate::b::B;\nfn f() { let _ = "crate::c"; }\n' >"$src/a.rs"
printf 'use crate::{a, c::Thing};\nuse crate::Thing as T;\n\nfn g() {}\n' >"$src/b.rs"
printf 'pub struct Thing;\n' >"$src/c.rs"
# d uses a only in a test block.
printf 'fn d() {}\n#[cfg(test)]\nmod tests {\n    use crate::a::A;\n}\n' >"$src/d.rs"
printf 'pub mod x;\n' >"$src/e/mod.rs"
printf 'use crate::c::Thing;\n' >"$src/e/x.rs"
# f's own test file reaches into e; f itself uses super::c.
printf 'use super::c::Thing;\n#[path = "f_tests.rs"]\nmod t;\n' >"$src/f.rs"
printf 'use crate::e::x;\n' >"$src/f_tests.rs"
printf 'use sim_core::{c, e::x};\nfn f() {}\n' >"$root/crates/other/src/lib.rs"
printf 'use sim_core::a;\n' >"$root/crates/other/tests/t.rs"
printf 'fn main() { let _ = sim_core::c::Thing; }\n' >"$root/apps/app/src/main.rs"
printf 'use sim_core::c;\n' >"$root/player/core-web/src/lib.rs"

run() { SIMEE_CORE_ROOT="$root" python3 -I "$here/sim-core-modules.py" "$@"; }
fail() {
  echo "test-sim-core-modules: $*" >&2
  exit 1
}
json=$(run --json)
check() { # check EXPR EXPECTED: a python expression over the parsed JSON `r`
  got=$(python3 -I -c 'import json,sys; r=json.load(sys.stdin); print(json.dumps('"$1"', sort_keys=True))' <<<"$json")
  [[ $got == "$2" ]] || fail "$1: got $got, want $2"
}
check 'r["modules"]["a"]["uses"]' '["b"]'
check 'r["modules"]["b"]["uses"]' '["a", "c"]'
check 'r["modules"]["d"]["uses"]' '[]'
check 'r["modules"]["d"]["test_only_uses"]' '["a"]'
check 'r["modules"]["e"]["uses"]' '["c"]'
check 'r["modules"]["f"]["uses"]' '["c"]'
check 'r["modules"]["f"]["test_only_uses"]' '["e"]'
check 'r["modules"]["f"]["lines"]' '4'
check 'r["modules"]["f"]["test_lines"]' '1'
check 'r["modules"]["c"]["used_by"]' '["b", "e", "f"]'
check 'r["modules"]["c"]["crates"]' '["apps/app", "crates/other", "player/core-web"]'
check 'r["modules"]["e"]["crates"]' '["crates/other"]'
check 'r["modules"]["a"]["crates"]' '["crates/other"]'
check 'r["cycles"]' '[{"crates": ["crates/other"], "id": "a", "lines": 7, "modules": ["a", "b"], "test_lines": 0, "used_by_outside": [], "uses_outside": ["c"]}]'
check 'r["leaves"]' '["c", "d"]'
check 'r["totals"]["modules"]' '6'
# With tests counted, d -> a is an edge but closes no cycle.
got=$(run --json --with-tests | python3 -I -c 'import json,sys; print(json.load(sys.stdin)["cycles"][0]["modules"])')
[[ $got == "['a', 'b']" ]] || fail "--with-tests cycles: $got"
# The output is the same twice (sorted, no clock, no paths), and the table names the cycle.
[[ $(run --json) == "$json" ]] || fail "the JSON changed between runs"
table=$(run)
grep -q '^  2 modules, 7 lines (0 in tests): a b$' <<<"$table" || fail "the table's cycle line: $table"
grep -q '^leaves (use nothing else in sim-core): 2 modules' <<<"$table" || fail "the table's leaves line"
run --bogus 2>/dev/null && fail "an unknown option was accepted"
echo "test-sim-core-modules: ok"
