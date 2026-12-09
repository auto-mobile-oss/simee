#!/usr/bin/env bash
# Tests for scripts/sccache-env.sh (#2595): what it sets, what it leaves alone, `run`, and the
# refusal without sccache. A fake `sccache` on PATH; no build runs.
#
#   scripts/test-sccache-env.sh
# shellcheck disable=SC2016 # the fixture commands expand their variables in the child shell
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tool=$here/sccache-env.sh
work=$(mktemp -d "${TMPDIR:-/tmp}/test-sccache-env.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then
    echo "ok   $1"
  else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }

mkdir -p "$work/bin" "$work/empty"
printf '#!/bin/sh\necho "fake sccache $*"\n' >"$work/bin/sccache"
chmod +x "$work/bin/sccache"
unset RUSTC_WRAPPER SCCACHE_DIR SCCACHE_BASEDIRS CARGO_INCREMENTAL XDG_CACHE_HOME
export HOME=$work/home SIMEE_SCCACHE_ROOT="$work/my tree"
base_path=$PATH
PATH=$work/bin:$base_path

out=$(SIMEE_SCCACHE_OS=Darwin "$tool")
check "macOS: wrapper set" "$(is grep -qx 'export RUSTC_WRAPPER=sccache' <<<"$out")"
check "macOS: cache under Library/Caches" "$(is grep -q "SCCACHE_DIR=$work/home/Library/Caches/simee-sccache" <<<"$out")"
check "basedirs is the checkout root, quoted" "$(is grep -qF "SCCACHE_BASEDIRS=$(printf %q "$work/my tree")" <<<"$out")"
check "incremental left alone without --lane" "$(is test "$(grep -c CARGO_INCREMENTAL <<<"$out")" -eq 0)"

out=$(SIMEE_SCCACHE_OS=Linux XDG_CACHE_HOME=$work/xdg "$tool" --lane)
check "Linux: cache under XDG_CACHE_HOME" "$(is grep -q "SCCACHE_DIR=$work/xdg/simee-sccache" <<<"$out")"
check "--lane turns incremental off" "$(is grep -qx 'export CARGO_INCREMENTAL=0' <<<"$out")"

out=$(RUSTC_WRAPPER=/opt/sccache SCCACHE_DIR=/c CARGO_INCREMENTAL=1 "$tool" --lane)
check "a set wrapper is kept" "$(is grep -qx 'export RUSTC_WRAPPER=/opt/sccache' <<<"$out")"
check "a set cache dir is kept" "$(is grep -qx 'export SCCACHE_DIR=/c' <<<"$out")"
check "a set CARGO_INCREMENTAL is kept" "$(is grep -qx 'export CARGO_INCREMENTAL=1' <<<"$out")"

eval "$(SIMEE_SCCACHE_OS=Darwin "$tool" --lane)"
check "the output evals" "$(is test "${RUSTC_WRAPPER:-}:${CARGO_INCREMENTAL:-}:${SCCACHE_BASEDIRS:-}" = "sccache:0:$work/my tree")"
unset RUSTC_WRAPPER SCCACHE_DIR SCCACHE_BASEDIRS CARGO_INCREMENTAL

out=$("$tool" --lane run -- sh -c 'echo "$RUSTC_WRAPPER $CARGO_INCREMENTAL $1"' _ arg)
check "run passes the variables and arguments" "$(is test "$out" = "sccache 0 arg")"
"$tool" run -- sh -c 'exit 7'
check "run keeps the command's status" "$(is test $? -eq 7)"
"$tool" run -- >/dev/null 2>&1
check "run with no command is a usage error" "$(is test $? -eq 2)"
out=$("$tool" status)
check "status asks the server" "$(is test "$out" = "fake sccache --show-stats")"

PATH=$work/empty:/usr/bin:/bin
out=$("$tool" 2>"$work/err")
rc=$?
check "no sccache: exit 1, nothing to eval" "$(is test "$rc:$out" = "1:")"
check "no sccache: says how to install" "$(is grep -q 'brew install sccache' "$work/err")"
PATH=$work/bin:$base_path

"$tool" --bogus 2>/dev/null
check "an unknown flag is a usage error" "$(is test $? -eq 2)"

[ "$fails" -eq 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
