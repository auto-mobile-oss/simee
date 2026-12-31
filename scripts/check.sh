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
# one); the script tests (scripts/script-tests.sh) when a script, a workflow or a hook changed (CI's checks job runs them on every change:
# docs/development.md "What a pull request runs"); rustfmt; sim-core for wasm32-unknown-unknown, as the website builds it, when that std is
# installed (`rustup target add wasm32-unknown-unknown`; a skip line otherwise); that desktop/'s and
# website/'s (and player/'s and tear/'s) Cargo.lock still match the root crates they link (`cargo metadata --locked`); clippy for this host; rustdoc with warnings denied, plain as CI runs it and then with private items; clippy for the other platform's target when its std is
# installed (macOS code from Linux: `rustup target add aarch64-apple-darwin`, and the reverse),
# and for x86_64-pc-windows-msvc when its std is (CI's windows-cross-lint; a skip line otherwise),
# which type-checks code this host never compiles; the tests (nextest if installed) of the crates the
# change can reach (ci-scope's `tests=`; the whole workspace with --all, SIMEE_CHECK_ALL_TESTS=1, or
# when the scope can't be computed or names no crate);
# the web player's workspace when player/ changed; the desktop workspace when desktop/ or the 3D scene in player/scene (or player/Cargo.toml, which it inherits from) changed (or with --all), and from Linux its macOS code
# type-checked too when clang is installed. A change that touches only docs
# runs the linters and nothing else.
# Changed files are those since the merge base with origin/main, plus uncommitted ones.
# The linters, the stub tests and the python scope checks run beside the cargo steps (one lane
# each; the cargo steps share target/ and stay in order), and a plain run (no --quick or --all)
# skips clippy, rustdoc and the tests, and the Mac cross-lint, when `scripts/ci-scope.py changes`
# says the change can't reach the CI job they stand for (a website or desktop-only change).
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

# No incremental caches on a Mac: on 30 December 2026 they were 145 of the 192 GB in its worktrees' target folders. An edit loop's own
# `cargo c` keeps its caches, and CARGO_INCREMENTAL=1 keeps them here too (docs/development.md "Incremental caches on a Mac").
[[ $(uname -s) != Darwin ]] || export CARGO_INCREMENTAL="${CARGO_INCREMENTAL:-0}"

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
# No renames: a moved file is its old path and its new one, as ci-scope.py (and CI) read it.
changed=$( (
  git diff --no-renames --name-only "$base"...HEAD
  git diff --no-renames --name-only HEAD
  git ls-files --others --exclude-standard
) 2>/dev/null | sort -u)
touches() { [[ $mode == all ]] || command grep -qE "$1" <<<"$changed"; }

total=$(date +%s)
failed_steps=()
# What to do when a step fails, where its own output doesn't say (xtask's `fix_hint`, kept equal by a test).
fix_hint() {
  case $1 in
    "sim-core, sim-body, sim-recording (wasm32-unknown-unknown)") echo 'the website builds sim-core and sim-body for wasm (the 3D device view, #3655), and the web player sim-recording (#6293): gate a module that needs threads, files, processes or OS entropy with cfg(not(target_family = "wasm")) on its mod line in the lib.rs of crates/sim-core, crates/sim-body or crates/sim-recording, as recording is, and so the modules that use it' ;;
    "desktop lockfile") echo 'a root crate'"'"'s dependencies changed and desktop/Cargo.lock didn'"'"'t follow: run '"'"'cargo update --workspace --manifest-path desktop/Cargo.toml'"'"' (or any cargo build there) and commit the lock; CI'"'"'s --locked jobs fail on it' ;;
    "website lockfile") echo 'a root crate'"'"'s dependencies changed and website/Cargo.lock didn'"'"'t follow: run '"'"'cargo update --workspace --manifest-path website/Cargo.toml'"'"' (or any cargo build there) and commit the lock; CI'"'"'s --locked jobs fail on it' ;;
    "player lockfile") echo 'a root crate'"'"'s dependencies changed and player/Cargo.lock didn'"'"'t follow: run '"'"'cargo update --workspace --manifest-path player/Cargo.toml'"'"' (or any cargo build there) and commit the lock; CI'"'"'s --locked jobs fail on it' ;;
    "tear lockfile") echo 'a root crate'"'"'s dependencies changed and tear/Cargo.lock didn'"'"'t follow: run '"'"'cargo update --workspace --manifest-path tear/Cargo.toml'"'"' (or any cargo build there) and commit the lock; the Tear nightly'"'"'s --locked build fails on it' ;;
    "fmt (tear)") echo 'a file under tear/src isn'"'"'t rustfmt-clean: run '"'"'rustfmt --edition 2024 tear/src/main.rs'"'"' (it follows every model'"'"'s mod) and commit' ;;
    "tear clippy") echo 'tear/ didn'"'"'t lint or build: fix the warning above, or if it says the lock needs updating run '"'"'cargo metadata --format-version 1 --manifest-path tear/Cargo.toml >/dev/null'"'"' and commit tear/Cargo.lock (reproduce with '"'"'cargo clippy --locked --manifest-path tear/Cargo.toml --all-targets -- -D warnings'"'"')' ;;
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
    # In a lane (a background subshell) the array is the lane's own: the parent reads this file.
    [[ -z ${lane_failed:-} ]] || printf '%s\n' "$name" >>"$lane_failed"
  fi
}
# The end of the run: the failed steps, if any, else the all-passed line.
finish() {
  join_lanes
  if [[ ${#failed_steps[@]} -gt 0 ]]; then
    printf 'check: FAILED: %d step(s): %s\n' "${#failed_steps[@]}" "$(printf '%s, ' "${failed_steps[@]}" | sed 's/, $//')" >&2
    missing_linters
    exit 1
  fi
  echo "check: all passed in $(($(date +%s) - total))s"
  missing_linters
  exit 0
}

# Lanes. The cargo steps below run one after another on this shell (they share target/ and its
# lock); the linters, the scripts' stub tests and the python scope checks are lanes: background
# subshells that run beside them, each with its own output file, printed whole when it is
# joined. What CI's own scoping says the change reaches (`scripts/ci-scope.py changes`, as CI's
# `runner-scope` job and every scoped job's first step run it) is worked out in the background too, and the first step that needs it waits.
tmp=$(mktemp -d "${TMPDIR:-/tmp}/simee-check.XXXXXX") || exit 1
trap 'rm -rf "$tmp"; kill $(jobs -p) 2>/dev/null' EXIT
lane_names=()
lane_pids=()
lane() { # name function: run the function's steps in the background
  local name=$1 fn=$2
  (
    lane_failed="$tmp/$name.failed"
    "$fn"
  ) >"$tmp/$name.out" 2>&1 &
  lane_names+=("$name")
  lane_pids+=($!)
}
join_lanes() { # print each lane's output in the order the lanes started; take its failed steps
  local i
  for i in ${lane_names[@]+"${!lane_names[@]}"}; do
    wait "${lane_pids[$i]}" 2>/dev/null
    cat "$tmp/${lane_names[$i]}.out"
    if [[ -f $tmp/${lane_names[$i]}.failed ]]; then
      while IFS= read -r name; do failed_steps+=("$name"); done <"$tmp/${lane_names[$i]}.failed"
    fi
  done
  lane_names=()
  lane_pids=()
}
scope_pid=
if [[ $mode == changed && -n $changed ]] && command -v python3 >/dev/null 2>&1; then
  (printf '%s\n' "$changed" | python3 scripts/ci-scope.py changes --base "$base" >"$tmp/scope.txt" 2>/dev/null) &
  scope_pid=$!
fi
# Whether a step standing for CI's `linux` or `lint` scope runs: it doesn't when ci-scope says the
# change can't reach it (CI skips the job too). A run that isn't scoped (--quick, --all, git
# can't name the changes, ci-scope fails) runs everything.
scope_open() { # scope label
  local scope=$1 label=$2
  if [[ -n $scope_pid ]]; then
    wait "$scope_pid" 2>/dev/null
    scope_pid=
  fi
  if [[ -f $tmp/scope.txt ]] && command grep -qx "$scope=false" "$tmp/scope.txt"; then
    printf 'check: %-40sskipped: ci-scope: nothing the change touches reaches CI'"'"'s %s scope (CI skips it too)\n' "$label" "$scope"
    return 1
  fi
  return 0
}
# The crates whose tests the change can reach (ci-scope's `tests=`: the changed crates and every
# crate that depends on them), as `-p <crate>` words in test_scope; none (the whole workspace) for
# `all`, an empty list (a Linux-only crate's reach isn't in cargo metadata), a line that doesn't
# parse, no scope, or SIMEE_CHECK_ALL_TESTS set. CI's linux job tests the whole workspace anyway.
test_scope=()
test_scope_crates() {
  test_scope=()
  [[ -z ${SIMEE_CHECK_ALL_TESTS:-} || ${SIMEE_CHECK_ALL_TESTS} == 0 ]] || return 0
  [[ -f $tmp/scope.txt ]] || return 0
  local line crate
  # A Linux host reads `tests_linux=`: `tests=` follows a change only when it reaches `lint`, so a
  # Linux-only crate (emu-kvm) beside another crate's change would drop out of it.
  local key=tests
  [[ $host_scope == linux ]] && key=tests_linux
  line=$(command grep -m1 "^$key=" "$tmp/scope.txt") || return 0
  for crate in ${line#"$key"=}; do
    [[ $crate =~ ^[A-Za-z0-9_-]+$ && $crate != all ]] || {
      test_scope=()
      return 0
    }
    test_scope+=(-p "$crate")
  done
}
# The scope this host's own clippy, rustdoc and tests stand for: CI's linux job on Linux, the macOS
# lint (`lint` is the superset of what `mac` narrows it to) on a Mac, none elsewhere (Windows has
# its own job and paths).
case "$(uname -s)" in
  Linux) host_scope=linux ;;
  Darwin) host_scope=lint ;;
  *) host_scope=none ;;
esac

# How to install each linter CI runs (its checks job).
install_hint() {
  case $1 in
    typos) echo "cargo install typos-cli --locked" ;;
    shellcheck | shfmt | lychee | actionlint) echo "brew install $1  (or your package manager)" ;;
    yamllint) echo "pipx install yamllint" ;;
    *) echo "see the checks job in .github/workflows/ci.yml" ;;
  esac
}

# Docs need the linters too: before the docs-only exit. shellcheck needs shfmt to list the
# scripts. A missing linter is a check CI will run and this push didn't. They run in one lane
# (scripts/lint.sh puts shellcheck on every CPU, or granted core, itself).
skipped=()
linters=()
for tool in shellcheck shfmt lychee typos actionlint yamllint; do
  bin=$tool
  [[ $tool == shellcheck ]] && ! command -v shfmt >/dev/null 2>&1 && bin=shfmt
  if command -v "$bin" >/dev/null 2>&1; then
    linters+=("$tool")
  else
    printf 'check: %-40sskipped: %s not installed\n' "$tool" "$bin"
    skipped+=("$bin")
  fi
done
# shellcheck disable=SC2329 # run by `lane`, by name
lint_lane() {
  local tool lint_args=()
  # Only the scripts the change can affect go to the shellcheck run, not all of them (CI checks them all).
  [[ $mode == all || -z $changed ]] || lint_args=(--changed)
  for tool in ${linters[@]+"${linters[@]}"}; do
    step "$tool" scripts/lint.sh ${lint_args[@]+"${lint_args[@]}"} "$tool"
  done
}
lane lint lint_lane
# Every scripts/**/test-*.sh (scripts/script-tests.sh: several at once, a few seconds to about a
# minute) only when a script, a workflow or a hook changed, or git can't say what did. CI's checks job
# names its script tests one by one until #4027's workflow half lands (docs/development.md "What a
# pull request runs").
stub_tests() {
  [[ $mode != changed || -z $changed ]] || touches '^(scripts/|\.github/|\.githooks/)'
}
# shellcheck disable=SC2329 # run by `lane`, by name
stub_lane() {
  step "script tests" bash scripts/script-tests.sh
}
if stub_tests; then
  lane stub stub_lane
else
  printf 'check: %-40sskipped: no script, workflow or hook changed\n' "script tests"
fi
missing_linters() {
  [[ ${#skipped[@]} -gt 0 ]] || return 0
  printf 'check: WARNING: %d linter(s) CI runs were skipped here: %s\n' "${#skipped[@]}" "${skipped[*]}" >&2
  for t in "${skipped[@]}"; do printf 'check:   install %s: %s\n' "$t" "$(install_hint "$t")" >&2; done
}
if [[ $mode == all && ${#skipped[@]} -gt 0 ]]; then
  join_lanes
  missing_linters
  echo "check: FAILED: --all needs every linter CI's checks job runs" >&2
  exit 1
fi

if [[ $mode == changed && -n $changed ]] && ! command grep -qvE '\.md$|^docs/|\.png$' <<<"$changed"; then
  echo "check: only docs changed; nothing to build"
  finish
fi

# Without curl, the tests that install or provision from an archive (emu-sdk's installer and dhu
# tests, emu's provision tests) print SKIP and return instead of running (#1583). Archives unpack
# in-process (#3671), so neither zip nor unzip is needed.
if [[ $(uname -s) == Linux ]] && ! command -v curl >/dev/null 2>&1; then
  echo "check: warning: curl missing (apt-get install curl): the tests that install from an archive (emu-sdk's installer and dhu tests, emu's provision tests) will SKIP, and CI runs them" >&2
fi

# The python checks (they read the tree, not the build) run in a lane beside the cargo steps.
# shellcheck disable=SC2329 # run by `lane`, by name
py_lane() {
  step "macOS test list" python3 scripts/ci-scope.py check
  # Every module is named in its crate's MAP.md (AGENTS.md's Map is one line per crate, #1763).
  step "crate maps" python3 scripts/check-map.py
  # AGENTS.md's machine-checkable rules: where `unsafe` may live, versions that must agree (#4004).
  # No Windows build of repo-rules: `cargo xtask check` skips it there.
  step "repo rules" scripts/repo-rules.sh
  # Every fixture directory has a provenance.jsonc, bar the baseline's (#4111).
  step "fixture provenance" python3 -I scripts/check-fixture-provenance.py
  # The Python client against its fake server (#4126).
  step "python client" python3 -I -m unittest discover -s clients/python/tests
  # Its ruff, formatting and mypy; nothing without uv.
  step "python client lint" scripts/python-client.sh
  # The Go client: gofmt, vet and its tests; nothing without Go (#4126).
  step "go client" scripts/go-client.sh
}
lane py py_lane

installed_target() { rustup target list --installed 2>/dev/null | command grep -qx "$1"; }
# The macOS cross-lint from Linux, which has no Apple SDK (#1523; docs/development.md "Linting
# macOS code from Linux").
no_apple_sdk='target.aarch64-apple-darwin.rustflags=["--cfg","simee_no_apple_sdk"]'
no_apple_sdk_x86='target.x86_64-apple-darwin.rustflags=["--cfg","simee_no_apple_sdk"]'
# The Linux and Windows cross-lints have no C compiler for aws-lc, which sim-aap's tests need too.
no_cross_c_linux='target.x86_64-unknown-linux-gnu.rustflags=["--cfg","simee_no_cross_c"]'
no_cross_c_windows='target.x86_64-pc-windows-msvc.rustflags=["--cfg","simee_no_cross_c"]'
# rusqlite's bundled SQLite is C for the Apple target too: from Linux its build script takes the
# linked path instead, which compiles nothing (a lint links nothing).
no_bundled_sqlite='env.LIBSQLITE3_SYS_USE_PKG_CONFIG="1"'

# On a Mac that has grotz's address, the tests and the Linux clippy run on grotz beside the steps here, which leaves this
# machine what only it can do: its own clippy and the tests of macOS code (docs/bazel.md "Rust tests from a Mac"). When grotz can't
# run them, they run here at the end. `--all` and SIMEE_GROTZ=off keep everything here.
grotz=
# shellcheck disable=SC2329 # run by `lane`, by name
grotz_lane() {
  # Not `out`: `step` has its own, which `replay` would see.
  local start lane_out lane_code
  start=$(date +%s)
  lane_out=$(scripts/rust-grotz-test.sh --no-fallback ${test_scope[@]+"${test_scope[@]}"} 2>&1)
  lane_code=$?
  if [[ $lane_code == 90 ]]; then
    : >"$tmp/grotz.none"
    printf 'check: %-40snot run (%ss): %s\n' "tests and clippy (grotz)" $(($(date +%s) - start)) "$(tail -n 1 <<<"$lane_out")"
    return
  fi
  replay() {
    printf '%s\n' "$lane_out"
    return "$lane_code"
  }
  step "tests and clippy (grotz)" replay
  printf 'check: %-40snote: took %ss\n' "tests and clippy (grotz)" $(($(date +%s) - start))
  sed -n '/^Not tested by this run/,$s/^/check:   /p' <<<"$lane_out"
}
if [[ $mode != all && $(uname -s) == Darwin && ${SIMEE_GROTZ:-} != off ]] &&
  command grep -qs '^build:rbe --remote_executor=' user.bazelrc "$HOME/.config/simee/grotz.bazelrc" &&
  scope_open "$host_scope" "tests and clippy (grotz)"; then
  grotz=1
  test_scope_crates
  lane grotz grotz_lane
fi

step fmt cargo fmt --all --check
# The one enum `cargo fmt` can't reach.
step "fmt (Cmd enum)" scripts/lint.sh cmd-enum
step "fmt (desktop)" rustfmt --check --edition 2024 desktop/src/main.rs
# tear/ is a third workspace; its models are mods of main.rs, which rustfmt follows (#3778).
step "fmt (tear)" rustfmt --check --edition 2024 tear/src/main.rs
step "fmt (player)" rustfmt --check --edition 2024 player/core-web/src/lib.rs player/scene/src/lib.rs player/scene-web/src/lib.rs
# desktop/, website/ and player/ are their own workspaces linking root crates: a dependency change there
# leaves their Cargo.lock stale though neither directory changed (#1636). Builds nothing.
step "desktop lockfile" cargo metadata --locked --format-version 1 --manifest-path desktop/Cargo.toml
step "website lockfile" cargo metadata --locked --format-version 1 --manifest-path website/Cargo.toml
step "player lockfile" cargo metadata --locked --format-version 1 --manifest-path player/Cargo.toml
step "tear lockfile" cargo metadata --locked --format-version 1 --manifest-path tear/Cargo.toml
# The website builds sim-core for wasm (#1604): a module not gated off it breaks only that build.
# One crate, seconds warm, so before the workspace's clippy.
if [[ $mode != quick ]]; then
  if installed_target wasm32-unknown-unknown; then
    step "sim-core, sim-body, sim-recording (wasm32-unknown-unknown)" cargo check -p simee-core -p simee-body -p simee-recording --target wasm32-unknown-unknown --quiet
  else
    printf 'check: %-40sskipped: rustup target add %s\n' "sim-core, sim-body, sim-recording (wasm32-unknown-unknown)" wasm32-unknown-unknown
  fi
fi
if scope_open "$host_scope" clippy; then
  step clippy cargo clippy --all-targets --quiet -- -D warnings
fi
if scope_open "$host_scope" rustdoc; then
  # CI's command first: it warns of a public item's link to a private one, which the second hides.
  step rustdoc env RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --quiet
  step "rustdoc (private items)" env RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --document-private-items --quiet
fi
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
      aarch64-apple-darwin) no_sdk=(--config "$no_apple_sdk" --config "$no_bundled_sqlite") ;;
      x86_64-apple-darwin) no_sdk=(--config "$no_apple_sdk_x86" --config "$no_bundled_sqlite") ;;
      *) no_sdk=(--config "$no_cross_c_linux") ;;
    esac
    if installed_target "$other"; then
      # Neither cross target has a C toolchain for aws-lc (HTTPS inspection and MCP TLS, #714): Linux
      # from macOS has no cross compiler, and macOS from Linux has no Apple SDK (`cc` rejects
      # `-arch`). Both are checked without those default features; CI's Linux and macOS jobs lint them.
      printf 'check: %-40snote: without simee'"'"'s default features (inspection, TLS): no cross C compiler for aws-lc\n' "clippy ($other)"
      if [[ $other == *-apple-darwin ]]; then
        printf 'check: %-40snote: with --cfg simee_no_apple_sdk: blake3 without its C, sim-rtc without CryptoKit\n' "clippy ($other)"
      fi
      # (`${a[@]+...}`: an empty array under `set -u` in macOS's bash 3.2.)
      # The Mac targets are CI's mac-cross-lint (`lint`); the Linux target from a Mac is its linux job.
      other_scope=linux
      [[ $other == *-apple-darwin ]] && other_scope=lint
      if [[ -n $grotz && $other == *-linux-gnu ]]; then
        printf 'check: %-40snote: on grotz, with the tests\n' "clippy ($other)"
      elif scope_open "$other_scope" "clippy ($other)"; then
        step "clippy ($other)" cargo clippy --target "$other" --no-default-features ${no_sdk[@]+"${no_sdk[@]}"} --all-targets --quiet -- -D warnings
      fi
    else
      printf 'check: %-40sskipped: rustup target add %s\n' "clippy ($other)" "$other"
    fi
  done
  # The Windows target (CI's `windows` job): dead code behind `#[cfg(unix)]` tests only shows there (#770).
  if [[ $(uname -s) != MINGW* && $(uname -s) != MSYS* ]]; then
    win=x86_64-pc-windows-msvc
    if ! installed_target "$win"; then
      printf 'check: %-40sskipped: rustup target add %s\n' "clippy ($win)" "$win"
    else
      # No default features: aws-lc's C has no cross toolchain here (CI's `windows` job builds it, #714).
      printf 'check: %-40snote: without simee'"'"'s default features (inspection, TLS): no cross C compiler for aws-lc\n' "clippy ($win)"
      step "clippy ($win)" cargo clippy --workspace --no-default-features --config "$no_cross_c_windows" --all-targets --target "$win" --quiet -- -D warnings
    fi
  fi
fi
# The packages this change edits whose tests grotz can't stand for, as `-p <crate>` words in here_scope, and the nextest filter
# of their tests that run here: those that macOS code can change, and a package that Bazel leaves out whole. xtask's run too.
here_scope=()
here_filter=
tests_left_here() {
  local dirs file dir name terms=() on_mac="" left=""
  dirs=$(python3 scripts/ci-scope.py mac-only-dirs) || return 1
  while IFS= read -r file; do
    [[ $file =~ ^((crates|apps)/[^/]+|xtask)/ ]] || continue
    dir=${BASH_REMATCH[1]}
    name=$(sed -n 's/^name = "\(.*\)"$/\1/p' "$dir/Cargo.toml" 2>/dev/null | head -n 1)
    [[ -n $name ]] || continue
    if [[ $name == simee-whep-tests ]]; then
      left+="$name"$'\n'
    elif command grep -qx "$dir" <<<"$dirs" || [[ $file =~ \.(m|mm|h|swift|metal)$|/ios[^/]*(/|\.rs$)|/build\.rs$ ]] ||
      command grep -qsE 'target_os = "macos"|target_vendor = "apple"' "$file"; then
      on_mac+="$name"$'\n'
    fi
  done <<<"$changed"
  # xtask's tests read this script, the workflows and the generated docs: they run whenever the change can reach them.
  [[ ${#test_scope[@]} -gt 0 && " ${test_scope[*]} " != *" xtask "* ]] || left+=xtask$'\n'
  if [[ -n $on_mac ]]; then
    # shellcheck disable=SC2046 # package names, one word each
    here_filter=$(python3 scripts/ci-scope.py mac-filter $(sort -u <<<"$on_mac") 2>/dev/null) || return 1
    terms+=("$here_filter")
  fi
  while IFS= read -r name; do
    [[ -z $name ]] || terms+=("package(=$name)")
  done < <(sort -u <<<"$left")
  while IFS= read -r name; do
    [[ -z $name ]] || here_scope+=(-p "$name")
  done < <(sort -u <<<"$on_mac$left")
  here_filter=$(printf ' | %s' ${terms[@]+"${terms[@]}"})
  here_filter=${here_filter# | }
}
if [[ -n $grotz ]]; then
  join_lanes
  if [[ -f $tmp/grotz.none ]]; then
    grotz=
    other=x86_64-unknown-linux-gnu
    if [[ $mode != quick ]] && installed_target "$other"; then
      step "clippy ($other)" cargo clippy --target "$other" --no-default-features --config "$no_cross_c_linux" --all-targets --quiet -- -D warnings
    fi
  elif ! tests_left_here || ! cargo nextest --version >/dev/null 2>&1; then
    grotz= # can't tell which are left, or can't choose them: all of them
  elif ((${#here_scope[@]})); then
    step "tests (macOS code)" bash scripts/check-tmp-leaks.sh -- cargo nextest run "${here_scope[@]}" -E "$here_filter" --no-tests pass --no-fail-fast --status-level fail --final-status-level fail --hide-progress-bar
  else
    printf 'check: %-40snote: none left here: the change edits no macOS code\n' tests
  fi
fi
if [[ -z $grotz ]] && scope_open "$host_scope" tests; then
  # The tests run alone: timing-sensitive ones (adb handshakes, deadlines) fail when linters and
  # python checks take the CPUs, and a red gate costs a rerun of the whole suite.
  join_lanes
  test_scope_crates
  test_target=(--workspace)
  if ((${#test_scope[@]})); then
    test_target=("${test_scope[@]}")
    printf 'check: %-40snote: %d crates (ci-scope)\n' tests $((${#test_scope[@]} / 2))
  fi
  if cargo nextest --version >/dev/null 2>&1; then
    step tests bash scripts/check-tmp-leaks.sh -- cargo nextest run "${test_target[@]}" --no-fail-fast --status-level fail --final-status-level fail --hide-progress-bar
  else
    step tests bash scripts/check-tmp-leaks.sh -- cargo test "${test_target[@]}" --no-fail-fast --quiet
  fi
fi
# A strong import newer than macOS 11.0 stops dyld from loading emu or simee on older macOS.
if [[ $(uname -s) == Darwin ]]; then
  step "release imports" bash -c 'cargo build --release --quiet -p simee-emu -p simee && scripts/check-imports.sh'
fi
# The desktop is its own workspace with a large dependency (Rune): only when it changed. CI builds
# it on every pull request, which catches a shared crate's change breaking it.
if [[ $mode != quick ]] && touches '^(desktop/|player/(scene/|Cargo\.toml$))'; then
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
        --config 'env.CC_aarch64_apple_darwin="clang"' --config "$no_bundled_sqlite" --all-targets --quiet -- -D warnings
    fi
  fi
  step "desktop rustdoc" bash -c 'cd desktop && RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --quiet'
  step "desktop rustdoc (private items)" bash -c 'cd desktop && RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items --quiet'
  step "desktop tests" bash -c 'cd desktop && cargo test --quiet'
  if [[ $(uname -s) != Darwin ]]; then
    printf 'check: %-40snote: its macOS-only tests (the window'"'"'s own drag) did not run here: CI'"'"'s lint-test runs them\n' "desktop tests"
  fi
fi
# The web player's Rust, a workspace of its own: linted, documented and tested for this host (with the scene's compositor, which no
# other clippy denies a warning in), and linted for the browser. Its wasm build,
# its size and its JavaScript are CI's player.yml (player/build.sh runs them here).
if [[ $mode != quick ]] && touches '^player/'; then
  step "player clippy" cargo clippy --locked --manifest-path player/Cargo.toml --workspace --all-targets --all-features --quiet -- -D warnings
  if installed_target wasm32-unknown-unknown; then
    step "player clippy (wasm32-unknown-unknown)" cargo clippy --locked --manifest-path player/Cargo.toml -p simee-player-core-web -p simee-player-scene-web -p simee-scene --target wasm32-unknown-unknown --quiet -- -D warnings
  else
    printf 'check: %-40sskipped: rustup target add %s\n' "player clippy (wasm32-unknown-unknown)" wasm32-unknown-unknown
  fi
  step "player rustdoc" env RUSTDOCFLAGS="-D warnings" cargo doc --locked --manifest-path player/Cargo.toml --workspace --all-features --no-deps --quiet
  step "player rustdoc (private items)" env RUSTDOCFLAGS="-D warnings" cargo doc --locked --manifest-path player/Cargo.toml --workspace --all-features --no-deps --document-private-items --quiet
  step "player tests" cargo test --locked --manifest-path player/Cargo.toml --workspace --all-features --quiet
fi
# tear/ is a workspace of its own no other clippy covers: lint it, `--locked` (which also fails on a
# stale lock), without running a model (#3778). Its own files, a crate, or the root manifests changed.
if [[ $mode != quick ]] && touches '^(tear/|crates/|\.cargo/|rust-toolchain(\.toml)?$|Cargo\.(toml|lock)$)'; then
  step "tear clippy" cargo clippy --locked --manifest-path tear/Cargo.toml --all-targets --quiet -- -D warnings
fi
finish
