#!/usr/bin/env bash
# The Aeneas proofs (docs/verification.md): translates each verified crate to Lean with Charon and
# Aeneas, fails when the Lean model committed under verify/ differs from that translation, then
# checks every proof with `lake build`.
#
#   scripts/verify.sh            check: translate, compare, build the proofs
#   scripts/verify.sh --regen    write the translation into verify/ instead of comparing, then build
#   scripts/verify.sh --no-lean  translate and compare only (no Lean toolchain needed)
#
# Charon and Aeneas come from the Aeneas release verify/aeneas-release names, downloaded once into
# target/tools/ (or $AENEAS_DIR, a directory holding `aeneas` and `charon`), its archive's SHA-256
# checked against the one below. Charon builds the crate with the nightly toolchain the release names
# (installed with rustup on first use). Lean comes from verify/lean-toolchain through elan; the first
# `lake build` fetches Mathlib's prebuilt files (`lake exe cache get`) and builds Aeneas's library.
#
# To bump: set verify/aeneas-release to a newer nightly tag, the three checksums from its assets,
# and verify/lakefile.lean's Aeneas commit to the tag's (repo-rules.toml's `aeneas` rule), then
# `scripts/verify.sh --regen` and fix any proof the new translation breaks.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD

mode=check
lean=1
for arg in "$@"; do
  case "$arg" in
    --regen) mode=regen ;;
    --no-lean) lean=0 ;;
    -h | --help)
      sed -n '2,19p' "$0"
      exit 0
      ;;
    *)
      echo "verify.sh: unknown argument $arg" >&2
      exit 2
      ;;
  esac
done

# The crates Aeneas translates: crate directory, Lean module directory, Lean namespace.
crates=(
  "crates/emu-diskmath Simee/Diskmath simee.diskmath"
  "crates/emu-virtq Simee/Virtq simee.virtq"
  "crates/emu-stubproto Simee/Stubproto simee.stubproto"
  "crates/emu-vsockcredit Simee/Vsockcredit simee.vsockcredit"
  "crates/emu-ioapic Simee/Ioapic simee.ioapic"
  "crates/emu-lapic Simee/Lapic simee.lapic"
  "crates/emu-gicv3 Simee/Gicv3 simee.gicv3"
  "crates/emu-pciaddr Simee/Pciaddr simee.pciaddr"
  "crates/emu-rammap Simee/Rammap simee.rammap"
  "crates/emu-ticks Simee/Ticks simee.ticks"
  "crates/emu-x86walk Simee/X86walk simee.x86walk"
  "crates/emu-a64walk Simee/A64walk simee.a64walk"
  "crates/emu-gpumath Simee/Gpumath simee.gpumath"
  "crates/emu-guestclock Simee/Guestclock simee.guestclock"
  "crates/emu-netpkt Simee/Netpkt simee.netpkt"
  "crates/emu-pipeframe Simee/Pipeframe simee.pipeframe"
  "crates/emu-peermem Simee/Peermem simee.peermem"
  "crates/emu-x86math Simee/X86math simee.x86math"
  "crates/emu-a64math Simee/A64math simee.a64math"
  "crates/emu-adbframe Simee/Adbframe simee.adbframe"
  "crates/emu-blockmath Simee/Blockmath simee.blockmath"
  "crates/emu-elfmath Simee/Elfmath simee.elfmath"
  "crates/emu-erofsmath Simee/Erofsmath simee.erofsmath"
  "crates/sim-aapframe Simee/Aapframe simee.aapframe"
)

tag=$(cat verify/aeneas-release)
case "$(uname -s) $(uname -m)" in
  "Linux x86_64")
    asset=aeneas-linux-x86_64
    want=e711a995b8b3529de479bce197990b0ccb77d52dcb8040e682a5d1b54cc44962
    ;;
  "Linux aarch64" | "Linux arm64")
    asset=aeneas-linux-aarch64
    want=025e43e2b8e72119832ac1c5806f44e8e93931ac56a19a6ec5c3e88dca82686d
    ;;
  "Darwin arm64")
    asset=aeneas-macos-aarch64
    want=eed0f5acd78ed4bec99c7c7ac9e63b2689c9c6c1e0809e56d30f667e73243f19
    ;;
  *)
    echo "verify.sh: Aeneas publishes no build for $(uname -s) $(uname -m); set AENEAS_DIR to one you built" >&2
    exit 1
    ;;
esac

dir=${AENEAS_DIR:-$root/target/tools/aeneas-$tag}
if [ ! -x "$dir/aeneas" ]; then
  if [ -n "${AENEAS_DIR:-}" ]; then
    echo "verify.sh: no aeneas in AENEAS_DIR=$AENEAS_DIR" >&2
    exit 1
  fi
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  echo "verify.sh: downloading Aeneas $tag ($asset)"
  curl -sSfL --retry 3 -o "$tmp/aeneas.tar.gz" "https://github.com/AeneasVerif/aeneas/releases/download/$tag/$asset.tar.gz"
  got=$(if command -v sha256sum >/dev/null; then sha256sum "$tmp/aeneas.tar.gz"; else shasum -a 256 "$tmp/aeneas.tar.gz"; fi)
  if [ "${got%% *}" != "$want" ]; then
    echo "verify.sh: $asset.tar.gz has SHA-256 ${got%% *}, want $want" >&2
    exit 1
  fi
  mkdir -p "$dir.part"
  tar -xzf "$tmp/aeneas.tar.gz" -C "$dir.part"
  rm -rf "$dir"
  mv "$dir.part" "$dir"
fi

# Charon's driver links the nightly compiler it was built with.
nightly=$(sed -n 's/^channel = "\(.*\)"/\1/p' "$dir/rust-toolchain")
if ! rustup run "$nightly" rustc --version >/dev/null 2>&1; then
  rustup toolchain install "$nightly" --profile minimal -c rustc-dev -c llvm-tools -c rust-src
fi
libdir=$(rustup run "$nightly" rustc --print sysroot)/lib
export LD_LIBRARY_PATH="$libdir${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export DYLD_FALLBACK_LIBRARY_PATH="$libdir${DYLD_FALLBACK_LIBRARY_PATH:+:$DYLD_FALLBACK_LIBRARY_PATH}"

work=$(mktemp -d)
trap 'rm -rf "$work" ${tmp:+"$tmp"}' EXIT
stale=0
for entry in "${crates[@]}"; do
  read -r crate module ns <<<"$entry"
  name=$(basename "$crate")
  echo "verify.sh: translating $crate"
  (cd "$crate" && RUSTUP_TOOLCHAIN="$nightly" "$dir/charon" cargo --preset=aeneas --dest-file="$work/$name.llbc") >"$work/$name.charon.log" 2>&1 || {
    cat "$work/$name.charon.log" >&2
    exit 1
  }
  "$dir/aeneas" -backend lean "$work/$name.llbc" -dest "$work/out" -subdir "/$module/Code" -split-files -namespace "$ns" >"$work/$name.log" 2>&1 || {
    cat "$work/$name.log" >&2
    exit 1
  }
  # A template means Aeneas met a function it has no model of: the translation would rest on an axiom.
  if ls "$work/out/$module/Code/"*External_Template.lean >/dev/null 2>&1; then
    echo "verify.sh: Aeneas has no model of these, used by $crate; rewrite the Rust without them:" >&2
    grep -h '^/-- \[' "$work/out/$module/Code/"*External_Template.lean >&2 || true
    exit 1
  fi
  if [ "$mode" = regen ]; then
    rm -rf "verify/$module/Code"
    mkdir -p "verify/$module"
    cp -R "$work/out/$module/Code" "verify/$module/Code"
  elif ! diff -ru "verify/$module/Code" "$work/out/$module/Code"; then
    echo "verify.sh: verify/$module/Code is stale for $crate: run scripts/verify.sh --regen and fix the proofs it breaks" >&2
    stale=1
  fi
done
[ "$stale" = 0 ] || exit 1

if [ "$lean" = 1 ]; then
  # A `sorry` only warns in Lean: refuse it here, so a proof left unfinished can't pass.
  if grep -rnwE 'sorry|admit' --include='*.lean' verify/Simee; then
    echo "verify.sh: unfinished proof (sorry or admit) above" >&2
    exit 1
  fi
  cd verify
  # Mathlib's prebuilt files, only for the modules that Aeneas's library and the proofs import and what
  # those import: 1,504 of 9,117 files. Fetched again when a pin or that list changes, so that a bump
  # never builds Mathlib from source. The stamp is in Mathlib's build directory, so `lake clean` takes it too.
  lake env true # clones the packages
  modules=$(grep -rhoE '^(public |private |meta )*import (all )?Mathlib[A-Za-z0-9_.]*' --include='*.lean' \
    .lake/packages/aeneas/backends/lean Simee | sed 's/.* //' | sort -u)
  want=$(cat lean-toolchain lake-manifest.json - <<<"$modules" | cksum)
  stamp=.lake/packages/mathlib/.lake/build/simee-fetched
  if [ "$(cat "$stamp" 2>/dev/null)" != "$want" ]; then
    # shellcheck disable=SC2086 # one argument a module
    lake exe cache get $modules
    echo "$want" >"$stamp"
  fi
  lake build
fi
