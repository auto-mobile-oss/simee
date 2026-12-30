#!/usr/bin/env bash
# needs: mktemp
# scripts/ci/windows-scope.sh on fixture change lists: what the old windows.yml's paths-ignore skipped.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

: >"$tmp/no-rust"
check() { # <expected> <name> <path>...   (the event is $EVENT_NAME, the label $WINDOWS_LABEL, the diff $diff)
  local want=$1 name=$2
  shift 2
  printf '%s\n' "$@" >"$tmp/list"
  local got
  got="$(bash "$here/windows-scope.sh" "$tmp/list" "${diff:-$tmp/no-rust}")"
  [[ "$got" == "windows=$want" ]] || {
    echo "test-windows-scope: $name ($EVENT_NAME, label ${WINDOWS_LABEL:-none}): want windows=$want, got $got" >&2
    exit 1
  }
}

# Pushes, the nightly run and manual runs: every change, docs included.
for EVENT_NAME in push schedule workflow_dispatch ""; do
  export EVENT_NAME
  check true "docs only" docs/development.md docs/api.md
  check true "a crate" crates/sim-core/src/lib.rs
  check true "a crate beside docs" docs/development.md crates/sim-core/src/lib.rs
  check true "the workflow" .github/workflows/ci.yml
  check true "a path that only starts like docs" docsx/a.rs
done

# line <text>: a diff that adds this line to shared code.
line() {
  diff=$tmp/rust.diff
  printf '%s\n' 'diff --git a/crates/sim-core/src/lib.rs b/crates/sim-core/src/lib.rs' '--- a/crates/sim-core/src/lib.rs' \
    '+++ b/crates/sim-core/src/lib.rs' '@@ -1,0 +2 @@' "$1" >"$diff"
}

# Pull requests and merge groups: only a Windows-only file, code about files or paths, or the label.
for EVENT_NAME in pull_request merge_group; do
  export EVENT_NAME
  unset WINDOWS_LABEL
  check false "docs only" docs/development.md
  check false "shared code" crates/sim-core/src/lib.rs
  check false "the workflow" .github/workflows/ci.yml
  check false "a script" scripts/check.sh
  check false "a doc about windows" docs/design/desktop-windows.md
  check true "host_windows.rs" apps/emu/src/host_windows.rs
  check true "sim-winpipe" crates/sim-winpipe/src/lib.rs
  check true "emu-whpx" crates/emu-whpx/src/lib.rs
  check true "a win.rs" crates/emu-hvf/src/win.rs
  check true "the file with the line windows-cross-lint can't build" crates/sim-rtc/src/publisher.rs
  check false "its neighbor" crates/sim-rtc/src/lib.rs
  check true "a windows module" crates/emu-sparse/src/windows.rs
  check true "a windows workflow" .github/workflows/windows.yml
  check true "a windows file beside shared code" crates/sim-core/src/lib.rs scripts/ci/windows-scope.sh
  check false "a path that only holds 'win'" crates/winit-shim/src/lib.rs
  for text in '+    std::fs::write(&p, b"x")?;' '+    fs::rename(a, b)?;' '+use std::path::PathBuf;' '+    let f = File::open(p)?;' \
    '+    assert_eq!(p, Path::new("/a/b"));' '+    let d = std::env::temp_dir();' '+    println!("{}", p.display());' \
    '+    if p.is_absolute() {' '+    let r = p.strip_prefix(root)?;' '+    let o = OpenOptions::new();' '+PathBuf'; do
    line "$text"
    check true "adds $text" crates/sim-core/src/lib.rs
  done
  # A line taken away, one that only looks alike, and a file name in the diff's header aren't it.
  for text in '-    std::fs::write(&p, b"x")?;' '+    offs::write(1);' '+    MyPathBuffer::new();' '+    let n = 1;' '+++ b/crates/temp_dir(.rs'; do
    line "$text"
    check false "adds nothing about files: $text" crates/sim-core/src/lib.rs
  done
  diff=$tmp/missing
  check true "a diff that can't be read" crates/sim-core/src/lib.rs
  unset diff
  export WINDOWS_LABEL=true
  check true "the label on shared code" crates/sim-core/src/lib.rs
  check true "the label on docs only" docs/development.md
  unset WINDOWS_LABEL
done
unset EVENT_NAME

# That file is the only Rust code behind the cfg windows-cross-lint sets, but for sim-aap's head_unit.rs, which needs a default
# feature the lint leaves off anyway. Another file here needs a line in windows-scope.sh, or nothing lints it before the merge.
root=$(cd "$here/../.." && pwd)
gated=$(cd "$root" && grep -rlE 'cfg.*simee_no_cross_c|not\(simee_no_cross_c' --include='*.rs' crates apps | sort | tr '\n' ' ')
[[ "$gated" == "crates/sim-aap/tests/head_unit.rs crates/sim-rtc/src/publisher.rs " ]] || {
  echo "test-windows-scope: Rust files behind simee_no_cross_c are [$gated]" >&2
  exit 1
}

: >"$tmp/list"
[[ "$(bash "$here/windows-scope.sh" "$tmp/list" "$tmp/no-rust")" == windows=true ]] || {
  echo "test-windows-scope: empty list must run" >&2
  exit 1
}
[[ "$(bash "$here/windows-scope.sh" "$tmp/missing" "$tmp/no-rust")" == windows=true ]] || {
  echo "test-windows-scope: missing list must run" >&2
  exit 1
}
echo "test-windows-scope: ok"
