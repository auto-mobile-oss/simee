#!/usr/bin/env bash
# Repair what a Hive Snapshot restore drops, in about a second, before a worker builds.
#
#   scripts/hive-repair.sh           # repair and say what it fixed
#   scripts/hive-repair.sh --check   # say what is broken, change nothing (exit 1 when something is)
#
# Measured on 2026-12-09 (docs/development.md "Hive environment"): a restored worker can be missing
# rustup's proxies (cargo, rustc, ... in $CARGO_HOME/bin), $CARGO_HOME/config.toml (the mold
# linker) and the /usr/local/bin links, and no hard link survives a restore. The ~/.bashrc block
# scripts/cloud-env-setup.sh writes also names the checkout of the worker the Snapshot was taken
# from, which no later worker has, so low-disk.sh's settings never load. Everything here is
# idempotent and offline; anything it cannot repair it names, and scripts/cloud-env-setup.sh is
# the full reinstall. It also restores the toolchain wrappers setup writes into /usr/local/bin
# (scripts/rust-wrappers.sh) and replaces a dangling proxy link.
# Test overrides: SIMEE_REPAIR_BIN (default /usr/local/bin), SIMEE_REPAIR_BASHRC (default ~/.bashrc).
set -uo pipefail

check_only=0
case "${1:-}" in
  --check) check_only=1 ;;
  "") ;;
  *)
    echo "usage: scripts/hive-repair.sh [--check]" >&2
    exit 2
    ;;
esac

REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}
RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}
BIN=${SIMEE_REPAIR_BIN:-/usr/local/bin}
BASHRC=${SIMEE_REPAIR_BASHRC:-$HOME/.bashrc}
SUDO=""
[ "$(id -u)" -eq 0 ] || [ -w "$BIN" ] || SUDO="sudo"
broken=0
fixed=0

# One finding: in --check mode it is reported; otherwise the repair command runs.
fix() { # description, command...
  local what=$1
  shift
  broken=$((broken + 1))
  if [ "$check_only" = 1 ]; then
    echo "broken: $what"
  elif "$@"; then
    echo "repaired: $what"
    fixed=$((fixed + 1))
  else
    echo "could not repair: $what (run scripts/cloud-env-setup.sh)" >&2
  fi
}

# rustup's proxies: rustup runs as whichever tool its file is named after, so a link to it named
# `cargo` is cargo. rustup installs hard links; a symlink works the same and is what a Snapshot
# keeps more often.
if [ -x "$CARGO_HOME/bin/rustup" ]; then
  for p in cargo rustc rustdoc rustfmt cargo-clippy cargo-fmt clippy-driver rust-gdb rust-lldb; do
    # -e is false for a dangling link too, so -f replaces it.
    [ -e "$CARGO_HOME/bin/$p" ] || fix "rustup proxy $CARGO_HOME/bin/$p" ln -sf rustup "$CARGO_HOME/bin/$p"
  done
else
  echo "broken: no rustup in $CARGO_HOME/bin: run scripts/cloud-env-setup.sh" >&2
  broken=$((broken + 1))
fi

# The mold linker wrapper and its line in $CARGO_HOME/config.toml (cloud-env-setup.sh "linker: mold").
mold_config() {
  mkdir -p "$CARGO_HOME/bin" || return 1
  printf '#!/bin/sh\nexec cc "$@" -fuse-ld=mold\n' >"$CARGO_HOME/bin/simee-mold-cc" || return 1
  chmod +x "$CARGO_HOME/bin/simee-mold-cc" || return 1
  grep -q 'simee-mold-cc' "$CARGO_HOME/config.toml" 2>/dev/null && return 0
  local arch
  case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) arch=$(uname -m) ;;
  esac
  printf '\n# simee cloud-env-setup.sh: link with mold\n[target.%s-unknown-linux-gnu]\nlinker = "%s"\n' \
    "$arch" "$CARGO_HOME/bin/simee-mold-cc" >>"$CARGO_HOME/config.toml"
}
if command -v mold >/dev/null 2>&1; then
  if ! grep -q 'simee-mold-cc' "$CARGO_HOME/config.toml" 2>/dev/null || [ ! -x "$CARGO_HOME/bin/simee-mold-cc" ]; then
    fix "the mold linker in $CARGO_HOME/config.toml" mold_config
  fi
fi

# Links into $BIN, for shells that never read ~/.bashrc (cloud-env-setup.sh "script and workflow linters").
link_tool() { $SUDO ln -sf "$1" "$2"; }
yamllint_venv="$HOME/.venvs/simee-lint/bin/yamllint"
if [ -x "$yamllint_venv" ] && [ ! -e "$BIN/yamllint" ]; then
  fix "$BIN/yamllint" link_tool "$yamllint_venv" "$BIN/yamllint"
fi
for b in cargo-nextest cargo-llvm-cov typos lychee; do
  if [ -x "$CARGO_HOME/bin/$b" ] && [ ! -e "$BIN/$b" ]; then
    fix "$BIN/$b" link_tool "$CARGO_HOME/bin/$b" "$BIN/$b"
  fi
done

# The toolchain's wrappers in $BIN, written as cloud-env-setup.sh writes them (scripts/rust-wrappers.sh).
# shellcheck source=scripts/rust-wrappers.sh
. "$REPO/scripts/rust-wrappers.sh"
# Every wrapped tool is rustup or one of its proxies, which the loop above has put back.
if [ -x "$CARGO_HOME/bin/rustup" ]; then
  for b in "${SIMEE_RUST_WRAPPED[@]}"; do
    [ -x "$BIN/$b" ] || fix "$BIN/$b wrapper" simee_install_rust_wrapper "$RUSTUP_HOME" "$CARGO_HOME" "$b" "$BIN" "$SUDO"
  done
fi

# The ~/.bashrc block's checkout path: point it at this checkout (no sed -i: BSD and GNU differ).
repoint_bashrc() {
  sed "s|$1/scripts/low-disk.sh|$REPO/scripts/low-disk.sh|g" "$BASHRC" >"$BASHRC.simee-repair" &&
    cat "$BASHRC.simee-repair" >"$BASHRC" && rm -f "$BASHRC.simee-repair"
}
if grep -q '# >>> simee env >>>' "$BASHRC" 2>/dev/null; then
  old=$(sed -n 's|^\[ -x \(.*\)/scripts/low-disk.sh \].*|\1|p' "$BASHRC" | head -n1)
  if [ -n "$old" ] && [ "$old" != "$REPO" ]; then
    fix "$BASHRC names the checkout $old, not $REPO" repoint_bashrc "$old"
  fi
fi

if [ "$check_only" = 1 ]; then
  [ "$broken" = 0 ] && echo "hive-repair: nothing to repair"
  [ "$broken" = 0 ]
  exit
fi
echo "hive-repair: $fixed repaired, $((broken - fixed)) left"
[ "$broken" = "$fixed" ]
