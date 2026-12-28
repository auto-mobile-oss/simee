#!/usr/bin/env bash
# Tests for host-test.sh over a fake simee: no runtime, no Bazel, no build.
#
#   scripts/bench/test-host-test.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-host-test.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, command...
  local what=$1
  shift
  if "$@"; then echo "ok   $what"; else
    echo "FAIL $what"
    fails=$((fails + 1))
  fi
}
has() { grep -qF -- "$1" <<<"$out"; }

mkdir -p "$work/bin" "$work/project"
printf '#!/bin/sh\n' >"$work/bin/bazelisk"
# Answers as the module's name says; counts its calls.
cat >"$work/bin/simee" <<'S'
#!/usr/bin/env bash
while [ $# -gt 0 ]; do
  case $1 in
    --module) module=$2 ;;
    --backend) backend=$2 ;;
    *) ;;
  esac
  shift
done
echo "$module $backend" >>"$FAKE_CALLS"
ok=5 passed=true status=passed used=$backend
case $module-$backend in
  :uneven-stock) ok=4 ;;
  :red-native) passed=false status=failed ;;
  :fallback-native) used=stock ;;
  :flaky-stock) [ "$(grep -c "^:flaky stock" "$FAKE_CALLS")" -gt 1 ] && ok=3 ;;
  *) ;;
esac
echo "{\"status\":\"$status\",\"passed\":$passed,\"summary\":\"s\",\"ok\":$ok,\"duration_ms\":1500,\"backend_used\":\"$used\"}"
S
chmod +x "$work/bin/bazelisk" "$work/bin/simee"
export FAKE_CALLS="$work/calls"
bench() {
  : >"$FAKE_CALLS"
  out=$(PATH="$work/bin:$PATH" "$here/host-test.sh" --simee "$work/bin/simee" --project "$work/project" --out "$work/out" --no-quiet-gate "$@" 2>&1)
  code=$?
}

case $(uname -s)-$(uname -m) in
  Linux-x86_64 | Darwin-arm64) ;;
  *)
    bench --quick
    check "another host is skipped" [ "$code" = 3 ]
    exit "$fails"
    ;;
esac
bench --rounds 2 --runs 2 --modules ":good@1 :good@2 :uneven@1 :red@1 :fallback@1"
check "a run with modules that compare ends well" [ "$code" = 0 ]
check "the tests' time is the answer's" has "host-art :good, 1 process: tests, s=1.500"
check "each count of processes has its own rows" has "bazel :good, 2 processes: command, s="
check "one untimed run and four timed ones per backend and row" [ "$(grep -c '^:good stock' "$FAKE_CALLS")" = 10 ]
check "different passes aren't compared" has ":uneven@1 is left out: 5 tests pass on host ART and 4 on the JVM"
check "a red module is left out" has ":red@1 is left out: failed s"
check "a fallback isn't timed as host ART" has ":fallback@1 is left out: stock answered"
bench --rounds 1 --runs 2 --modules ":flaky@1"
check "a later run with other passes is a failed sample" has "bazel :flaky, 1 process: command, s=failed"
bench --quick --modules ":red@1"
check "nothing to compare is an error" [ "$code" = 2 ]
bench --modules "protocol"
check "a module without its processes is refused" has "expected :MODULE@JOBS"
[ "$fails" = 0 ] || {
  echo "$out"
  exit 1
}
