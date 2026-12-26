#!/usr/bin/env bash
# Tests pgo.sh and profile-dropped.py with fake cargo, rustc, llvm-profdata and emu, so it runs on any host.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail() {
  echo "FAIL: $1"
  [ ! -f "$tmp/said" ] || cat "$tmp/said"
  exit 1
}

# A tree with the two scripts alone, as pgo.sh works from the root of its own.
mkdir -p "$tmp/tree/scripts/release" "$tmp/bin" "$tmp/sysroot/lib/rustlib/x/bin"
cp "$here/pgo.sh" "$here/profile-dropped.py" "$tmp/tree/scripts/release/"
pgo=$tmp/tree/scripts/release/pgo.sh
export EMU_X86_BOARD=qemu EMU_X86_CPU=kvm FAKE=$tmp PATH="$tmp/bin:$PATH" PGO_TARGET=t ANDROID_HOME=$tmp/sdk ANDROID_AVD_HOME=$tmp/avd PGO_BOOT_LIMIT=2
cat >"$tmp/bin/rustc" <<'FAKE'
#!/bin/sh
case "$1" in --print) echo "$FAKE/sysroot" ;; *) echo "host: x" ;; esac
FAKE
cat >"$tmp/sysroot/lib/rustlib/x/bin/llvm-profdata" <<'FAKE'
#!/bin/sh
case "$1" in merge) cat "$4" >"$3" ;; show) cat "$FAKE/counts" ;; esac
FAKE
# Notes its flags, prints $FAKE/messages, and "builds" the fake emu.
cat >"$tmp/bin/cargo" <<'FAKE'
#!/bin/sh
echo "$CARGO_TARGET_DIR|${RUSTFLAGS:-}|$*" >>"$FAKE/cargo.log"
[ "$1" = build ] || exit 0
mkdir -p "$CARGO_TARGET_DIR/t/dist"
{ cat "$FAKE/emu"; echo "# ${RUSTFLAGS:-plain}"; } >"$CARGO_TARGET_DIR/t/dist/emu"
chmod +x "$CARGO_TARGET_DIR/t/dist/emu"
case "$*" in *message-format=json*) cat "$FAKE/messages" ;; esac
FAKE
cat >"$tmp/emu" <<'FAKE'
#!/bin/bash
echo "$*" >>"$FAKE/emu.log"
[ "$1" = -avd ] || exit 0
case "${EMU_X86_BOARD-unset}${EMU_X86_CPU-unset} $*" in "unsetunset "*" -accel off "*) ;; *) exit 1 ;; esac
echo "emu: guest CPU $(cat "$FAKE/cpu")"
trap 'echo "emu: profile $(cat "$FAKE/wrote")"; mkdir -p "$(dirname "$LLVM_PROFILE_FILE")"; echo data >"${LLVM_PROFILE_FILE/\%p-%m/1}"; exit 143' TERM
[ -e "$FAKE/hangs" ] || echo "emu: boot completed in 1.0s"
while :; do sleep 0.1; done
FAKE
chmod +x "$tmp"/bin/* "$tmp/sysroot/lib/rustlib/x/bin/llvm-profdata"
ours="is simee's own x86-64 CPU, not KVM, on simee's own x86 board"
echo "$ours" >"$tmp/cpu"
echo written >"$tmp/wrote"
run() { "$pgo" "$1" >"$tmp/said" 2>&1; }

# A function that ran, one that ran and is in a local part, and one that didn't.
cat >"$tmp/counts" <<'C'
Counters:
  _RNvCsAAAA_17simee_emu_x86gen5block:
    Hash: 0x1
    Counters: 3
    Block counts: [900, 50, 10]
  a.1f-cgu.0;_RNvCsAAAA_5simee4help:
    Hash: 0x2
    Counters: 1
    Block counts: [40]
  _RNvCsAAAA_5simee5never:
    Hash: 0x3
    Counters: 1
    Block counts: [0]
Functions shown: 3
C
message() { printf '{"reason":"compiler-message","message":{"message":"a.1f-cgu.0: %s Hash = 7 up to 0 count discarded"}}\n' "$1"; }
missing='no profile data available for function'
changed='function control flow change detected (hash mismatch)'

run plain || fail "the plain build"
run counters || fail "the counting build"
grep -q 'cfg simee_profile_training' "$tmp/cargo.log" || fail "the counting build has the cfg"
[ "$(grep -c -- '--locked --profile dist -p simee-emu --target t --features openh264$' "$tmp/cargo.log")" = 2 ] || fail "both are one command"
run boot || fail "a boot on simee's own CPU"
[ -s "$tmp/tree/target/pgo/emu.profdata" ] || fail "it leaves a profile"
grep -q 'provision 36' "$tmp/emu.log" || fail "it provisions"

echo "on KVM, on simee's own x86 board" >"$tmp/cpu"
run boot && fail "a boot on KVM must fail"
grep -q "wasn't on simee's own CPU" "$tmp/said" || fail "it says why"
[ ! -e "$tmp/tree/target/pgo/emu.profdata" ] || fail "and leaves no profile"
echo "is simee's own x86-64 CPU, interpreted, not KVM" >"$tmp/cpu"
run boot && fail "a boot on the interpreter must fail"
echo "$ours" >"$tmp/cpu"
echo "not written" >"$tmp/wrote"
run boot && fail "no profile written must fail"
echo written >"$tmp/wrote"
touch "$tmp/hangs"
run boot && fail "a boot that never completes must fail"
grep -q 'no boot in' "$tmp/said" || fail "it says so"
rm "$tmp/hangs"
run build && fail "no build without a profile"
run boot || fail "a boot again"

# Functions that aren't in emu have no counts: nothing is lost.
message "$missing _RNvCsAAAA_5simee6unused" >"$tmp/messages"
run build || fail "an unused function without counts is fine"
grep -q '0.00% of the counts lost' "$tmp/said" || fail "nothing lost"
# Nor in another crate's copy of a function that the profile has.
message "$missing _RNvCsAAAA_17simee_emu_x86gen5block" >"$tmp/messages"
run build || fail "another crate's copy is fine"
grep -q '0.00% of the counts lost' "$tmp/said" || fail "nothing lost with a copy"
# 4% of the counts, in a function that changed.
message "$changed _RNvCsAAAA_5simee4help" >"$tmp/messages"
run build || fail "4% is under the limit"
grep -q '4.00% of the counts lost, in 1 of the 2' "$tmp/said" || fail "4% lost"
message "$changed _RNvCsAAAA_17simee_emu_x86gen5block" >"$tmp/messages"
run build && fail "96% must fail"
# The same function under another crate hash, as with other features.
message "$missing _RNvCsBBBB_17simee_emu_x86gen5block" >"$tmp/messages"
run build && fail "a renamed function that ran is lost"
grep -q '96.00%' "$tmp/said" || fail "96% lost"
: >"$tmp/messages"
sed -i.bak 's/900, 50, 10/0, 0, 0/' "$tmp/counts"
run build && fail "a profile without the translator must fail"
mv "$tmp/counts.bak" "$tmp/counts"

run build || fail "the last build"
run test || fail "the tests"
grep -q 'pgo/use|-Cprofile-use=.*|test .*-p simee-emu-x86run -p simee-emu-x86soft -p simee-emu-x86cache' "$tmp/cargo.log" || fail "the tests use that build's directory"
grep -q '# plain' "$tmp/tree/target/t/dist/emu" || fail "until taken, the plain one is there"
run take || fail "take"
grep -q '# -Cprofile-use=' "$tmp/tree/target/t/dist/emu" || fail "the one with the profile is taken"
echo ok
