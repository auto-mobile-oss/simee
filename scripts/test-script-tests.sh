#!/usr/bin/env bash
# scripts/script-tests.sh on a fixture tree (#4027): it runs every test-*.sh with none named, a
# failing new one fails the run and is named, an exceptions entry is skipped, and an entry with no
# reason, a missing field or no file fails. Also: every real exceptions entry is valid.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
runner=$here/script-tests.sh
# CI sets it for the real run; these cases choose it themselves.
unset SCRIPT_TESTS_STRICT SCRIPT_TESTS_SKIP
work=$(mktemp -d "${TMPDIR:-/tmp}/test-script-tests.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() {
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { "$@" >/dev/null 2>&1 && echo ok; }

mkdir -p "$work/scripts/sub"
printf 'exit 0\n' >"$work/scripts/test-a.sh"
printf 'exit 0\n' >"$work/scripts/sub/test-b.sh"
printf 'exit 1\n' >"$work/scripts/test-excepted.sh"
printf '# needs: no-such-tool-4027\nexit 1\n' >"$work/scripts/test-needs.sh"
printf '# comment\n\nscripts/test-excepted.sh|elsewhere.yml|needs a hypervisor\n' >"$work/ex.txt"
run() { bash "$runner" --root "$work" --exceptions "${EX:-$work/ex.txt}" --jobs 2 2>&1; }

out=$(run)
rc=$?
check "a tree of passing tests exits 0" "$([ "$rc" = 0 ] && echo ok)"
check "...naming each test it ran (also in a subdirectory)" "$(grep -q 'test-a.sh' <<<"$out" && grep -q 'sub/test-b.sh' <<<"$out" && echo ok)"
check "...skipping the excepted one" "$(grep -q 'test-excepted' <<<"$out" || echo ok)"
check "...skipping a test whose tool is missing, and saying so" "$(grep -q 'skip .*test-needs.sh (needs no-such-tool-4027)' <<<"$out" && echo ok)"
check "...printing its time" "$(grep -Eq 'ok +[0-9]+s +scripts/test-a.sh' <<<"$out" && echo ok)"
out=$(SCRIPT_TESTS_STRICT=1 run)
check "SCRIPT_TESTS_STRICT=1 runs it anyway (and it fails)" "$(grep -q 'FAIL .*test-needs.sh' <<<"$out" && echo ok)"

# A new test that fails, with no other file changed, fails the run and is named.
printf 'echo broken on purpose\nexit 1\n' >"$work/scripts/test-new.sh"
out=$(run)
rc=$?
check "a new failing test-*.sh exits 1" "$([ "$rc" = 1 ] && echo ok)"
check "...names it and shows its output" "$(grep -q 'FAIL .*test-new.sh' <<<"$out" && grep -q 'broken on purpose' <<<"$out" && echo ok)"
check "...and still ran the others" "$(grep -q 'ok .*test-a.sh' <<<"$out" && echo ok)"
rm "$work/scripts/test-new.sh"

# The exceptions file is checked.
bad() { # description, line
  printf '%s\n' "$2" >"$work/bad.txt"
  out=$(EX=$work/bad.txt run)
  rc=$?
  check "$1 fails" "$([ "$rc" = 1 ] && grep -q 'bad.txt:1' <<<"$out" && echo ok)"
}
bad "an entry with no reason" "scripts/test-excepted.sh|elsewhere.yml|"
bad "an entry with a blank reason" "scripts/test-excepted.sh|elsewhere.yml|   "
bad "an entry with no place" "scripts/test-excepted.sh||why"
bad "an entry with one field" "scripts/test-excepted.sh"
bad "an entry for a file that is gone" "scripts/test-gone.sh|elsewhere.yml|why"
out=$(EX=$work/missing.txt run)
check "a missing exceptions file fails" "$([ $? = 1 ] && echo ok)"
out=$(bash "$runner" --jobs 0 2>&1)
check "--jobs 0 is a usage error (2)" "$([ $? = 2 ] && echo ok)"

# The slow list: its tests start first, in its order, the rest after; an entry for a missing file fails.
printf '# slow\nscripts/test-a.sh # a comment\n' >"$work/slow.txt"
order=$(bash "$runner" --root "$work" --exceptions "$work/ex.txt" --slow "$work/slow.txt" --list | head -1)
check "a slow test starts first" "$([ "$order" = scripts/test-a.sh ] && echo ok)"
order=$(bash "$runner" --root "$work" --exceptions "$work/ex.txt" --slow "$work/none.txt" --list | head -1)
check "without a slow list the order is by name" "$([ "$order" = scripts/sub/test-b.sh ] && echo ok)"
order=$(bash "$runner" --root "$work" --exceptions "$work/ex.txt" --slow "$work/slow.txt" --list | wc -l)
check "the slow list adds and drops no test" "$([ "$order" = 2 ] && echo ok)"
printf 'scripts/gone.sh\n' >"$work/slow-gone.txt"
out=$(bash "$runner" --root "$work" --exceptions "$work/ex.txt" --slow "$work/slow-gone.txt" --list 2>&1)
check "a slow entry for a missing file fails and says so" "$([ $? = 1 ] && grep -q 'scripts/gone.sh' <<<"$out" && echo ok)"

# SCRIPT_TESTS_SKIP: the named test is left out and said so; a name that is no file fails.
out=$(SCRIPT_TESTS_SKIP=scripts/test-a.sh run)
check "SCRIPT_TESTS_SKIP leaves a test out and says so" "$(grep -q 'skip .*scripts/test-a.sh' <<<"$out" && ! grep -q 'ok .*test-a.sh' <<<"$out" && grep -q 'ok .*sub_test-b\|ok .*test-b.sh' <<<"$out" && echo ok)"
out=$(SCRIPT_TESTS_SKIP=scripts/gone.sh run)
check "SCRIPT_TESTS_SKIP naming no file fails" "$([ $? = 1 ] && grep -q 'scripts/gone.sh' <<<"$out" && echo ok)"
out=$(SCRIPT_TESTS_SKIP=scripts/test-a.sh bash "$runner" --root "$work" --exceptions "$work/ex.txt" --list)
check "--list leaves a skipped test out" "$(! grep -q test-a.sh <<<"$out" && grep -q test-b.sh <<<"$out" && echo ok)"

# The real list: valid, and every entry's test exists, so --list on this tree succeeds.
check "this tree's exceptions are valid" "$(is bash "$runner" --list)"
listed=$(bash "$runner" --list)
check "--list names a real test and no excepted one" "$(grep -q 'scripts/test-ci-scope.sh' <<<"$listed" && ! grep -q 'test-x86-boot-stage' <<<"$listed" && echo ok)"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
