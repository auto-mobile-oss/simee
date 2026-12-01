#!/usr/bin/env bash
# Tests for scripts/release-changelog.py, the CHANGELOG step of scripts/release.sh (#1333): the
# Unreleased heading is matched as a whole line, so an intro that mentions it in prose, even at
# the end of a line, is left alone. release.sh itself is never run.
#
#   scripts/test-release-changelog.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-release-changelog.XXXXXX")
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

cat >"$work/CHANGELOG.md" <<'MD'
# Changelog

Entries go under ## [Unreleased]
and move to a version at release.

## [Unreleased]

- A change.

## [0.2.0] - 2026-01-01

- Old.
MD
python3 "$here/release-changelog.py" 0.3.0 2026-12-01 "$work/CHANGELOG.md"
status=$?
check "a CHANGELOG whose intro mentions the heading succeeds" "$(is test "$status" -eq 0)"
expected="$work/expected.md"
cat >"$expected" <<'MD'
# Changelog

Entries go under ## [Unreleased]
and move to a version at release.

## [Unreleased]

## [0.3.0] - 2026-12-01

- A change.

## [0.2.0] - 2026-01-01

- Old.
MD
check "only the heading line is split, the intro is untouched" "$(is diff -u "$expected" "$work/CHANGELOG.md")"

printf '# Changelog\n\nSee `## [Unreleased]` below.\n' >"$work/none.md"
python3 "$here/release-changelog.py" 0.3.0 2026-12-01 "$work/none.md" 2>/dev/null
check "a mention with no heading line is refused" "$(is test "$?" -ne 0)"

if [ "$fails" -ne 0 ]; then
  echo "test-release-changelog: $fails failed"
  exit 1
fi
echo "test-release-changelog: all passed"
