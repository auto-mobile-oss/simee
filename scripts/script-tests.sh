#!/usr/bin/env bash
# Runs every scripts/**/test-*.sh, several at once, and names each failure (#4027).
#
#   scripts/script-tests.sh [--jobs N] [--root DIR] [--exceptions FILE] [--list]
#
# A new test-*.sh runs in CI and in scripts/check.sh with no line added anywhere. A test that
# can't run here goes in scripts/script-tests-exceptions.txt, one `path|where it runs instead|why`
# per line (`#` starts a comment). An entry with a missing field, or for a file that is gone, fails
# the run, so the list can't rot. Output: one line per test with its time, the log of each failure,
# exit 1 if any failed. A test with `# needs: TOOL` in its first lines is skipped, said so, where
# TOOL isn't installed (SCRIPT_TESTS_STRICT=1 runs it anyway). --jobs defaults to SCRIPT_TESTS_JOBS, else 4. --root, --exceptions and --slow are
# for scripts/test-script-tests.sh's fixture tree. --list prints what would run, in the order it starts.
# The tests in scripts/script-tests-slow.txt (one path per line, `#` starts a comment) start first,
# so the longest ones don't begin last and set the wall time (a path that is gone fails the run).
# SCRIPT_TESTS_SKIP (paths, space separated) leaves tests out of this run because another step of the
# same job runs them (scripts/ci/checks.sh's `scope` lane, #3309); a path that is no test fails the run.
set -uo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
exceptions=""
slow=""
jobs=${SCRIPT_TESTS_JOBS:-4}
list=0

# --one PATH OUTDIR: the worker, one test (run by xargs below).
if [ "${1:-}" = --one ]; then
  cd "${SCRIPT_TESTS_ROOT:?}" || exit 1
  t=$2
  out=$3/$(printf %s "$t" | tr '/' '_')
  start=$(date +%s)
  bash "$t" >"$out.log" 2>&1
  rc=$?
  echo "$rc $(($(date +%s) - start))" >"$out.rc"
  exit 0
fi

while [ $# -gt 0 ]; do
  case $1 in
    --jobs)
      jobs=${2:?--jobs needs a number}
      shift 2
      ;;
    --root)
      root=$(cd "${2:?--root needs a directory}" && pwd)
      shift 2
      ;;
    --exceptions)
      exceptions=${2:?--exceptions needs a file}
      shift 2
      ;;
    --slow)
      slow=${2:?--slow needs a file}
      shift 2
      ;;
    --list)
      list=1
      shift
      ;;
    -h | --help)
      sed -n '2,18p' "$0"
      exit 0
      ;;
    *)
      echo "usage: scripts/script-tests.sh [--jobs N] [--root DIR] [--exceptions FILE] [--slow FILE] [--list]" >&2
      exit 2
      ;;
  esac
done
case $jobs in
  '' | *[!0-9]* | 0)
    echo "script-tests: --jobs must be a positive number" >&2
    exit 2
    ;;
  *) ;;
esac
[ -n "$exceptions" ] || exceptions=$root/scripts/script-tests-exceptions.txt
[ -n "$slow" ] || slow=$root/scripts/script-tests-slow.txt
cd "$root" || exit 1

trim() {
  local s=$1
  s=${s#"${s%%[![:space:]]*}"}
  printf %s "${s%"${s##*[![:space:]]}"}"
}

# The exceptions: validate every line, then remember the paths.
skip=$'\n'
bad=0
n=0
if [ -f "$exceptions" ]; then
  while IFS= read -r line || [ -n "$line" ]; do
    n=$((n + 1))
    case $line in
      '' | '#'*) continue ;;
      *) ;;
    esac
    IFS='|' read -r path where why extra <<<"$line"
    path=$(trim "$path") where=$(trim "$where") why=$(trim "$why")
    if [ -z "$path" ] || [ -z "$where" ] || [ -z "$why" ] || [ -n "${extra:-}" ]; then
      echo "script-tests: $exceptions:$n: want 'path|where it runs instead|why' with all three set" >&2
      bad=1
    elif [ ! -f "$path" ]; then
      echo "script-tests: $exceptions:$n: $path doesn't exist; delete the entry" >&2
      bad=1
    else
      skip="$skip$path"$'\n'
    fi
  done <"$exceptions"
else
  echo "script-tests: $exceptions is missing" >&2
  bad=1
fi
[ "$bad" = 0 ] || exit 1

# Tests another step runs (SCRIPT_TESTS_SKIP), named in the output so the skip is seen.
for t in ${SCRIPT_TESTS_SKIP:-}; do
  if [ ! -f "$t" ]; then
    echo "script-tests: SCRIPT_TESTS_SKIP names $t, which doesn't exist" >&2
    exit 1
  fi
  skip="$skip$t"$'\n'
  [ "$list" = 1 ] || echo "skip         $t (run by another step of this job)"
done

# A test whose first lines say `# needs: TOOL...` is skipped, with a line saying so, on a host
# without one; SCRIPT_TESTS_STRICT=1 (CI) runs it anyway so a missing tool fails there.
tests=()
skipped=()
while IFS= read -r t; do
  case $skip in
    *$'\n'"$t"$'\n'*) continue ;;
    *) ;;
  esac
  if [ "${SCRIPT_TESTS_STRICT:-0}" != 1 ]; then
    miss=""
    while read -r -a wanted; do
      for tool in "${wanted[@]}"; do command -v "$tool" >/dev/null 2>&1 || miss="$miss $tool"; done
    done < <(sed -n '1,5s/^# needs: //p' "$t")
    if [ -n "$miss" ]; then
      skipped+=("$t (needs${miss})")
      continue
    fi
  fi
  tests+=("$t")
done < <(find scripts -type f -name 'test-*.sh' | LC_ALL=C sort)
# The slow tests first, in the file's order. An entry that names no file is an error, as in the exceptions.
if [ -f "$slow" ]; then
  first=()
  while IFS= read -r line || [ -n "$line" ]; do
    line=$(trim "${line%%#*}")
    [ -n "$line" ] || continue
    if [ ! -f "$line" ]; then
      echo "script-tests: $slow: $line doesn't exist; delete the entry" >&2
      exit 1
    fi
    for t in ${tests[@]+"${tests[@]}"}; do
      if [ "$t" = "$line" ]; then
        first+=("$t")
        break
      fi
    done
  done <"$slow"
  rest=()
  for t in ${tests[@]+"${tests[@]}"}; do
    case $'\n'"$(printf '%s\n' ${first[@]+"${first[@]}"})"$'\n' in
      *$'\n'"$t"$'\n'*) ;;
      *) rest+=("$t") ;;
    esac
  done
  tests=(${first[@]+"${first[@]}"} ${rest[@]+"${rest[@]}"})
fi
if [ "$list" = 1 ]; then
  printf '%s\n' ${tests[@]+"${tests[@]}"}
  exit 0
fi
for t in ${skipped[@]+"${skipped[@]}"}; do echo "skip         $t"; done
[ ${#tests[@]} -gt 0 ] || {
  echo "script-tests: no test-*.sh found under $root/scripts" >&2
  exit 1
}

work=$(mktemp -d "${TMPDIR:-/tmp}/script-tests.XXXXXX")
trap 'rm -rf "$work"' EXIT
total=$(date +%s)
self=$(cd "$(dirname "$0")" && pwd)/$(basename "$0")
printf '%s\n' "${tests[@]}" | SCRIPT_TESTS_ROOT=$root xargs -P "$jobs" -I{} bash "$self" --one {} "$work"

failed=()
for t in "${tests[@]}"; do
  f=$work/$(printf %s "$t" | tr '/' '_')
  if [ -f "$f.rc" ]; then read -r rc secs <"$f.rc"; else rc=1 secs=0; fi
  if [ "$rc" = 0 ]; then
    printf 'ok   %3ss  %s\n' "$secs" "$t"
  else
    printf 'FAIL %3ss  %s (exit %s)\n' "$secs" "$t" "$rc"
    failed+=("$t")
    # The lines that say what failed first (a long test's tail can leave them out, #4340), then
    # the end of its output.
    grep -E '^(FAIL|not ok)\b' "$f.log" 2>/dev/null | head -20 | sed 's/^/    ! /'
    sed 's/^/    | /' "$f.log" 2>/dev/null | tail -40
  fi
done
echo "script-tests: ${#tests[@]} tests, ${#failed[@]} failed, $(($(date +%s) - total)) s wall, $jobs at once"
[ ${#failed[@]} -eq 0 ] || {
  echo "script-tests: failed: ${failed[*]}" >&2
  exit 1
}
