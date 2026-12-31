#!/usr/bin/env bash
# needs: python3
# Tests for scripts/rust-grotz-test.sh with a fake bazel, cargo and waaagh: where clippy and the tests run, when they fall back to cargo, the
# exit code, and that every end names what wasn't tested. Runs nothing real.
#
#   scripts/test-rust-grotz-test.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-rust-grotz-test.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() {
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}

mkdir -p "$work/scripts" "$work/bin" "$work/home/.config/simee" "$work/nobazel"
cp "$here/rust-grotz-test.sh" "$here/grotz-watch.py" "$work/scripts/"
echo 'print("-p simee-core -p simee-whep-tests -p simee -p xtask")' >"$work/scripts/bazel-gen.py"
cat >"$work/bin/bazel" <<'STUB'
#!/bin/sh
echo "bazel $*" >>"$FAKE_LOG"
[ -z "${FAKE_BAZEL:-}" ] || eval "$FAKE_BAZEL"
exit "${FAKE_BAZEL_EXIT:-0}"
STUB
cat >"$work/bin/cargo" <<'STUB'
#!/bin/sh
case $1 in
  metadata) echo '{"workspace_root":"/w","packages":[{"name":"simee-core","manifest_path":"/w/crates/sim-core/Cargo.toml"},{"name":"simee","manifest_path":"/w/apps/simee/Cargo.toml"},{"name":"simee-whep-tests","manifest_path":"/w/crates/sim-whep-tests/Cargo.toml"},{"name":"simee-emu-vmm","manifest_path":"/w/crates/emu-vmm/Cargo.toml"},{"name":"xtask","manifest_path":"/w/xtask/Cargo.toml"}]}' ;;
  clippy) echo "cargo $*" >>"$FAKE_LOG"; exit "${FAKE_CLIPPY_EXIT:-0}" ;;
  nextest) [ "$2" = --version ] || { echo "cargo $*" >>"$FAKE_LOG"; exit "${FAKE_CARGO_EXIT:-0}"; } ;;
esac
STUB
cat >"$work/bin/waaagh" <<'STUB'
#!/bin/sh
echo "waaagh $*" >>"$FAKE_LOG"
[ -z "${FAKE_NO_TURN:-}" ] || exit "$FAKE_NO_TURN"
while [ "$1" != -- ]; do shift; done
shift
exec "$@"
STUB
chmod +x "$work/bin/"*
cp "$work/bin/cargo" "$work/bin/waaagh" "$work/nobazel/"
rc=$work/home/.config/simee/grotz.bazelrc

run() { # [VAR=value...] [-- ARG...]
  local vars=()
  while [ $# -gt 0 ] && [ "$1" != -- ]; do
    vars+=("$1")
    shift
  done
  [ $# -eq 0 ] || shift
  : >"$work/log"
  env -u SIMEE_GROTZ -u WAAAGH_WAIT -u WAAAGH_BUILD_CORES PATH="$work/bin:/usr/bin:/bin" HOME="$work/home" FAKE_LOG="$work/log" ${vars[@]+"${vars[@]}"} \
    bash "$work/scripts/rust-grotz-test.sh" "$@" >"$work/out" 2>"$work/err"
  code=$?
}
names_the_rest() { grep -q '3 of 5 packages' "$work/out" && grep -q '^  simee-emu-vmm simee-whep-tests xtask$' "$work/out"; }

echo 'build:rbe --remote_executor=grpcs://nowhere.invalid' >"$rc"
run
check "with an address the tests run on grotz, in a turn of one core" "$([ "$code" = 0 ] &&
  grep -q '^waaagh build run --wait 60m --priority review --cores-max 1 ' "$work/log" &&
  grep -q "^bazel --bazelrc=$rc test --config=rbe-rust --config=clippy .* //crates/... //apps/... -//crates/sim-whep-tests/...$" "$work/log" &&
  ! grep -q '^cargo' "$work/log" && grep -q 'PASSED on grotz' "$work/out" && echo ok)"
check "a green run names the packages it left out" "$(names_the_rest && echo ok)"

run FAKE_BAZEL_EXIT=3
check "a failed test fails the run and doesn't run again here" "$([ "$code" = 3 ] && ! grep -q '^cargo' "$work/log" &&
  grep -q 'FAILED on grotz' "$work/out" && names_the_rest && echo ok)"

for exit in 32 34 39; do
  run FAKE_BAZEL_EXIT=$exit
  check "when grotz fails (exit $exit) the same packages run here, clippy too" "$([ "$code" = 0 ] &&
    grep -q '^cargo clippy --locked -p simee-core -p simee --all-targets --quiet -- -D warnings$' "$work/log" &&
    grep -q '^cargo nextest run --locked -p simee-core -p simee --lib --bins --no-fail-fast ' "$work/log" &&
    grep -q "PASSED here with cargo .*exit code $exit" "$work/out" && names_the_rest && echo ok)"
done
run FAKE_BAZEL_EXIT=34 FAKE_CARGO_EXIT=100
check "a test that fails here fails the run" "$([ "$code" = 100 ] && grep -q 'FAILED here with cargo' "$work/out" && echo ok)"

run FAKE_BAZEL_EXIT=34 FAKE_CLIPPY_EXIT=101
check "a lint that fails here fails the run, and the tests still run" "$([ "$code" = 101 ] && grep -q '^cargo nextest run' "$work/log" &&
  grep -q 'FAILED here with cargo' "$work/out" && echo ok)"
for exit in 32 34 39; do
  run FAKE_BAZEL_EXIT=$exit -- --no-fallback
  check "--no-fallback: when grotz fails (exit $exit) it says so with 90, and nothing runs here" "$([ "$code" = 90 ] &&
    ! grep -q '^cargo' "$work/log" && grep -q "NOT RUN on grotz: .*exit code $exit" "$work/out" && echo ok)"
done
# Ends at the interrupt, as Bazel does; `sleep` in short pieces, so that sh sees it.
# shellcheck disable=SC2016 # the fake Bazel expands it
hang='trap "echo interrupted >>$FAKE_LOG; exit 8" INT; while :; do sleep 0.1; done'
run SIMEE_GROTZ_STILL=1 FAKE_BAZEL="echo '[3 / 9] 2 actions running; Compiling x; 52s remote' >&2; $hang" -- --no-fallback
check "a run where nothing finishes is interrupted, says what still ran, and judges nothing" "$([ "$code" = 90 ] &&
  grep -q '^interrupted$' "$work/log" && grep -q 'Compiling x; 52s remote' "$work/err" &&
  grep -q 'NOT RUN on grotz: nothing finished on grotz for 1 s, and nothing was judged' "$work/out" && ! grep -q 'FAILED\|PASSED' "$work/out" && echo ok)"
run SIMEE_GROTZ_STILL=1 FAKE_BAZEL="echo '[3 / 9] a' >&2; $hang"
check "without --no-fallback the same packages then run here" "$([ "$code" = 0 ] && grep -q '^cargo nextest' "$work/log" &&
  grep -q 'PASSED here with cargo .*nothing finished on grotz' "$work/out" && echo ok)"
# shellcheck disable=SC2016 # the fake Bazel expands it
run SIMEE_GROTZ_STILL=5 FAKE_BAZEL='for n in 1 2 3 4 5; do echo "[$n / 9] a" >&2; sleep 1.2; done; echo "ERROR: x" >&2'
check "a slow run whose count moves goes on; its progress isn't shown, its errors are" "$([ "$code" = 0 ] &&
  grep -q '^ERROR: x$' "$work/err" && ! grep -q '/ 9\]' "$work/err" && grep -q 'PASSED on grotz' "$work/out" && echo ok)"
run SIMEE_GROTZ_STILL=1 FAKE_BAZEL='echo "Another command (pid=1) is running. Waiting for it to complete on the server" >&2; sleep 2.5'
check "waiting for another command in the checkout doesn't count" "$([ "$code" = 0 ] && grep -q '^Another command' "$work/err" && echo ok)"
run FAKE_BAZEL_EXIT=3 -- --no-fallback
check "--no-fallback: a failed test is still a failure" "$([ "$code" = 3 ] && grep -q 'FAILED on grotz' "$work/out" && echo ok)"
run WAAAGH_BUILD_CORES=4
check "inside a turn it asks for no second one" "$([ "$code" = 0 ] && ! grep -q '^waaagh' "$work/log" && grep -q '^bazel' "$work/log" && echo ok)"
run -- -p simee-core -p simee-emu-vmm
check "-p: only the chosen package Bazel covers, by its directory; the other is named" "$([ "$code" = 0 ] &&
  grep -q -- ' -- //crates/sim-core/...$' "$work/log" && grep -q '1 of 2 packages:$' "$work/out" && grep -q '^  simee-emu-vmm$' "$work/out" && echo ok)"
run -- -p simee-emu-vmm
check "-p: a package Bazel doesn't cover runs here" "$([ "$code" = 0 ] && ! grep -q '^bazel' "$work/log" &&
  grep -q '^cargo nextest run --locked -p simee-emu-vmm --lib' "$work/log" && grep -q 'covers none' "$work/out" && echo ok)"
run -- -p simee-nope
check "-p: a name that is no package is a usage error" "$([ "$code" = 2 ] && [ ! -s "$work/log" ] && grep -q 'no such package: simee-nope' "$work/err" && echo ok)"
run -- -p
check "-p without a name is a usage error" "$([ "$code" = 2 ] && [ ! -s "$work/log" ] && echo ok)"
run SIMEE_GROTZ=off
check "SIMEE_GROTZ=off runs here, in a turn" "$([ "$code" = 0 ] && ! grep -q '^bazel' "$work/log" &&
  grep -q '^waaagh .* -- cargo nextest run' "$work/log" && grep -q 'SIMEE_GROTZ=off' "$work/out" && echo ok)"
run FAKE_NO_TURN=75
check "no turn is not a pass, and nothing runs" "$([ "$code" = 75 ] && ! grep -q '^bazel\|^cargo' "$work/log" &&
  grep -q 'NOT RUN' "$work/out" && echo ok)"
run PATH="$work/nobazel:/usr/bin:/bin"
check "without Bazel the tests run here" "$([ "$code" = 0 ] && grep -q '^cargo nextest' "$work/log" && grep -q 'no bazel' "$work/out" && echo ok)"

cp "$rc" "$work/user.bazelrc"
run
check "the checkout's own user.bazelrc comes first" "$(grep -q '^bazel test --config=rbe-rust' "$work/log" && echo ok)"
rm -f "$work/user.bazelrc" "$rc"
run
check "without an address the tests run here" "$([ "$code" = 0 ] && ! grep -q '^bazel' "$work/log" && grep -q 'no grotz address' "$work/out" && echo ok)"

run -- --list
check "--list runs nothing" "$([ "$code" = 0 ] && [ ! -s "$work/log" ] && grep -q '^  simee simee-core$' "$work/out" && names_the_rest && echo ok)"
run -- --everything
check "an unknown argument is a usage error" "$([ "$code" = 2 ] && [ ! -s "$work/log" ] && echo ok)"
[ "$fails" -eq 0 ]
