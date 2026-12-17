#!/usr/bin/env bash
# needs: jq
# Tests for scripts/ci/audit-issue.sh against a stub gh (jq is the real one): the body names the
# advisories, a clean result makes no issue, an open issue gets a comment (never a second issue),
# and none is opened twice or closed.
#
#   bash scripts/ci/test-audit-issue.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-audit-issue.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() {
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }

mkdir -p "$work/bin"
cat >"$work/bin/gh" <<'STUB'
#!/usr/bin/env bash
echo "$*" >>"$FAKE_LOG"
case "$*" in
  "issue list"*) cat "$FAKE_ISSUES" ;;
esac
STUB
chmod +x "$work/bin/gh"

run() { # result, then extra env assignments
  local result=$1
  shift
  : >"$work/log"
  env PATH="$work/bin:$PATH" FAKE_LOG="$work/log" FAKE_ISSUES="$work/issues.json" GH_TOKEN=x \
    GITHUB_REPOSITORY=o/r GITHUB_RUN_ID=7 GITHUB_SHA=abc123 AUDIT_RESULT="$result" \
    AUDIT_LOG=$'Cargo.lock: advisories (RUSTSEC-2026-0650)\n  RUSTSEC-2026-0650 serde_json 1.0.154' "$@" \
    bash "$here/audit-issue.sh" >"$work/out" 2>&1
}

echo '[]' >"$work/issues.json"
run advisories AUDIT_ISSUE_DRY_RUN=1
check "the body names the advisory and crate" "$(is grep -q 'RUSTSEC-2026-0650 serde_json 1.0.154' "$work/out")"
check "the body links the run" "$(is grep -q 'o/r/actions/runs/7' "$work/out")"
check "a dry run calls no gh" "$(is test ! -s "$work/log")"

run clean
check "a clean result makes no issue" "$(is test ! -s "$work/log")"

run advisories
check "no open issue: one is created" "$(is grep -q '^issue create .*--title RustSec advisories in the lockfiles' "$work/log")"

run not-checked
check "not checked says so" "$(is grep -q 'not-checked\|could not check' "$work/log")"

echo '[{"number":9,"title":"RustSec advisories in the lockfiles"},{"number":4,"title":"Other"}]' >"$work/issues.json"
run advisories
check "an open issue gets a comment" "$(is grep -q '^issue comment 9 ' "$work/log")"
check "and no second issue" "$(is test -z "$(grep '^issue create' "$work/log")")"
check "and is never closed" "$(is test -z "$(grep '^issue close' "$work/log")")"

[ "$fails" -eq 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
