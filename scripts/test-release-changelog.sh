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
# Name the fragments: with none named, release reads and deletes the working directory's changelog.d.
mkdir "$work/no-fragments"
python3 "$here/release-changelog.py" 0.3.0 2026-12-01 "$work/CHANGELOG.md" "$work/no-fragments"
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

printf '# Changelog\n\nSee "## [Unreleased]" below.\n' >"$work/none.md"
python3 "$here/release-changelog.py" 0.3.0 2026-12-01 "$work/none.md" "$work/no-fragments" 2>/dev/null
check "a mention with no heading line is refused" "$(is test "$?" -ne 0)"

# Fragments (#1767): changelog.d/*.md join the Unreleased entries by kind, in number order, and go.
mkdir "$work/frag"
cat >"$work/frag/12-later.md" <<'MD'
---
kind: fixed
---
A fix
that wraps.
MD
cat >"$work/frag/3-first.md" <<'MD'
---
kind: added
---
Added first.
MD
cat >"$work/frag/20-second.md" <<'MD'
---
kind: added
---
Added second.
MD
echo "A readme, not a fragment." >"$work/frag/README.md"
cat >"$work/frag.md" <<'MD'
# Changelog

## [Unreleased]

### Added

- Hand-written.

### Changed

- Changed by hand.

## [0.2.0] - 2026-01-01

- Old.
MD
python3 "$here/release-changelog.py" 0.3.0 2026-12-01 "$work/frag.md" "$work/frag" 2>/dev/null
check "a release with fragments succeeds" "$(is test "$?" -eq 0)"
cat >"$expected" <<'MD'
# Changelog

## [Unreleased]

## [0.3.0] - 2026-12-01

### Added

- Hand-written.
- Added first.
- Added second.

### Changed

- Changed by hand.

### Fixed

- A fix
  that wraps.

## [0.2.0] - 2026-01-01

- Old.
MD
check "fragments land under their kind, in number order, after the hand-written entries" "$(is diff -u "$expected" "$work/frag.md")"
check "the fragments are deleted and the README stays" "$(is test "$(ls "$work/frag")" = README.md)"

printf '# Changelog\n\n## [Unreleased]\n\n## [0.2.0] - 2026-01-01\n' >"$work/empty.md"
mkdir "$work/frag2"
printf -- '---\nkind: changed\n---\nOnly a fragment.\n' >"$work/frag2/7-only.md"
python3 "$here/release-changelog.py" 0.3.0 2026-12-01 "$work/empty.md" "$work/frag2" 2>/dev/null
check "fragments alone create their section" "$(is grep -qx '### Changed' "$work/empty.md")"

lint() { python3 "$here/release-changelog.py" check "$1" 2>/dev/null; }
bad() { # description, file name, contents
  rm -rf "$work/bad"
  mkdir "$work/bad"
  printf '%b' "$3" >"$work/bad/$2"
  check "check refuses $1" "$(is test "$(
    lint "$work/bad"
    echo $?
  )" -ne 0)"
}
bad "a name without a number" "slug.md" '---\nkind: added\n---\nx\n'
bad "an uppercase slug" "1-Slug.md" '---\nkind: added\n---\nx\n'
bad "an unknown kind" "1-a.md" '---\nkind: new\n---\nx\n'
bad "no front matter" "1-a.md" 'x\n'
bad "an empty entry" "1-a.md" '---\nkind: added\n---\n\n'
bad "an entry that starts with a bullet" "1-a.md" '---\nkind: added\n---\n- x\n'
bad "an extra front matter field" "1-a.md" '---\nkind: added\nfoo: 1\n---\nx\n'
check "check accepts the fragments in the tree" "$(is lint "$here/../changelog.d")"

# Release notes: whole when they fit, else the first sentence of each entry, never over the limit.
# shellcheck disable=SC2016 # The backticks are Markdown.
{
  printf '# Changelog\n\n## [Unreleased]\n\n## [0.3.0] - 2026-12-01\n\n### Added\n\n'
  printf -- '- A `tap. Twice` option (e.g. for tests). %s (#12).\n  - A detail.\n' "$(printf 'More about it. %.0s' {1..20})"
  printf -- '- One sentence only (#13)\n\n### Fixed\n\n- It works. Before, it did not.\n\n## [0.2.0] - 2026-01-01\n\n- Old.\n'
} >"$work/notes.md"
notes() { python3 "$here/release-changelog.py" notes "$1" "$2" "$work/notes.md"; }
whole=$(notes 0.3.0 5000)
check "notes that fit are the whole section" "$(is test "$whole" = "$(sed -n '/^### Added/,/^- It works/p' "$work/notes.md")")"
check "notes of a version with no section are empty" "$(is test -z "$(notes 9.9.9 5000)")"
short=$(notes 0.3.0 300)
# shellcheck disable=SC2016
want='This list is shortened. [CHANGELOG.md](https://github.com/auto-mobile-oss/simee/blob/v0.3.0/CHANGELOG.md) has every change in full.

### Added

- A `tap. Twice` option (e.g. for tests) (#12).
- One sentence only (#13)

### Fixed

- It works.'
check "longer notes keep each entry's first sentence and its issue" "$(is test "$short" = "$want")"
short=$(notes 0.3.0 230)
check "notes that still don't fit lose their last entries, and a heading with none" "$(is test "$short" = "${want%%$'\n\n'### Fixed*}")"
printf '## [0.4.0]\n\n### Fixed\n\n- One long sentence %s (#14)\n- The last one (#15)\n' "$(printf 'and more %.0s' {1..90})" >"$work/notes.md"
short=$(notes 0.4.0 600)
check "a long sentence is cut short, keeps its issue and leaves room for the next entry" \
  "$(is grep -qzE 'and( more)?… \(#14\)'$'\n''- The last one \(#15\)' <<<"$short")"
check "shortened notes stay within the limit" "$(is test "${#short}" -le 600)"

# The pending list merges by union (#1767); the tables' file and the CHANGELOG must not.
attr() { git -C "$here/.." check-attr merge -- "$1" | sed 's/.*: //'; }
check "docs/benchmarks-pending.md merges by union" "$(is test "$(attr docs/benchmarks-pending.md)" = union)"
check "docs/benchmarks.md and CHANGELOG.md do not" "$(is test "$(attr docs/benchmarks.md)$(attr CHANGELOG.md)" = unspecifiedunspecified)"

if [ "$fails" -ne 0 ]; then
  echo "test-release-changelog: $fails failed"
  exit 1
fi
echo "test-release-changelog: all passed"
