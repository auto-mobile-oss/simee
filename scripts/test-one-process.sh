#!/bin/bash
# Tests bazel/one_process.sh with a stand-in for a Rust test program.
#
#   scripts/test-one-process.sh
set -u
cd "$(dirname "$0")/.." || exit 1
work=$(mktemp -d "${TMPDIR:-/tmp}/test-one-process.XXXXXX")
trap 'rm -rf "$work"' EXIT

cat >"$work/program" <<'P'
#!/bin/bash
dir=$(dirname "$0")
if [[ ${1:-} == --list ]]; then
  [[ ! -e $dir/unlistable ]] || exit 101
  shift 3
  [[ ! -s $dir/tests ]] || if [[ ${1:-} == --skip ]]; then grep -vF "$2" "$dir/tests" | sed 's/$/: test/'; else sed 's/$/: test/' "$dir/tests"; fi
  exit 0
fi
if [[ ${1:-} != --exact ]]; then
  echo "as it is: $*"
  exit 3
fi
echo "$2 $$" >>"$dir/ran"
case $2 in
  *bad*) echo "test $2 ... FAILED"; echo "the reason"; exit 101 ;;
  *slow*) sleep 5; echo "test $2 ... ok" ;;
  *lazy*) echo "test $2 ... ignored, needs a device" ;;
  *) echo "test $2 ... ok" ;;
esac
P
chmod +x "$work/program"

failed=0
check() {
  if [[ $2 == ok ]]; then echo "ok   $1"; else
    echo "FAIL $1"
    cat "$work/out"
    failed=1
  fi
}
run() { # TESTS [ARGS]
  printf '%s' "$1" >"$work/tests"
  shift
  : >"$work/ran"
  TMPDIR="$work" bazel/one_process.sh "$work/program" "$@" >"$work/out" 2>&1
  code=$?
}
has() { grep -qF -- "$1" "$work/out"; }

run $'a::one\na::two\nb::lazy\n'
names=$(cut -d' ' -f1 "$work/ran" | sort | tr '\n' ' ')
processes=$(cut -d' ' -f2 "$work/ran" | sort -u | wc -l)
check "every test runs, each in its own process" "$([[ $code == 0 && $names == "a::one a::two b::lazy " && $processes -eq 3 ]] &&
  has "3 tests, each in its own process: passed" && echo ok)"
check "an ignored test is named as one" "$(has "test b::lazy ... ignored, needs a device" && echo ok)"

run $'a::one\na::bad\na::two\n'
check "one failed test fails the run, with its output, and the others still run" "$([[ $code == 1 && $(wc -l <"$work/ran") -eq 3 ]] &&
  has "the reason" && has "3 tests, each in its own process: FAILED" && echo ok)"

check "quick tests are not listed as slow" "$(! has "slowest" && echo ok)"
run $'a::one\na::slow\n'
check "a test of 5 s or more is named with its time" "$([[ $code == 0 ]] && has "slowest tests" && grep -qE '^[5-9] s a::slow$' "$work/out" &&
  ! grep -qE ' s a::one$' "$work/out" && echo ok)"

run $'a::one\na::two\n' --skip two
check "--skip leaves a test out" "$([[ $code == 0 && $(cut -d' ' -f1 "$work/ran") == a::one ]] && echo ok)"

run ''
check "a program without tests passes" "$([[ $code == 0 && ! -s $work/ran ]] && has "no tests" && echo ok)"

touch "$work/unlistable"
run $'a::one\n'
check "a program that can't list its tests fails" "$([[ $code != 0 && ! -s $work/ran ]] && echo ok)"
rm "$work/unlistable"

export SIMEE_ONE_PROCESS=0
run $'a::one\n' x
check "SIMEE_ONE_PROCESS=0 runs the program as it is, with its exit code" "$([[ $code == 3 ]] && has "as it is: x" && echo ok)"

check "nothing is left behind" "$(! ls -d "$work"/one-process.* >/dev/null 2>&1 && echo ok)"
exit "$failed"
