#!/usr/bin/env bash
# Tests licenses.py with a fake cargo and rustc over fixture crates, so it runs on any host and offline.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-licenses.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() {
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }

long="Permission is granted to anyone, provided that this notice is kept with every copy, whole and unchanged, in every place it goes to."
mkdir -p "$work/bin" "$work/crates/plain/tests" "$work/crates/twin" "$work/crates/bare" "$work/crates/vendored/upstream" \
  "$work/sysroot/share/doc/rust"
echo "Copyright Plain. $long" >"$work/crates/plain/LICENSE-MIT"
echo "Copyright Tests. $long" >"$work/crates/plain/tests/LICENSE"
echo "Copyright   Plain. $long" >"$work/crates/twin/COPYING"
echo "Copyright Upstream. $long" >"$work/crates/vendored/upstream/LICENSE.txt"
echo '<style>hidden</style><h1>The Rust list</h1><p>a &amp; b</p>' >"$work/sysroot/share/doc/rust/COPYRIGHT-library.html"
cat >"$work/bin/cargo" <<'FAKE'
#!/usr/bin/env bash
echo "$*" >>"$FAKE_DIR/cargo.log"
if [ "$1" = tree ]; then cat "$FAKE_DIR/tree"; else cat "$FAKE_DIR/metadata"; fi
FAKE
cat >"$work/bin/rustc" <<'FAKE'
#!/usr/bin/env bash
echo "$FAKE_DIR/sysroot"
FAKE
chmod +x "$work/bin/cargo" "$work/bin/rustc"
python3 -I - "$work" <<'PY'
import json, sys
work = sys.argv[1]
def crate(name, license, source="registry+x"):
    return {"name": name, "version": "1.0.0", "license": license, "source": source, "authors": ["Ada <ada@example.com>"],
            "repository": None, "homepage": None, "manifest_path": f"{work}/crates/{name}/Cargo.toml"}
json.dump({"packages": [crate("plain", "MIT"), crate("twin", "MIT"), crate("bare", "MIT"), crate("vendored", "BSD-2-Clause"),
                        crate("ours", "Apache-2.0", None), crate("unused", "MIT")]}, open(f"{work}/metadata", "w"))
PY
printf 'ours v1.0.0 (/x)\nplain v1.0.0\ntwin v1.0.0\nplain v1.0.0 (*)\nbare v1.0.0\nvendored v1.0.0\n' >"$work/tree"
run() { FAKE_DIR=$work PATH="$work/bin:$PATH" python3 "$here/licenses.py" "$work/out" --target t-1 --package simee --features a,b "$@" 2>"$work/err"; }
stops() { ! run >/dev/null; }
count() { grep -c -- "$1" "$work/out"; }

check "writes the notices" "$(is run | tail -1)"
check "it asks for what the build links" "$(is grep -q -- '--target t-1 -e normal,no-proc-macro .*-p simee --features a,b' "$work/cargo.log")"
check "a text two crates share is there once" "$(is [ "$(count 'Copyright *Plain')" = 1 ])"
check "under both names" "$(is grep -q -A1 '^  plain 1.0.0$' "$work/out")"
check "C code's license is found" "$(is [ "$(count 'Copyright Upstream')" = 1 ])"
check "one of a crate's tests is not" "$(is [ "$(count 'Copyright Tests')" = 0 ])"
check "a crate with no file gets its license's text, without an address" "$(is grep -qx 'Copyright (c) Ada' "$work/out")"
check "a crate the build doesn't link is left out" "$(is [ "$(count unused)" = 0 ])"
check "so are simee's own" "$(is [ "$(count '^  ours')" = 0 ])"
check "Rust's own list is there as text" "$(is grep -qx 'a & b' "$work/out")"
check "without the page's style" "$(is [ "$(count hidden)" = 0 ])"
check "and what emu downloads" "$(is grep -q 'THIRD_PARTY_NOTICES.md in simee' "$work/out")"
run --crates-only >/dev/null
check "but not with --crates-only, which keeps the crates" "$(is [ "$(count 'THIRD_PARTY_NOTICES.md in simee')$(count 'Copyright Upstream')" = 01 ])"

sed -i.bak 's/"name": "bare", "version": "1.0.0", "license": "MIT"/"name": "bare", "version": "1.0.0", "license": "MIT AND Odd-1.0"/' "$work/metadata"
rm -f "$work/out"
check "a crate with no text at all stops it" "$(is stops)"
check "and is named" "$(is grep -q 'bare 1.0.0 (MIT AND Odd-1.0)' "$work/err")"
check "and writes nothing" "$(is [ ! -e "$work/out" ])"

if [ "$fails" -gt 0 ]; then
  echo "test-licenses: $fails failed"
  exit 1
fi
echo "test-licenses: all passed"
