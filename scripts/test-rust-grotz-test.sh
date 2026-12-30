#!/usr/bin/env bash
# needs: python3
# Tests for scripts/rust-grotz-test.sh with a fake bazel, cargo and waaagh: where the tests run, when they fall back to cargo, the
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
cp "$here/rust-grotz-test.sh" "$work/scripts/"
echo 'print("-p simee-core -p simee-whep-tests -p simee -p xtask")' >"$work/scripts/bazel-gen.py"
cat >"$work/bin/bazel" <<'STUB'
#!/bin/sh
echo "bazel $*" >>"$FAKE_LOG"
exit "${FAKE_BAZEL_EXIT:-0}"
STUB
cat >"$work/bin/cargo" <<'STUB'
#!/bin/sh
case $1 in
  metadata) echo '{"packages":[{"name":"simee-core"},{"name":"simee"},{"name":"simee-whep-tests"},{"name":"simee-emu-vmm"},{"name":"xtask"}]}' ;;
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
  env -u SIMEE_GROTZ -u WAAAGH_WAIT PATH="$work/bin:/usr/bin:/bin" HOME="$work/home" FAKE_LOG="$work/log" ${vars[@]+"${vars[@]}"} \
    bash "$work/scripts/rust-grotz-test.sh" "$@" >"$work/out" 2>"$work/err"
  code=$?
}
names_the_rest() { grep -q '3 of 5 packages' "$work/out" && grep -q '^  simee-emu-vmm simee-whep-tests xtask$' "$work/out"; }

echo 'build:rbe --remote_executor=grpcs://nowhere.invalid' >"$rc"
run
check "with an address the tests run on grotz, in a turn of one core" "$([ "$code" = 0 ] &&
  grep -q '^waaagh build run --wait 60m --cores-max 1 ' "$work/log" &&
  grep -q "^bazel --bazelrc=$rc test --config=rbe-rust .* //crates/... //apps/... -//crates/sim-whep-tests/...$" "$work/log" &&
  ! grep -q '^cargo' "$work/log" && grep -q 'PASSED on grotz' "$work/out" && echo ok)"
check "a green run names the packages it left out" "$(names_the_rest && echo ok)"

run FAKE_BAZEL_EXIT=3
check "a failed test fails the run and doesn't run again here" "$([ "$code" = 3 ] && ! grep -q '^cargo' "$work/log" &&
  grep -q 'FAILED on grotz' "$work/out" && names_the_rest && echo ok)"

for exit in 32 34 39; do
  run FAKE_BAZEL_EXIT=$exit
  check "when grotz fails (exit $exit) the same packages run here" "$([ "$code" = 0 ] &&
    grep -q '^cargo nextest run --locked -p simee-core -p simee --lib --bins --no-fail-fast ' "$work/log" &&
    grep -q "PASSED here with cargo .*exit code $exit" "$work/out" && names_the_rest && echo ok)"
done
run FAKE_BAZEL_EXIT=34 FAKE_CARGO_EXIT=100
check "a test that fails here fails the run" "$([ "$code" = 100 ] && grep -q 'FAILED here with cargo' "$work/out" && echo ok)"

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
