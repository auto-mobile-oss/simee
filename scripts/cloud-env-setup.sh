#!/usr/bin/env bash
# Claude cloud environment setup for auto-mobile-oss/simee (Ubuntu 24.04 container, x86_64 or arm64).
# Paste into the environment's setup script. Idempotent: safe to re-run; every step warns and goes
# on rather than failing the whole setup, so a session still starts if one optional tool is missing.
#
# What it installs, matching .github/workflows/ci.yml and scripts/check.sh:
#   - the pinned Rust toolchain from rust-toolchain.toml (+ clippy, rustfmt, llvm-tools-preview),
#     the Linux std targets, and aarch64-apple-darwin std so check.sh can clippy macOS code from Linux
#   - cargo-nextest (CI's test runner), cargo-llvm-cov, typos
#   - the script and docs linters lint.sh runs: shellcheck, shfmt, actionlint, yamllint, lychee
#   - system libraries the workspace and the Rune desktop app build and render against: nasm
#     (openh264), libxkbcommon/wayland/X11 (Rune's windowing), Vulkan loader + Mesa lavapipe (wgpu
#     renders headless on the CPU: no GPU in the container), fontconfig/freetype, ALSA, udev
#   - then warms the cargo caches for the root workspace, desktop/ and website/
#   - for 10 GB, 3.8 GiB VMs (#1769): zip, unzip, ffmpeg, jq 1.7 or later, cargo-xwin with the Windows
#     std target, the wasm target and Chrome for Testing (scripts/chrome-fetch.sh), then a warm
#     build of the root workspace under scripts/low-disk.sh's settings (desktop/ and website/ only get
#     `cargo fetch`: their builds don't fit a 10 GB disk next to it) and a self-check that lists every required tool.
#     Capture a Hive snapshot from the result and workers start with the toolchain and warm
#     dependencies (docs/development.md "Cloud and Hive workers"). SIMEE_SETUP_WARM=0 skips the warm build.
# It does not install Android SDK images or emulators: cloud containers have no KVM, so device work
# stays on the owner's Mac (issues labeled needs-local:*).
set -uo pipefail

# The checkout is where this script lives: the environment may run it from the parent directory
# (cwd /home/user), where $PWD has no Cargo.toml and rust-toolchain.toml would go unread.
REPO="${REPO:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." 2>/dev/null && pwd)}"
[ -f "$REPO/Cargo.toml" ] || REPO="${CLAUDE_PROJECT_DIR:-$(git -C "$PWD" rev-parse --show-toplevel 2>/dev/null || echo "$PWD")}"
case "$(uname -m)" in
  x86_64 | amd64) ARCH=x86_64 ;;
  aarch64 | arm64) ARCH=aarch64 ;;
  *) ARCH="$(uname -m)" ;;
esac
SUDO=""
[ "$(id -u)" -eq 0 ] || SUDO="sudo"
step() { printf '\n==> %s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
export DEBIAN_FRONTEND=noninteractive

# Exact tool versions CI pins (ci.yml's taiki-e/install-action lines), so local results match CI.
SHELLCHECK_V=0.12.0
SHFMT_V=3.14.1
TYPOS_V=1.52.2
# The same two CI installs (ci.yml's `tool:` lines; repo-rules.toml's nextest and llvm-cov rules keep them equal).
NEXTEST_V=0.9.152
LLVM_COV_V=0.9.2
ACTIONLINT_V=1.7.12
# SHA-256 of the release tarballs (amd64 is ci.yml's `Install actionlint` value).
ACTIONLINT_SHA_AMD64=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8
ACTIONLINT_SHA_ARM64=325e971b6ba9bfa504672e29be93c24981eeb1c07576d730e9f7c8805afff0c6

step "system packages"
PKGS=(
  build-essential pkg-config clang cmake nasm git curl ca-certificates zip unzip xz-utils jq ffmpeg
  # the linker CI uses (docs/build.md "CI linker"); the cargo config below points the host at it
  mold
  python3 python3-venv
  libssl-dev
  # Rune / wgpu / winit on Linux (desktop/), and headless rendering on the CPU
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev wayland-protocols
  libx11-dev libxcursor-dev libxrandr-dev libxi-dev libx11-xcb-dev libxcb1-dev
  libvulkan-dev mesa-vulkan-drivers vulkan-tools libegl1 libgl1
  libfontconfig1-dev libfreetype-dev
  # audio and device enumeration crates
  libasound2-dev libudev-dev
)
if ! $SUDO apt-get install -y --no-install-recommends "${PKGS[@]}" >/tmp/apt.log 2>&1; then
  $SUDO apt-get update >/tmp/apt-update.log 2>&1 || warn "apt-get update failed"
  $SUDO apt-get install -y --no-install-recommends "${PKGS[@]}" >/tmp/apt.log 2>&1 ||
    warn "some system packages failed to install (see /tmp/apt.log)"
fi

# scripts/check.sh's mac-pool test needs jq 1.7 or later (Ubuntu 24.04 ships 1.7.1).
jq_ok() { jq --version 2>/dev/null | sed 's/^jq-//' | awk -F. '$1 > 1 || ($1 == 1 && $2 >= 7) { ok = 1 } END { exit !ok }'; }
if ! jq_ok; then
  JQ_ARCH=amd64
  [ "$ARCH" = aarch64 ] && JQ_ARCH=arm64
  if curl -fsSL --retry 3 -o /tmp/jq "https://github.com/jqlang/jq/releases/download/jq-1.7.1/jq-linux-$JQ_ARCH"; then
    $SUDO install -m 0755 /tmp/jq /usr/local/bin/jq || warn "jq install failed"
  else
    warn "jq 1.7 or later download failed"
  fi
fi

step "rust (rust-toolchain.toml)"
# Put rustup and cargo under /workspaces when it exists: only files there survive a VM sleep.
if [ -z "${RUSTUP_HOME:-}" ] && [ -d /workspaces ] && [ -w /workspaces ]; then
  export RUSTUP_HOME=/workspaces/.simee-toolchain/rustup CARGO_HOME=/workspaces/.simee-toolchain/cargo
  mkdir -p "$RUSTUP_HOME" "$CARGO_HOME"
fi
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
if ! command -v rustup >/dev/null 2>&1 && [ ! -x "$CARGO_HOME/bin/rustup" ]; then
  curl -fsSL --retry 3 https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none ||
    warn "rustup install failed"
fi
export PATH="$CARGO_HOME/bin:$PATH"
CHANNEL="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$REPO/rust-toolchain.toml" 2>/dev/null)"
CHANNEL="${CHANNEL:-stable}"
rustup toolchain install "$CHANNEL" --profile minimal \
  --component clippy --component rustfmt --component llvm-tools-preview ||
  warn "rust $CHANNEL install failed"
rustup default "$CHANNEL" >/dev/null 2>&1 || true
# Other-platform std targets: check.sh type-checks macOS code from Linux with clippy when the
# aarch64-apple-darwin std is installed; the Linux targets cover both container architectures;
# wasm32-unknown-unknown is the website's, which check.sh checks sim-core for (#1604).
for t in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu aarch64-apple-darwin wasm32-unknown-unknown x86_64-pc-windows-msvc; do
  rustup target add --toolchain "$CHANNEL" "$t" >/dev/null 2>&1 || warn "rustup target $t failed"
done
rustc --version && cargo --version

step "cargo tools (match CI)"
# cargo-binstall fetches prebuilt binaries: seconds instead of minutes of compiling each tool.
if ! command -v cargo-binstall >/dev/null 2>&1; then
  curl -fsSL --retry 3 https://raw.githubusercontent.com/cargo-bins/cargo-binstall/main/install-from-binstall-release.sh |
    bash >/tmp/binstall.log 2>&1 || warn "cargo-binstall install failed (see /tmp/binstall.log)"
fi
binstall() {
  if command -v cargo-binstall >/dev/null 2>&1; then
    cargo binstall -y --no-confirm --locked "$1" >/dev/null 2>&1 && return 0
  fi
  cargo install --locked "$1" >/dev/null 2>&1
}
binstall "cargo-nextest@$NEXTEST_V" || warn "cargo-nextest install failed"
binstall "cargo-llvm-cov@$LLVM_COV_V" || warn "cargo-llvm-cov install failed"
binstall "typos-cli@$TYPOS_V" || warn "typos install failed"

step "linker: mold"
# A worker links ~100 test binaries per `cargo t` on 4 vCPUs: link with mold, as CI's Linux jobs
# do (docs/build.md "CI linker"). The same wrapper as scripts/ci/mold-cc.sh (the last -fuse-ld
# wins over rustc's rust-lld one), named for the host's target only, in $CARGO_HOME's config so it
# outlives the checkout and the snapshot keeps it. The repository's .cargo/config.toml names no
# Linux linker, so nothing overrides it; without mold the wrapper is left out and cargo links as before.
if command -v mold >/dev/null 2>&1; then
  mkdir -p "$CARGO_HOME/bin"
  printf '#!/bin/sh\nexec cc "$@" -fuse-ld=mold\n' >"$CARGO_HOME/bin/simee-mold-cc"
  chmod +x "$CARGO_HOME/bin/simee-mold-cc"
  cfg="$CARGO_HOME/config.toml"
  if ! grep -q 'simee-mold-cc' "$cfg" 2>/dev/null; then
    printf '\n# simee cloud-env-setup.sh: link with mold\n[target.%s-unknown-linux-gnu]\nlinker = "%s"\n' \
      "$ARCH" "$CARGO_HOME/bin/simee-mold-cc" >>"$cfg"
  fi
  echo "mold: $(mold --version | head -1), the linker for $ARCH-unknown-linux-gnu in $cfg"
else
  warn "mold not installed: cargo links with rust-lld"
fi
binstall cargo-xwin || warn "cargo-xwin install failed (check.sh skips the Windows clippy)"
binstall lychee || warn "lychee install failed (lint.sh will skip it)"

step "script and workflow linters (lint.sh)"
BIN=/usr/local/bin
case "$ARCH" in
  x86_64) SC_ARCH=x86_64 GO_ARCH=amd64 ;;
  aarch64) SC_ARCH=aarch64 GO_ARCH=arm64 ;;
  *) SC_ARCH="$ARCH" GO_ARCH="$ARCH" ;;
esac
# Fetch and install one release binary; warns (never fails the setup) when either step fails.
install_shellcheck() {
  curl -fsSL --retry 3 "https://github.com/koalaman/shellcheck/releases/download/v$SHELLCHECK_V/shellcheck-v$SHELLCHECK_V.linux.$SC_ARCH.tar.xz" |
    tar -xJ -C /tmp || return 1
  $SUDO install -m 0755 "/tmp/shellcheck-v$SHELLCHECK_V/shellcheck" "$BIN/shellcheck"
}
install_shfmt() {
  curl -fsSL --retry 3 -o /tmp/shfmt "https://github.com/mvdan/sh/releases/download/v$SHFMT_V/shfmt_v${SHFMT_V}_linux_$GO_ARCH" || return 1
  $SUDO install -m 0755 /tmp/shfmt "$BIN/shfmt"
}
install_actionlint() {
  local sha tgz=/tmp/actionlint.tar.gz
  case "$GO_ARCH" in
    amd64) sha=$ACTIONLINT_SHA_AMD64 ;;
    arm64) sha=$ACTIONLINT_SHA_ARM64 ;;
    *) return 1 ;;
  esac
  curl -fsSL --retry 3 -o "$tgz" "https://github.com/rhysd/actionlint/releases/download/v$ACTIONLINT_V/actionlint_${ACTIONLINT_V}_linux_$GO_ARCH.tar.gz" || return 1
  echo "$sha  $tgz" | sha256sum -c - >/dev/null || return 1
  tar -xzf "$tgz" -C /tmp actionlint || return 1
  $SUDO install -m 0755 /tmp/actionlint "$BIN/actionlint"
}
if [ "$(shellcheck --version 2>/dev/null | sed -n 's/^version: //p')" != "$SHELLCHECK_V" ]; then
  install_shellcheck || warn "shellcheck install failed"
fi
if [ "$(shfmt --version 2>/dev/null)" != "v$SHFMT_V" ]; then
  install_shfmt || warn "shfmt install failed"
fi
if [ "$(actionlint -version 2>/dev/null | head -n1)" != "$ACTIONLINT_V" ]; then
  install_actionlint || warn "actionlint install failed"
fi
# Ubuntu 24.04's Python is externally managed (PEP 668): yamllint lives in a venv.
LINT_VENV="$HOME/.venvs/simee-lint"
if [ ! -x "$LINT_VENV/bin/yamllint" ]; then
  { python3 -m venv "$LINT_VENV" && "$LINT_VENV/bin/pip" install -q yamllint; } || warn "yamllint install failed"
fi
[ -x "$LINT_VENV/bin/yamllint" ] && $SUDO ln -sf "$LINT_VENV/bin/yamllint" "$BIN/yamllint"
# Symlink cargo-installed tools into /usr/local/bin so non-login shells find them too.
for b in cargo-nextest cargo-llvm-cov typos lychee; do
  [ -x "$CARGO_HOME/bin/$b" ] && $SUDO ln -sf "$CARGO_HOME/bin/$b" "$BIN/$b"
done
# The toolchain itself, for shells that never read ~/.bashrc: scripts/rust-wrappers.sh, which
# scripts/hive-repair.sh also restores from.
# shellcheck source=scripts/rust-wrappers.sh
if . "$REPO/scripts/rust-wrappers.sh"; then
  for b in "${SIMEE_RUST_WRAPPED[@]}"; do
    [ -x "$CARGO_HOME/bin/$b" ] || continue
    simee_install_rust_wrapper "$RUSTUP_HOME" "$CARGO_HOME" "$b" "$BIN" "$SUDO" || warn "$BIN/$b wrapper install failed"
  done
else
  warn "no $REPO/scripts/rust-wrappers.sh: toolchain wrappers not installed in $BIN"
fi

step "headless GPU (wgpu on Mesa lavapipe)"
# No GPU in the container: wgpu falls back to the lavapipe software Vulkan driver, so the desktop's
# headless scene tests and `--snap` renders run here (slowly). Confirm the ICD is visible.
compgen -G '/usr/share/vulkan/icd.d/lvp_icd*.json' >/dev/null ||
  warn "no lavapipe ICD found: desktop render tests will skip or fail"

step "shell env"
if ! grep -q '# >>> simee env >>>' "$HOME/.bashrc" 2>/dev/null; then
  cat >>"$HOME/.bashrc" <<'EOF'
# >>> simee env >>>
export LANG=C.UTF-8 LC_ALL=C.UTF-8
export RUSTUP_HOME="${RUSTUP_HOME:-@RUSTUP_HOME@}" CARGO_HOME="${CARGO_HOME:-@CARGO_HOME@}"
export PATH="$CARGO_HOME/bin:$HOME/.venvs/simee-lint/bin:$HOME/.local/bin:$PATH"
# Small container: scripts/low-disk.sh sets incremental off, no debuginfo and a job count that
# fits the RAM when the disk is short; nextest threads follow the CPUs.
[ -x @REPO@/scripts/low-disk.sh ] && eval "$(@REPO@/scripts/low-disk.sh env)"
export NEXTEST_TEST_THREADS="${NEXTEST_TEST_THREADS:-$(nproc)}"
# wgpu picks the software Vulkan driver; no display server.
export WGPU_BACKEND=vulkan
# <<< simee env <<<
EOF
  sed -i "s|@RUSTUP_HOME@|$RUSTUP_HOME|; s|@CARGO_HOME@|$CARGO_HOME|; s|@REPO@|$REPO|g" "$HOME/.bashrc"
fi

step "warm the cargo caches"
cd "$REPO" || {
  warn "repo not found at $REPO"
  exit 0
}
# A 10 GB disk cannot hold incremental output or debuginfo for every target: warm under the
# low-disk settings (#1769) so the snapshot holds dependencies, not caches check.sh would drop.
if [ -f Cargo.toml ] && [ "${SIMEE_SETUP_WARM:-1}" != 0 ]; then
  export SIMEE_LOW_DISK="${SIMEE_LOW_DISK:-1}"
  cargo fetch --locked >/dev/null 2>&1 || warn "cargo fetch (root) failed"
  # nextest --no-run builds every lib, bin and test target (what `cargo t` runs), so a separate
  # `cargo build` is redundant; clippy adds the check metadata `cargo c` / `cargo lint` reuse.
  # clippy --keep-going: one crate that needs macOS must not stop the rest.
  scripts/low-disk.sh run -- cargo nextest run --workspace --no-run --locked >/tmp/warm-nextest.log 2>&1 ||
    warn "nextest warm build had errors (see /tmp/warm-nextest.log)"
  scripts/low-disk.sh run -- cargo clippy --workspace --all-targets --locked --keep-going >/tmp/warm-clippy.log 2>&1 ||
    warn "clippy warm pass had errors (see /tmp/warm-clippy.log)"
  scripts/low-disk.sh prune
fi
for ws in desktop website; do
  if [ -f "$ws/Cargo.toml" ]; then
    (cd "$ws" && cargo fetch --locked >/dev/null 2>&1) || warn "$ws fetch failed"
  fi
done

step "chrome for testing"
CHROME_BIN="$(scripts/chrome-fetch.sh 2>/tmp/chrome-fetch.log)" || warn "chrome-fetch failed (see /tmp/chrome-fetch.log)"

step "self-check: tools scripts/check.sh needs"
missing=0
for t in rustc cargo cargo-nextest cargo-xwin typos shellcheck shfmt actionlint yamllint nasm jq zip unzip ffmpeg clang; do
  if command -v "$t" >/dev/null 2>&1; then
    printf '  %-14s %s\n' "$t" "$({ "$t" --version 2>/dev/null || "$t" -version 2>/dev/null; } | head -1)"
  else
    printf '  %-14s MISSING\n' "$t"
    missing=1
  fi
done
jq_ok || {
  echo "  jq             older than 1.7"
  missing=1
}
for t in wasm32-unknown-unknown x86_64-pc-windows-msvc aarch64-apple-darwin; do
  if grep -qx "$t" < <(rustup target list --installed 2>/dev/null); then
    echo "  target         $t"
  else
    echo "  target         $t MISSING"
    missing=1
  fi
done
if [ -x "${CHROME_BIN:-}" ]; then
  echo "  chrome         $CHROME_BIN"
else
  echo "  chrome         MISSING"
  missing=1
fi
[ "$missing" = 0 ] || warn "self-check: something above is missing; check.sh may skip or fail a step"
step "done"
