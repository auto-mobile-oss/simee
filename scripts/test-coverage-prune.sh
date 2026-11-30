#!/usr/bin/env bash
# Tests for scripts/coverage-prune.sh with a stub llvm-profdata, no toolchain needed: a profile the
# stub can't read is dropped and named, readable ones are kept, the summary gets a warning only
# when something was dropped, and a missing llvm-profdata or directory is refused (status 2).
#
#   scripts/test-coverage-prune.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-coverage-prune.XXXXXX")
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

# The stub reads a profile whose first line is "good" and refuses anything else, as
# `llvm-profdata show` refuses a truncated header.
stub="$work/llvm-profdata"
cat >"$stub" <<'EOF'
#!/usr/bin/env bash
[ "$1" = show ] && [ "$(head -n 1 "$2")" = good ]
EOF
chmod +x "$stub"

profiles="$work/profiles"
mkdir -p "$profiles"
echo good >"$profiles/simee-100-1_0.profraw"
echo good >"$profiles/simee-101-2_0.profraw"
printf 'trunc' >"$profiles/simee-102-3_1.profraw"
echo other >"$profiles/notes.txt"
summary="$work/summary.md"
out=$(GITHUB_STEP_SUMMARY="$summary" "$here/coverage-prune.sh" "$profiles" "$stub" 2>&1)
status=$?
check "a run with one unreadable profile succeeds" "$(is test "$status" -eq 0)"
check "the unreadable profile is removed" "$(is test ! -e "$profiles/simee-102-3_1.profraw")"
check "readable profiles are kept" "$(is test -e "$profiles/simee-100-1_0.profraw" -a -e "$profiles/simee-101-2_0.profraw")"
check "other files are left alone" "$(is test -e "$profiles/notes.txt")"
check "the dropped file is named with its size" "$(is grep -q "dropping unreadable profile .*simee-102-3_1.profraw (5 bytes, " <<<"$out")"
check "the dropped file's write time and first bytes are named" "$(is grep -Eq "simee-102-3_1.profraw \\(5 bytes, written [0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:]{8}Z, starts 74 72 75 6e 63\\)" <<<"$out")"
check "the count is printed" "$(is grep -q "kept 2 of 3 profile(s)" <<<"$out")"
check "a warning annotation is printed" "$(is grep -q "^::warning::dropped 1 unreadable .profraw file(s) of 3" <<<"$out")"
check "the summary says what was dropped" "$(is grep -q "Coverage: dropped 1 unreadable" "$summary")"

clean="$work/clean"
mkdir -p "$clean"
echo good >"$clean/simee-200-1_0.profraw"
rm -f "$summary"
out=$(GITHUB_STEP_SUMMARY="$summary" "$here/coverage-prune.sh" "$clean" "$stub" 2>&1)
check "a clean run succeeds and keeps everything" "$(is test $? -eq 0 -a -e "$clean/simee-200-1_0.profraw")"
check "a clean run writes no summary or warning" "$(is test ! -e "$summary" -a -z "$(grep '::warning::' <<<"$out")")"

empty="$work/empty"
mkdir -p "$empty"
out=$("$here/coverage-prune.sh" "$empty" "$stub" 2>&1)
check "an empty directory is fine" "$(is grep -q "kept 0 of 0" <<<"$out")"

"$here/coverage-prune.sh" "$clean" "$work/missing-llvm-profdata" >/dev/null 2>&1
check "a missing llvm-profdata is refused with status 2" "$(is test $? -eq 2)"
"$here/coverage-prune.sh" "$work/nowhere" "$stub" >/dev/null 2>&1
check "a missing directory is refused with status 2" "$(is test $? -eq 2)"

if [ "$fails" -gt 0 ]; then
  echo "test-coverage-prune: $fails failed"
  exit 1
fi
echo "test-coverage-prune: all passed"
