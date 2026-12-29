#!/usr/bin/env bash
# `emu` for the Linux x86_64 release, built with a profile of one first boot of API 36 on simee's own x86-64 CPU
# (docs/design/x86-translator.md "A release with a profile"). release.yml's `build` runs `plain`, its `profile` job, beside that
# one, `counters` to `check` one after another, and `linux-archive` `take`:
#
#   pgo.sh plain      # `emu` as it is, at target/<target>/dist/emu: what ships when anything below fails
#   pgo.sh counters   # `emu` that counts what it runs
#   pgo.sh boot       # boots with it, and keeps the profile. Needs $ANDROID_HOME and $ANDROID_AVD_HOME, which it fills
#   pgo.sh build      # `emu` with the profile; fails when the compiler couldn't use enough of it (profile-dropped.py)
#   pgo.sh test       # the translator's tests, linked with the crates of that build
#   pgo.sh check      # boots that `emu`, on the device of `boot`
#   pgo.sh take       # puts it in the plain one's place, or fails and leaves that one whole
#
# All builds are one cargo command that differs only in RUSTFLAGS, which cargo leaves out of what names a function. With other
# features the names would differ, and the profile would fit nothing.
set -euo pipefail
cd "$(dirname "$0")/../.."

target=${PGO_TARGET:-x86_64-unknown-linux-gnu}
work=$PWD/target/pgo
profile=$work/emu.profdata
# How long the boot may take. On hosted runners it took 93 to 116 s.
limit=${PGO_BOOT_LIMIT:-600}

die() {
  echo "pgo.sh: $*" >&2
  exit 1
}

# emu_build <target directory> [cargo's arguments]
emu_build() {
  local dir=$1
  shift
  CARGO_TARGET_DIR=$dir cargo build --locked --profile dist -p simee-emu --target "$target" --features openh264 "$@"
}

use_profile="-Cprofile-use=$profile -Cllvm-args=-pgo-warn-missing-function -Cllvm-args=-no-pgo-warn-mismatch-comdat-weak=false"

counters() {
  # The file only for what runs without LLVM_PROFILE_FILE; the boot has it set.
  RUSTFLAGS="-Cprofile-generate=$work/other --cfg simee_profile_training" emu_build "$work/counters"
}

# boots <emu> <log> [name=value, for its environment]: API 36 to "boot completed" on simee's own CPU, and ends it.
boots() {
  local emu=$1 log=$2 began=$SECONDS
  # Emptied here: the background process gets to its own `>` later, and until then the last boot's "completed" is in it.
  : >"$log"
  # What a user without KVM gets: simee's own CPU, by `-accel off` also where the host has KVM.
  env -u EMU_X86_BOARD -u EMU_X86_CPU EMU_TIMEOUT_MULTIPLIER=10 "${@:3}" \
    "$emu" -avd train -accel off -cores 4 -no-audio -verbose -show-kernel >"$log" 2>&1 &
  guest=$!
  until grep -q '^emu: boot completed in' "$log"; do
    if ! kill -0 "$guest" 2>/dev/null || [ $((SECONDS - began)) -ge "$limit" ]; then
      tail -n 40 "$log" | cut -c1-300 >&2
      die "no boot in $((SECONDS - began)) s"
    fi
    sleep 1
  done
  echo "pgo.sh: booted in $((SECONDS - began)) s"
  # A boot on KVM would leave the whole translator without counts, and the compiler would take it for code that never runs.
  grep -q "^emu: guest CPU is simee's own x86-64 CPU, not KVM" "$log" || die "the boot wasn't on simee's own CPU: $(grep '^emu: guest CPU' "$log")"
  # Not SIGINT: bash starts what runs in the background with that one ignored.
  kill -TERM "$guest"
  for _ in $(seq 60); do
    kill -0 "$guest" 2>/dev/null || break
    sleep 1
  done
  kill -KILL "$guest" 2>/dev/null && die "emu didn't end"
  wait "$guest" || true
  guest=
}

# A step that fails or runs out of time leaves no emu behind: the job goes on.
guest=
# Waits for it too: a killed emu nobody waited for stays until the machine's PID 1 cleans it up.
trap '[ -z "$guest" ] || { kill -KILL "$guest" 2>/dev/null; wait "$guest" 2>/dev/null; } || true' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

boot() {
  local counts=$work/counters/$target/dist/emu log=$work/boot.log
  [ -n "${ANDROID_HOME:-}" ] && [ -n "${ANDROID_AVD_HOME:-}" ] || die "set ANDROID_HOME and ANDROID_AVD_HOME"
  # What it counts while it downloads and unpacks goes to $work/other: the hashes of gigabytes would be most of the profile.
  "$counts" -provision 36 -tag default -abi x86_64 -no-renderer
  "$counts" -provision-renderer
  "$counts" -create-avd train -sysdir system-images/android-36/default/x86_64 -no-golden
  rm -rf "$work/raw" "$profile"
  boots "$counts" "$log" LLVM_PROFILE_FILE="$work/raw/%p-%m.profraw"
  grep -q '^emu: profile written' "$log" || die "emu wrote no profile"
  "$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-profdata" merge -o "$profile" "$work"/raw/*.profraw
}

build() {
  [ -s "$profile" ] || die "no profile"
  local tool messages=$work/build.json
  tool=$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-profdata
  RUSTFLAGS=$use_profile emu_build "$work/use" --message-format=json >"$messages"
  "$tool" show --all-functions --counts "$profile" >"$work/profile.txt"
  python3 -I scripts/release/profile-dropped.py "$work/profile.txt" "$messages"
}

run_tests() {
  # The same directory and flags, so cargo takes the crates of the build above and compiles only the tests.
  RUSTFLAGS=$use_profile CARGO_TARGET_DIR=$work/use cargo test --locked --profile dist --target "$target" \
    -p simee-emu-x86run -p simee-emu-x86soft -p simee-emu-x86cache
}

take() {
  local to=target/$target/dist/emu
  # The rename is all or nothing; a copy that breaks off never has the name that ships.
  cp "$work/use/$target/dist/emu" "$to.new" && mv -f "$to.new" "$to" && return
  rm -f "$to.new"
  die "couldn't put emu with the profile in place: the plain one stays"
}

case "${1:-}" in
  plain) emu_build target ;;
  counters) counters ;;
  boot) boot ;;
  build) build ;;
  test) run_tests ;;
  check) boots "$work/use/$target/dist/emu" "$work/check.log" ;;
  take) take ;;
  *) die "usage: pgo.sh plain|counters|boot|build|test|check|take" ;;
esac
