#!/usr/bin/env bash
# What CI checks, fastest first; each step prints its time. A failed step doesn't stop the rest: every failure is
# listed at the end and the exit status is 1.
#
#   scripts/check.sh            # everything the change needs (the pre-push hook runs this)
#   scripts/check.sh --quick    # linters, fmt, host clippy and tests only
#   scripts/check.sh --all      # every step, whatever changed
#
# On Windows, where there is no bash, `cargo xtask check` (xtask/) runs the same steps.
#
# Steps: the script and docs linters (scripts/lint.sh: each one installed here, else a skip
# line, a loud warning at the end, and under --all a failure: CI's checks job requires every
# one); the scripts' stub tests when a script, a workflow or a hook changed (CI runs all but two
# on every pull request: docs/development.md "What a pull request runs"); rustfmt; sim-core for wasm32-unknown-unknown, as the website builds it, when that std is
# installed (`rustup target add wasm32-unknown-unknown`; a skip line otherwise); that desktop/'s and
# website/'s Cargo.lock still match the root crates they link (`cargo metadata --locked`); clippy for this host; rustdoc with warnings denied; clippy for the other platform's target when its std is
# installed (macOS code from Linux: `rustup target add aarch64-apple-darwin`, and the reverse),
# and for x86_64-pc-windows-msvc when its std and cargo-xwin are (CI's windows job; a skip line otherwise),
# which type-checks code this host never compiles; the workspace tests (nextest if installed);
# the desktop workspace when desktop/ changed (or with --all), and from Linux its macOS code
# type-checked too when clang is installed. A change that touches only docs
# runs the linters and nothing else.
# Changed files are those since the merge base with origin/main, plus uncommitted ones.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

mode=changed
case "${1:-}" in
  --quick) mode=quick ;;
  --all) mode=all ;;
  "") ;;
  *)
    echo "usage: scripts/check.sh [--quick|--all]" >&2
    exit 2
    ;;
esac

base=$(git merge-base HEAD origin/main 2>/dev/null || git rev-parse HEAD~1 2>/dev/null || echo HEAD)
changed=$( (
  git diff --name-only "$base"...HEAD
  git diff --name-only HEAD
  git ls-files --others --exclude-standard
) 2>/dev/null | sort -u)
touches() { [[ $mode == all ]] || command grep -qE "$1" <<<"$changed"; }

total=$(date +%s)
failed_steps=()
# What to do when a step fails, where its own output doesn't say (xtask's `fix_hint`, kept equal by a test).
fix_hint() {
  case $1 in
    "sim-core (wasm32-unknown-unknown)") echo 'the website builds sim-core for wasm: gate a module that needs threads, files, processes or OS entropy with cfg(not(target_family = "wasm")) on its mod line in crates/sim-core/src/lib.rs, as recording is, and so the modules that use it' ;;
    "desktop lockfile") echo 'a root crate'"'"'s dependencies changed and desktop/Cargo.lock didn'"'"'t follow: run '"'"'cargo update --workspace --manifest-path desktop/Cargo.toml'"'"' (or any cargo build there) and commit the lock; CI'"'"'s --locked jobs fail on it' ;;
    "website lockfile") echo 'a root crate'"'"'s dependencies changed and website/Cargo.lock didn'"'"'t follow: run '"'"'cargo update --workspace --manifest-path website/Cargo.toml'"'"' (or any cargo build there) and commit the lock; CI'"'"'s --locked jobs fail on it' ;;
    *) ;;
  esac
}
step() {
  local name=$1
  shift
  local start
  start=$(date +%s)
  printf 'check: %-40s' "$name"
  local out
  if out=$("$@" 2>&1); then
    printf 'ok  (%ss)\n' $(($(date +%s) - start))
  else
    printf 'FAILED (%ss)\n\n%s\n\n  rerun: %s\n' $(($(date +%s) - start)) "$out" "$*"
    local fix
    fix=$(fix_hint "$name")
    [[ -z $fix ]] || printf '  fix: %s\n' "$fix"
    failed_steps+=("$name")
  fi
}
# The end of the run: the failed steps, if any, else the all-passed line.
finish() {
  if [[ ${#failed_steps[@]} -gt 0 ]]; then
    printf 'check: FAILED: %d step(s): %s\n' "${#failed_steps[@]}" "$(printf '%s, ' "${failed_steps[@]}" | sed 's/, $//')" >&2
    missing_linters
    exit 1
  fi
  echo "check: all passed in $(($(date +%s) - total))s"
  missing_linters
  exit 0
}

# How to install each linter CI runs (its checks job).
install_hint() {
  case $1 in
    typos) echo "cargo install typos-cli --locked" ;;
    shellcheck | shfmt | lychee | actionlint) echo "brew install $1  (or your package manager)" ;;
    yamllint) echo "pipx install yamllint" ;;
    *) echo "see the checks job in .github/workflows/ci.yml" ;;
  esac
}

# Seconds each, and docs need them too: before the docs-only exit. shellcheck needs shfmt to
# list the scripts. A missing linter is a check CI will run and this push didn't.
skipped=()
for tool in shellcheck shfmt lychee typos actionlint yamllint; do
  bin=$tool
  [[ $tool == shellcheck ]] && ! command -v shfmt >/dev/null 2>&1 && bin=shfmt
  if command -v "$bin" >/dev/null 2>&1; then
    step "$tool" scripts/lint.sh "$tool"
  else
    printf 'check: %-40sskipped: %s not installed\n' "$tool" "$bin"
    skipped+=("$bin")
  fi
done
# The scripts' stub tests (about 45 s together) only when a script, a workflow or a hook changed,
# or git can't say what did: CI runs all but two of them on every pull request
# (docs/development.md "What a pull request runs").
stub_tests() {
  [[ $mode != changed || -z $changed ]] || touches '^(scripts/|\.github/|\.githooks/)'
}
if stub_tests; then
  # The Xcode fallback's shell helper, against fake Xcode trees (it runs on any host).
  step "xcode-env test" bash scripts/test-xcode-env.sh
  # The self-hosted Mac routing and queue watchdog, against a stub gh (needs jq).
  if command -v jq >/dev/null 2>&1; then
    step "mac pool test" bash scripts/ci/test-mac-pool.sh
    step "nightly red issue test" bash scripts/ci/test-nightly-red-issue.sh
  else
    printf 'check: %-40sskipped: %s not installed\n' "mac pool test" jq
  fi
  # The desktop bundle's layout (the iOS camera shim beside the executable), with stub tools.
  step "desktop-app test" bash scripts/test-desktop-app.sh
  # The bench summary that flags starved runs, on synthetic result lines.
  step "bench-summary test" bash scripts/test-android-bench-summary.sh
  # The environment effects bench and its frame-log reader, against a fake desktop.
  step "environment bench test" bash scripts/bench/test-environment.sh
  # The bench partial results and round budget (lib.sh), on a run killed between rounds.
  step "bench checkpoint test" bash scripts/bench/test-checkpoint.sh
  step "release-changelog test" bash scripts/test-release-changelog.sh
  step "check-new-crates test" bash scripts/test-check-new-crates.sh
  # The crate maps checker, on a fixture tree (needs python3 like the step below).
  step "crate maps test" bash scripts/test-check-map.sh
  # The sim-core module coupling scan (#2634), on a fixture tree.
  step "sim-core modules test" bash scripts/test-sim-core-modules.sh
  # The patched-QEMU build script: its pin agrees with the workflow, a bad tarball is refused (no build).
  step "qemu-build test" bash scripts/test-qemu-build.sh
  # The iOS safe-area probe's runner fails when an orientation has no reading, with stub tools.
  step "ios-safe-areas test" bash scripts/test-ios-safe-areas.sh
  step "farm-bench-ios test" bash scripts/test-farm-bench-ios.sh
  # The Android farm bench's settle rule (#2718), on synthetic CPU traces.
  step "farm-bench-android test" bash scripts/test-farm-bench-android.sh
  # The Windows matrix's summary and timed-out rows, on fixture cell files (windows-matrix.yml).
  step "windows-matrix test" bash scripts/test-windows-matrix-summary.sh
  # The winget manifests a release renders (#2013), from a fixture version and sha256.
  step "winget-manifest test" bash scripts/test-winget-manifest.sh
  step "golden-cache test" bash scripts/ci/test-golden-complete.sh
  # CI's bounded apt installs (#1716), with a stub apt-get.
  step "apt-install test" bash scripts/ci/test-apt-install.sh
  # The Actions cache usage check (#1768), against saved API answers.
  step "cache-usage test" bash scripts/ci/test-cache-usage.sh
  # ci.yml's path scoping (scripts/ci-scope.py `changes`) on this tree's paths.
  step "ci-scope test" bash scripts/test-ci-scope.sh
else
  printf 'check: %-40sskipped: no script, workflow or hook changed (CI runs them)\n' "script stub tests"
fi
missing_linters() {
  [[ ${#skipped[@]} -gt 0 ]] || return 0
  printf 'check: WARNING: %d linter(s) CI runs were skipped here: %s\n' "${#skipped[@]}" "${skipped[*]}" >&2
  for t in "${skipped[@]}"; do printf 'check:   install %s: %s\n' "$t" "$(install_hint "$t")" >&2; done
}
if [[ $mode == all && ${#skipped[@]} -gt 0 ]]; then
  missing_linters
  echo "check: FAILED: --all needs every linter CI's checks job runs" >&2
  exit 1
fi

if [[ $mode == changed && -n $changed ]] && ! command grep -qvE '\.md$|^docs/|\.png$' <<<"$changed"; then
  echo "check: only docs changed; nothing to build"
  finish
fi

# Without zip and unzip, the tests that install or provision from an archive (emu-sdk's installer
# and dhu tests, emu's provision tests) print SKIP and return instead of running (#1583).
if [[ $(uname -s) == Linux ]]; then
  missing=$(for t in zip unzip; do command -v "$t" >/dev/null 2>&1 || printf '%s ' "$t"; done)
  if [[ -n $missing ]]; then
    echo "check: warning: ${missing}missing (apt-get install zip unzip): the tests that install from an archive (emu-sdk's installer and dhu tests, emu's provision tests) will SKIP, and CI runs them" >&2
  fi
fi

installed_target() { rustup target list --installed 2>/dev/null | command grep -qx "$1"; }
# The macOS cross-lint from Linux, which has no Apple SDK (#1523; docs/development.md "Linting
# macOS code from Linux").
no_apple_sdk='target.aarch64-apple-darwin.rustflags=["--cfg","simee_no_apple_sdk"]'
no_apple_sdk_x86='target.x86_64-apple-darwin.rustflags=["--cfg","simee_no_apple_sdk"]'

step fmt cargo fmt --all --check
step "fmt (desktop)" rustfmt --check --edition 2024 desktop/src/main.rs
# desktop/ and website/ are their own workspaces linking root crates: a dependency change there
# leaves their Cargo.lock stale though neither directory changed (#1636). Builds nothing.
step "desktop lockfile" cargo metadata --locked --format-version 1 --manifest-path desktop/Cargo.toml
step "website lockfile" cargo metadata --locked --format-version 1 --manifest-path website/Cargo.toml
# The website builds sim-core for wasm (#1604): a module not gated off it breaks only that build.
# One crate, seconds warm, so before the workspace's clippy.
if [[ $mode != quick ]]; then
  if installed_target wasm32-unknown-unknown; then
    step "sim-core (wasm32-unknown-unknown)" cargo check -p simee-core --target wasm32-unknown-unknown --quiet
  else
    printf 'check: %-40sskipped: rustup target add %s\n' "sim-core (wasm32-unknown-unknown)" wasm32-unknown-unknown
  fi
fi
step clippy cargo clippy --all-targets --quiet -- -D warnings
step rustdoc env RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --quiet
step "macOS test list" python3 scripts/ci-scope.py check
# Every module is named in its crate's MAP.md (AGENTS.md's Map is one line per crate, #1763).
step "crate maps" python3 scripts/check-map.py
# `audio_transcribe`'s Whisper engine (candle) is behind sim-api's off-by-default `transcribe`
# feature, so the clippy above never compiles it (#2952). A heavy first build: run with --all, or
# when the speech code or the manifests changed.
if [[ $mode != quick ]] && touches '^crates/sim-api/(src/transcribe|Cargo\.toml)|^crates/sim-core/src/(whisper|wav|resample)\.rs|^Cargo\.(toml|lock)$'; then
  step "clippy (transcribe)" cargo clippy -p simee-api --features transcribe --all-targets --quiet -- -D warnings
fi
if [[ $mode != quick ]]; then
  case "$(uname -s)" in
    Linux) others=(aarch64-apple-darwin x86_64-apple-darwin) ;;
    Darwin) others=(x86_64-unknown-linux-gnu) ;;
    *) others=() ;;
  esac
  # macOS from Linux has no Apple SDK: `--cfg simee_no_apple_sdk` swaps out the two dependencies
  # whose build scripts need one (blake3's NEON C for its Rust code, str0m's CryptoKit shim for no
  # DTLS backend; #1523). The desktop's step below takes it too. Both Mac architectures are linted
  # (the Intel one is CI's `lint-intel`, #240).
  for other in ${others[@]+"${others[@]}"}; do
    no_sdk=()
    case $other in
      aarch64-apple-darwin) no_sdk=(--config "$no_apple_sdk") ;;
      x86_64-apple-darwin) no_sdk=(--config "$no_apple_sdk_x86") ;;
      *) ;;
    esac
    if installed_target "$other"; then
      # Neither cross target has a C toolchain for aws-lc (HTTPS inspection and MCP TLS, #714): Linux
      # from macOS has no cross compiler, and macOS from Linux has no Apple SDK (`cc` rejects
      # `-arch`). Both are checked without those default features; CI's Linux and macOS jobs lint them.
      printf 'check: %-40snote: without simee'"'"'s default features (inspection, TLS): no cross C compiler for aws-lc\n' "clippy ($other)"
      if [[ ${#no_sdk[@]} -gt 0 ]]; then
        printf 'check: %-40snote: with --cfg simee_no_apple_sdk: blake3 without its C, sim-rtc without CryptoKit\n' "clippy ($other)"
      fi
      # (`${a[@]+...}`: an empty array under `set -u` in macOS's bash 3.2.)
      step "clippy ($other)" cargo clippy --target "$other" --no-default-features ${no_sdk[@]+"${no_sdk[@]}"} --all-targets --quiet -- -D warnings
    else
      printf 'check: %-40sskipped: rustup target add %s\n' "clippy ($other)" "$other"
    fi
  done
  # The Windows target (CI's `windows` job): dead code behind `#[cfg(unix)]` tests only shows there (#770).
  if [[ $(uname -s) != MINGW* && $(uname -s) != MSYS* ]]; then
    win=x86_64-pc-windows-msvc
    if ! installed_target "$win"; then
      printf 'check: %-40sskipped: rustup target add %s\n' "clippy ($win)" "$win"
    elif ! cargo xwin --version >/dev/null 2>&1; then
      printf 'check: %-40sskipped: cargo install cargo-xwin\n' "clippy ($win)"
    else
      # No default features: aws-lc's C has no cross toolchain here (CI's `windows` job builds it, #714).
      printf 'check: %-40snote: without simee'"'"'s default features (inspection, TLS): no cross C compiler for aws-lc\n' "clippy ($win)"
      step "clippy ($win)" cargo xwin clippy --workspace --no-default-features --all-targets --target "$win" --quiet -- -D warnings
    fi
  fi
fi
if cargo nextest --version >/dev/null 2>&1; then
  step tests bash scripts/check-tmp-leaks.sh -- cargo nextest run --workspace --no-fail-fast --status-level fail --final-status-level fail --hide-progress-bar
else
  step tests bash scripts/check-tmp-leaks.sh -- cargo test --workspace --no-fail-fast --quiet
fi
# A strong import newer than macOS 11.0 stops dyld from loading emu or simee on older macOS.
if [[ $(uname -s) == Darwin ]]; then
  step "release imports" bash -c 'cargo build --release --quiet -p simee-emu -p simee && scripts/check-imports.sh'
fi
# The desktop is its own workspace with a large dependency (Rune): only when it changed. CI builds
# it on every pull request, which catches a shared crate's change breaking it.
if [[ $mode != quick ]] && touches '^desktop/'; then
  step "desktop clippy" bash -c 'cd desktop && cargo clippy --all-targets --quiet -- -D warnings'
  # The desktop's macOS-only code (the menu bar, IOSurface, the window's own drag) type-checked
  # from Linux (#1557): its tests still run only on a Mac (CI's lint-test). clang assembles
  # psm's `.s` (Rune's stacker) for the target; nothing here needs an Apple SDK.
  if [[ $(uname -s) == Linux ]]; then
    mac=aarch64-apple-darwin
    if ! installed_target "$mac"; then
      printf 'check: %-40sskipped: rustup target add %s\n' "desktop clippy ($mac)" "$mac"
    elif ! command -v clang >/dev/null 2>&1; then
      printf 'check: %-40sskipped: install clang (it assembles psm for the target)\n' "desktop clippy ($mac)"
    else
      step "desktop clippy ($mac)" cargo clippy --manifest-path desktop/Cargo.toml --target "$mac" --config "$no_apple_sdk" \
        --config 'env.CC_aarch64_apple_darwin="clang"' --all-targets --quiet -- -D warnings
    fi
  fi
  step "desktop rustdoc" bash -c 'cd desktop && RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --quiet'
  step "desktop tests" bash -c 'cd desktop && cargo test --quiet'
  if [[ $(uname -s) != Darwin ]]; then
    printf 'check: %-40snote: its macOS-only tests (the window'"'"'s own drag) did not run here: CI'"'"'s lint-test runs them\n' "desktop tests"
  fi
fi
finish
