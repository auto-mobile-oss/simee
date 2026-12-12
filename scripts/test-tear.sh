#!/usr/bin/env bash
# Tests scripts/tear.sh against a stub cargo and a stub tear: it builds before every run, passes
# --no-build and the target directory cargo names, stops when the build fails, installs the CLI
# at tear-host's pinned rev, and `plant` fails when a model's planted bug passes.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
log="$work/calls"

# cargo: records its arguments; `build` fails when BUILD_FAILS is set; `metadata` names a target dir.
cat >"$work/cargo" <<'EOF'
#!/usr/bin/env bash
echo "cargo $*" >>"$CALLS"
case "$1" in
  build) [[ -z ${BUILD_FAILS:-} ]] ;;
  metadata) echo '{"packages":[],"target_directory":"/stub/target","version":1}' ;;
esac
EOF
# tear: records its arguments and CARGO_TARGET_DIR, prints $TEAR_OUT and exits $TEAR_RC.
cat >"$work/tear" <<'EOF'
#!/usr/bin/env bash
echo "tear $* target=${CARGO_TARGET_DIR:-}" >>"$CALLS"
printf '%b' "${TEAR_OUT:-}"
exit "${TEAR_RC:-0}"
EOF
chmod +x "$work/cargo" "$work/tear"

fails=0
run() {
  : >"$log"
  set +e
  CALLS="$log" CARGO="$work/cargo" TEAR="$work/tear" bash "$repo/scripts/tear.sh" "$@" >"$work/out" 2>&1
  rc=$?
  set -e
}
check() {
  local name="$1"
  shift
  if "$@"; then
    echo "ok: $name"
  else
    echo "FAIL: $name"
    sed 's/^/  | /' "$log" "$work/out"
    fails=$((fails + 1))
  fi
}
first_call() { grep -q "$1" <<<"$(head -n 1 "$log")"; }
last_call() { grep -q "$1" <<<"$(tail -n 1 "$log")"; }
said() { grep -q "$1" "$work/out"; }
unsaid() { ! said "$1"; }

run test --runs 5 --seed 7
check "test exits 0" test "$rc" = 0
check "test builds with --locked first" first_call '^cargo build --locked --manifest-path .*/tear/Cargo.toml$'
check "test runs tear with --no-build, its options and cargo's target dir" \
  last_call '^tear test .*/tear/Cargo.toml --no-build --runs 5 --seed 7 target=/stub/target$'

BUILD_FAILS=1 run test
check "a failed build exits 3" test "$rc" = 3
check "a failed build stops before tear runs" last_call '^cargo build '
check "a failed build says how to update the lock file" said 'commit tear/Cargo.lock'

run install
rev="$(sed -n 's/^tear-host = .*rev = "\([0-9a-f]*\)".*/\1/p' "$repo/tear/Cargo.toml")"
check "install pins the CLI to tear-host's rev" first_call "^cargo install --locked --git https://github.com/anomalyco/tear --rev $rev tear-cli\$"

TEAR_RC=1 TEAR_OUT='FAIL test a (m) — 0/1 passed\nFAIL test b (m) — 3/4 passed\nFAIL test: 2 tests, 0 passed, 2 not\n' run plant --runs 9
check "plant passes when every planted bug fails" test "$rc" = 0
check "plant counts the models, not the summary" said 'all 2 planted bugs failed'
check "plant passes --plant-bug and its options" last_call '^tear test .* --no-build --plant-bug --runs 9 '

TEAR_RC=1 TEAR_OUT='FAIL test a (m) — 0/1 passed\nPASS test b (m) — 9/9 passed\nFAIL test: 2 tests, 1 passed, 1 not\n' run plant
check "plant fails when a planted bug passes" test "$rc" = 1
check "plant names the model whose planted bug passed" said '^  b$'

TEAR_RC=3 TEAR_OUT='error: build\n' run plant
check "plant reports tear's own error" test "$rc" = 3

printf '%s\n' '   Compiling x' 'PASS test a (m) — 9/9 passed' 'FAIL test b (m) — 3/4 passed, 1 failed (9 steps)' \
  '  failed: assert:one (assert)' '    act assertion one failed at step 2' \
  '  replay: tear test tear/Cargo.toml --test b --replay tpbt1_X' 'FAIL test: 2 tests, 1 passed, 1 not' >"$work/run.log"
run summary "$work/run.log"
check "summary lists each result" said '^- PASS test a (m)'
check "summary names a failure's assertion" said '^  - failed: .assert:one (assert).$'
check "summary gives the wrapper's replay command" said '^  - replay: .scripts/tear.sh test --test b --replay tpbt1_X.$'
check "summary leaves out the build and the trace" unsaid 'Compiling\|act assertion'
: >"$work/empty.log"
run summary "$work/empty.log"
check "summary of a run that reported nothing says so" said '^No results'

if [[ $fails -gt 0 ]]; then
  echo "test-tear: $fails failed"
  exit 1
fi
echo "test-tear: all passed"
