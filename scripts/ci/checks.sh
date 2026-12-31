#!/usr/bin/env bash
# The checks of ci.yml's `checks` and `script-tests` jobs, in lanes run at once on the runner's 4 CPUs (#3309). `checks`
# runs `lint`, `repo`, `clients`, `fmt` and `locks`, `script-tests` runs `script` and `dex` (two jobs, two runners: all of it on
# one took 98 to 134 s, CPU-bound). `repo` and `dex` are what mek has no function for: `checks-host` runs them when mek answers
# the two jobs (scripts/ci/mek-route.sh), so a check mek can't run goes in one of these:
#
#   scripts/ci/checks.sh [LANE...]    # the named lanes, or all of them
#   scripts/ci/checks.sh --list
#
#   repo    the repository rules, scope and map checks, and the TLA+ specs
#   clients the Python and Go clients: tests and lints
#   fmt     rustfmt over the workspace, desktop/, tear/ and player/
#   locks   `cargo metadata --locked` over the other workspaces (desktop/ fetches a git dependency,
#           so it mostly waits on the network)
#   lint    scripts/lint.sh --require: shellcheck, shfmt, typos, actionlint, yamllint, provenance
#   script  every scripts/**/test-*.sh (scripts/script-tests.sh, strict: a test whose tool is missing
#           fails), the slowest started first (scripts/script-tests-slow.txt)
#   dex     what needs a JDK: a script test, and the on-device programs' dexes rebuilt from their sources
#
# Each lane's output is kept apart and printed whole, in a log group, when the lane ends. A step
# that fails is named in an error line (`checks: FAILED: <lane>: <step>`) and the lane goes on to
# its next step, so one run lists every failure; the exit status is 1 if any step failed. A lane
# runs its steps in order; CI installs the tools (shellcheck, shfmt, typos, actionlint, yamllint)
# and the Rust toolchain before this runs. --list prints each lane and its steps, one per line,
# without running them (scripts/ci/test-checks.sh compares the list with the checks the job ran before
# it moved here).
set -uo pipefail
cd "$(dirname "$0")/../.." || exit 1

# lane|step name|command, the command run by `bash -c` from the repository root.
# shellcheck disable=SC2016 # a step expands its own variables
steps=(
  # The script tests: every scripts/**/test-*.sh, several at once (scripts/script-tests.sh, #4027). A new
  # one runs here with no line added. They run on every change, not scoped like `linux`:
  # test-release-changelog.sh also lints the tree's changelog.d fragments, and a fragment-only PR must
  # not go unchecked. STRICT: a test whose tool is missing fails, not skips. Tests that run in another
  # job or workflow are in scripts/script-tests-exceptions.txt, with the reason.
  'script|script tests|SCRIPT_TESTS_STRICT=1 SCRIPT_TESTS_JOBS=4 bash scripts/script-tests.sh'
  # In script-tests-exceptions.txt, because mek runs that list and has no JDK.
  'dex|test-dex-names|SCRIPT_TESTS_STRICT=1 bash scripts/host-art/test-dex-names.sh'
  # The dexes simee carries for Android devices are byte for byte what their sources and pinned tools build (#6012). JDK 21 is
  # the version that writes those bytes.
  'dex|on-device dexes|JAVA_HOME=$JAVA_HOME_21_X64 crates/sim-android/native/build.sh --check'
  'lint|lint.sh|scripts/lint.sh --require shellcheck shfmt typos actionlint yamllint'
  # The macOS test list names every crate with macOS-specific code, and Linux x86 boot's push paths
  # every file its build reads (this reads `cargo metadata`).
  'repo|ci-scope check|python3 scripts/ci-scope.py check'
  'repo|check-map|python3 scripts/check-map.py'
  # AGENTS.md's machine-checkable rules (repo-rules.toml): where `unsafe` may live, tool and toolchain
  # versions that must agree, every installed tool pinned (#4004).
  'repo|test-repo-rules|scripts/test-repo-rules.sh'
  'repo|repo-rules|scripts/repo-rules.sh'
  # No dependency is built with other features by the commands the Linux jobs run in turn (#4293).
  'repo|test-check-feature-unification|scripts/test-check-feature-unification.sh'
  'repo|check-feature-unification|python3 -I scripts/check-feature-unification.py'
  # A job that restores a cache entry deletes rustdoc's output before `cargo doc` (#3309): 200 s against 23 s.
  'repo|test-check-rustdoc-fresh|scripts/test-check-rustdoc-fresh.sh'
  'repo|check-rustdoc-fresh|python3 -I scripts/check-rustdoc-fresh.py'
  # A published crate's package has every file the crate compiles in; only a release built the packages.
  'repo|check-package-files|python3 -I scripts/check-package-files.py'
  'repo|check-porting-map|python3 scripts/check-porting-map.py'
  'repo|check-fixture-provenance|python3 -I scripts/check-fixture-provenance.py'
  # The web player's npm packages: pinned, from npm's registry, with hashes and no install script (player/test/packages.mjs). Here
  # because player.yml isn't a required check; nothing is installed. Needs Node 22.18, which every hosted image has as its default.
  'repo|player package tests|node --test '"'"'player/test/*.test.mjs'"'"
  # In this lane, not `lint`'s: mek answers for that one and doesn't run this.
  'repo|cmd enum format|scripts/lint.sh --require cmd-enum'
  # The translator nightly's planted mistakes still apply to the code they change (#4838); builds nothing.
  'repo|x86 planted mistakes apply|scripts/x86-coherence-mistakes.sh --check'
  # Every config in docs/specs with its expected result (scripts/check-specs.sh, #2286): here, and so in `ci-ok`, a
  # few seconds with the pinned tlala's download. In this lane because mek has no function for it.
  'repo|check-specs|scripts/check-specs.sh'
  # The Python client against its fake server (#4126); the generated half is checked by the Rust tests.
  'clients|python client tests|python3 -I -m unittest discover -s clients/python/tests'
  # Its ruff, formatting and mypy, from its uv.lock.
  'clients|python client lint|scripts/python-client.sh --require'
  # The Go client: gofmt, vet and its tests, with the runner image's own Go (#4126).
  'clients|go client|scripts/go-client.sh --require'
  'fmt|cargo fmt|cargo fmt --all --check'
  'fmt|rustfmt desktop|rustfmt --check --edition 2024 desktop/src/main.rs'
  # tear/ is built by no pull request job (its models run nightly); these two are its checks here
  # (#3778, #4064).
  'fmt|rustfmt tear|rustfmt --check --edition 2024 tear/src/main.rs'
  'fmt|rustfmt player|rustfmt --check --edition 2024 player/core-web/src/lib.rs player/scene/src/lib.rs player/scene-web/src/lib.rs'
  # desktop/Cargo.lock and website/Cargo.lock still match the root crates they link (#1636): the pull
  # request check for them on every change, which `cargo xtask check` on Windows leaves to this job
  # (windows.yml). player/Cargo.lock and tear/Cargo.lock too.
  'locks|desktop lockfile|cargo metadata --locked --format-version 1 --manifest-path desktop/Cargo.toml > /dev/null'
  'locks|website lockfile|cargo metadata --locked --format-version 1 --manifest-path website/Cargo.toml > /dev/null'
  'locks|player lockfile|cargo metadata --locked --format-version 1 --manifest-path player/Cargo.toml > /dev/null'
  'locks|tear lockfile|cargo metadata --locked --format-version 1 --manifest-path tear/Cargo.toml > /dev/null'
)

# For scripts/ci/test-checks.sh: the steps of a fixture, one `lane|name|command` per line.
if [[ -n ${CHECKS_STEPS_FILE:-} ]]; then
  steps=()
  while IFS= read -r row || [[ -n $row ]]; do steps+=("$row"); done <"$CHECKS_STEPS_FILE"
fi
lanes=()
for row in "${steps[@]}"; do
  [[ " ${lanes[*]-} " == *" ${row%%|*} "* ]] || lanes+=("${row%%|*}")
done
all=("${lanes[@]}")

if [[ $# -gt 0 && $1 != --list ]]; then # the lanes asked for, each one that exists
  want=("$@")
  lanes=()
  for l in "${want[@]}"; do
    [[ " ${all[*]} " == *" $l "* ]] || {
      echo "checks: no lane $l (lanes: ${all[*]})" >&2
      exit 2
    }
    lanes+=("$l")
  done
fi

if [[ ${1:-} == --list ]]; then
  printf '%s\n' "${steps[@]}" | tr '|' '\t'
  exit 0
fi

tmp=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/checks.XXXXXX") || exit 1
trap 'rm -rf "$tmp"; kill $(jobs -p) 2>/dev/null' EXIT

run_lane() { # lane: its steps in order; each step's time, and its output when it fails
  local lane=$1 row name cmd start rc out
  for row in "${steps[@]}"; do
    [[ ${row%%|*} == "$lane" ]] || continue
    name=${row#*|}
    cmd=${name#*|}
    name=${name%%|*}
    start=$(date +%s)
    out=$(bash -c "$cmd" 2>&1)
    rc=$?
    if [[ $rc == 0 ]]; then
      printf 'ok     %3ss  %s\n' $(($(date +%s) - start)) "$name"
      # A step's own summary lines (script tests: each test's time) are worth keeping when it passes.
      [[ $lane != script ]] || printf '%s\n' "$out" | sed 's/^/         /'
    else
      printf 'FAILED %3ss  %s (exit %s)\n         rerun: %s\n%s\n' $(($(date +%s) - start)) "$name" "$rc" "$cmd" "$out"
      printf '%s\n' "$name" >>"$tmp/$lane.failed"
    fi
  done
}

total=$(date +%s)
pids=()
for lane in "${lanes[@]}"; do
  run_lane "$lane" >"$tmp/$lane.out" 2>&1 &
  pids+=($!)
done

failed=0
for i in "${!lanes[@]}"; do
  lane=${lanes[$i]}
  wait "${pids[$i]}" 2>/dev/null
  echo "::group::checks: $lane lane"
  cat "$tmp/$lane.out"
  echo "::endgroup::"
  if [[ -f $tmp/$lane.failed ]]; then
    failed=1
    while IFS= read -r name; do
      echo "::error title=checks: $lane::$name failed (its output is in the \"checks: $lane lane\" group)"
      echo "checks: FAILED: $lane: $name"
    done <"$tmp/$lane.failed"
  fi
done
echo "checks: $((${#steps[@]})) steps in ${#lanes[@]} lanes, $(($(date +%s) - total)) s wall"
exit "$failed"
