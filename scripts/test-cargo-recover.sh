#!/usr/bin/env bash
# Tests for scripts/cargo-recover.sh (#1770): each signature maps to its narrow action, an
# ordinary compile error is not retried, and a forced corruption recovers on the retry.
#
#   scripts/test-cargo-recover.sh
# shellcheck disable=SC2016 # fixture logs hold rustc's backticks literally
set -uo pipefail
# The caller's build folder: the forced corruption below must only ever clean the one made here.
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR
here=$(cd "$(dirname "$0")" && pwd)
tool=$here/cargo-recover.sh
work=$(mktemp -d "${TMPDIR:-/tmp}/test-cargo-recover.XXXXXX")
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
exists() { [ -e "$1" ]; }
gone() { [ ! -e "$1" ]; }

cd "$work" || exit 1
printf '[[package]]\nname = "serde_json"\nversion = "1.0.0"\n' >Cargo.lock

# A target dir with a victim crate, a bystander and incremental output for both.
fresh() {
  rm -rf target
  mkdir -p target/debug/deps target/debug/.fingerprint target/debug/incremental/victim-1abc target/debug/incremental/other-2def target/doc/trait.impl
  touch target/debug/deps/libvictim-aa.rmeta target/debug/deps/libvictim-aa.rlib target/debug/deps/libother-bb.rmeta
  mkdir target/debug/.fingerprint/victim-aa target/debug/.fingerprint/other-bb
  touch target/debug/deps/libserde_json-cc.rmeta target/doc/trait.impl/trait.Send.js
}

# E0460 names the changed crate and its dependent.
fresh
cat >log <<'LOG'
error[E0460]: found possibly newer version of crate `victim` which `other` depends on
LOG
out=$("$tool" --from-log log)
check "E0460 prints its recovered line" "$(is grep -q '^recovered: E0460 -> delete victim' <<<"$out")"
check "E0460 removes the named crate's rmeta" "$(is gone target/debug/deps/libvictim-aa.rmeta)"
check "E0460 removes its fingerprint" "$(is gone target/debug/.fingerprint/victim-aa)"
check "E0460 removes the dependent too" "$(is gone target/debug/deps/libother-bb.rmeta)"
check "E0460 keeps an unrelated crate" "$(is exists target/debug/deps/libserde_json-cc.rmeta)"
check "E0460 keeps the target dir" "$(is exists target/debug)"

# E0786 invalid metadata: one crate only.
fresh
echo 'error[E0786]: found invalid metadata files for crate `victim`' >log
"$tool" --from-log log >/dev/null
check "E0786 removes the named crate" "$(is gone target/debug/deps/libvictim-aa.rlib)"
check "E0786 keeps the others" "$(is exists target/debug/deps/libother-bb.rmeta)"

# E0463: a crate in Cargo.lock is corruption; one that is not is a real error.
fresh
echo 'error[E0463]: can'"'"'t find crate for `serde_json`' >log
"$tool" --from-log log >/dev/null
check "E0463 for a locked crate removes it" "$(is gone target/debug/deps/libserde_json-cc.rmeta)"
fresh
echo 'error[E0463]: can'"'"'t find crate for `nosuchcrate`' >log
out=$("$tool" --from-log log)
rc=$?
check "E0463 for an unlocked crate is not recovered" "$([ "$rc" != 0 ] && [ -z "$out" ] && echo ok || echo no)"

# Incremental ICE: the named crate's incremental dir only, else all of incremental/.
fresh
printf 'error: internal compiler error: decoding dep graph\nerror: could not compile `victim`\n' >log
"$tool" --from-log log >/dev/null
check "ICE removes the crate's incremental dir" "$(is gone target/debug/incremental/victim-1abc)"
check "ICE keeps another crate's" "$(is exists target/debug/incremental/other-2def)"
check "ICE keeps deps" "$(is exists target/debug/deps/libvictim-aa.rmeta)"
fresh
echo 'thread panicked in rustc_incremental::persist::load' >log
"$tool" --from-log log >/dev/null
check "an unnamed ICE removes every incremental dir" "$(is gone target/debug/incremental)"
check "an unnamed ICE keeps deps" "$(is exists target/debug/deps/libother-bb.rmeta)"

# rustdoc.
fresh
echo 'error: invalid template in doc/trait.impl/core/marker/trait.Send.js' >log
"$tool" --from-log log >/dev/null
check "rustdoc removes doc/" "$(is gone target/doc)"
check "rustdoc keeps the build" "$(is exists target/debug/deps/libvictim-aa.rmeta)"

# Full disk.
fresh
echo 'error: No space left on device (os error 28)' >log
"$tool" --from-log log >/dev/null
check "a full disk removes incremental output" "$(is gone target/debug/incremental)"
check "a full disk keeps deps" "$(is exists target/debug/deps/libvictim-aa.rmeta)"

# An ordinary compile error matches nothing; --classify prints the table row.
fresh
echo 'error[E0308]: mismatched types' >log
check "a compile error classifies to nothing" "$([ -z "$("$tool" --classify log)" ] && echo ok || echo no)"
echo 'error: invalid template' >log
check "--classify names the signature" "$(is grep -q '^rustdoc invalid template|doc|' <<<"$("$tool" --classify log)")"

# --dry-run deletes nothing; --clean-all is the only way the whole target goes.
fresh
echo 'error[E0786]: found invalid metadata files for crate `victim`' >log
"$tool" --dry-run --from-log log >/dev/null
check "--dry-run deletes nothing" "$(is exists target/debug/deps/libvictim-aa.rmeta)"
fresh
printf 'rustc_incremental panic\nerror: could not compile `victim`\n' >log
"$tool" --from-log log >/dev/null
check "no --clean-all keeps the target dir" "$(is exists target)"
fresh
echo 'rustc_incremental panic' >log
"$tool" --clean-all --from-log log >/dev/null
check "--clean-all alone removes the whole target" "$(is gone target)"

# Wrapper: a command that fails with corruption once, recovers, and passes on the retry.
fresh
cat >flaky.sh <<'SH'
#!/bin/sh
n=$(cat count 2>/dev/null || echo 0)
echo $((n + 1)) >count
if [ -e target/debug/deps/libvictim-aa.rmeta ]; then
  echo 'error[E0786]: found invalid metadata files for crate `victim`' >&2
  exit 101
fi
echo built
SH
chmod +x flaky.sh
rm -f count
out=$("$tool" -- ./flaky.sh 2>err)
rc=$?
check "a corrupted run passes on the retry" "$([ "$rc" = 0 ] && echo ok || echo no)"
check "the retry's stdout comes through" "$(is grep -q built <<<"$out")"
check "the recovered line is on stderr" "$(is grep -q '^recovered: E0786' err)"
check "the command ran twice" "$([ "$(cat count)" = 2 ] && echo ok || echo no)"

# Wrapper: an ordinary error is not retried and keeps its exit status.
cat >bad.sh <<'SH'
#!/bin/sh
n=$(cat count 2>/dev/null || echo 0)
echo $((n + 1)) >count
echo 'error[E0308]: mismatched types' >&2
exit 101
SH
chmod +x bad.sh
rm -f count
"$tool" -- ./bad.sh 2>/dev/null
rc=$?
check "a compile error is not retried" "$([ "$(cat count)" = 1 ] && echo ok || echo no)"
check "a compile error keeps its status" "$([ "$rc" = 101 ] && echo ok || echo no)"

# Wrapper: corruption that survives the retry is retried once, never in a loop.
cat >stuck.sh <<'SH'
#!/bin/sh
n=$(cat count 2>/dev/null || echo 0)
echo $((n + 1)) >count
echo 'rustc_incremental panic' >&2
exit 7
SH
chmod +x stuck.sh
rm -f count
fresh
"$tool" -- ./stuck.sh 2>/dev/null
rc=$?
check "a persistent failure runs twice only" "$([ "$(cat count)" = 2 ] && echo ok || echo no)"
check "a persistent failure exits with the first status" "$([ "$rc" = 7 ] && echo ok || echo no)"

# A success is untouched; bad usage is refused.
fresh
check "a success passes through" "$(is "$tool" -- true)"
"$tool" --target-dir / --from-log log >/dev/null 2>&1
check "a root target dir is refused" "$([ $? = 2 ] && echo ok || echo no)"

if [ "$fails" -gt 0 ]; then
  echo "test-cargo-recover: $fails failed"
  exit 1
fi
echo "test-cargo-recover: all passed"
