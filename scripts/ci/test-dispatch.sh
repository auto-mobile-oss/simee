#!/usr/bin/env bash
# needs: git, jq
# Tests for scripts/ci/dispatch.sh and scripts/ci/main-range.sh against a stub gh:
#
#   bash scripts/ci/test-dispatch.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-dispatch.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, "ok" or anything else
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
has() { if [[ $1 == *"$2"* ]]; then echo ok; else echo "no: $2"; fi; }

bin="$work/bin"
mkdir -p "$bin"
cat >"$bin/gh" <<'STUB'
#!/usr/bin/env bash
echo "$*" >>"$FAKE_LOG"
case "$*" in
  *"/actions/workflows/ci.yml/runs?"*) cat "$FAKE_RUNS" ;;
  *"/compare/"*) cat "$FAKE_COMPARE" ;;
esac
STUB
chmod +x "$bin/gh"
export PATH="$bin:$PATH" FAKE_LOG="$work/log" GH_REPO=o/r
: >"$FAKE_LOG"

# --- dispatch.sh
out=$(bash "$here/dispatch.sh" ci linux abc 2>&1)
check "dispatches the event type, jobs and ref" "$(has "$(cat "$FAKE_LOG")" 'event_type=ci -f client_payload[jobs]=linux -f client_payload[ref]=abc')"
check "says what it dispatched" "$(has "$out" 'dispatched ci jobs=linux ref=abc on o/r')"
bash "$here/dispatch.sh" ci linux >/dev/null 2>&1
check "the ref defaults to main" "$(has "$(tail -n 1 "$FAKE_LOG")" 'client_payload[ref]=main')"
git init -q "$work/repo" && git -C "$work/repo" -c user.name=t -c user.email=t@t commit -q --allow-empty -m one
full=$(git -C "$work/repo" rev-parse HEAD)
(cd "$work/repo" && bash "$here/dispatch.sh" windows from-source "${full:0:9}" >/dev/null 2>&1)
check "a local short SHA is expanded" "$(has "$(tail -n 1 "$FAKE_LOG")" "client_payload[ref]=$full")"
: >"$FAKE_LOG"
bash "$here/dispatch.sh" nope linux >/dev/null 2>&1
check "an unknown workflow exits 2" "$([ $? = 2 ] && echo ok)"
bash "$here/dispatch.sh" ci "linux, lint" >/dev/null 2>&1
check "jobs with a space exit 2" "$([ $? = 2 ] && echo ok)"
bash "$here/dispatch.sh" ci >/dev/null 2>&1
check "too few arguments exit 2" "$([ $? = 2 ] && echo ok)"
check "a refused call sends nothing" "$([ ! -s "$FAKE_LOG" ] && echo ok)"

# --- main-range.sh
export GITHUB_REPOSITORY=o/r GITHUB_RUN_ID=50 GITHUB_SHA=ccccccccccccccccccccccccccccccccccccccc1
cat >"$work/runs.json" <<'J'
{"workflow_runs":[
 {"id":49,"head_sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb2","conclusion":"failure","html_url":"https://x/runs/49"},
 {"id":48,"head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa3","conclusion":"success","html_url":"https://x/runs/48"},
 {"id":51,"head_sha":"dddddddddddddddddddddddddddddddddddddd4","conclusion":"success","html_url":"https://x/runs/51"}]}
J
cat >"$work/compare.json" <<'J'
{"total_commits":2,"commits":[
 {"sha":"1111111111111111111111111111111111111111","commit":{"message":"ci: one thing (#12)\n\nbody"}},
 {"sha":"2222222222222222222222222222222222222222","commit":{"message":"docs: another (#13)"}}]}
J
export FAKE_RUNS=$work/runs.json FAKE_COMPARE=$work/compare.json
export NEEDS_JSON='{"plan":{"result":"success"},"linux":{"result":"failure"},"lint-test":{"result":"skipped"}}'
sum=$(GITHUB_STEP_SUMMARY=$work/sum bash "$here/main-range.sh" && cat "$work/sum")
check "names the previous verdict" "$(has "$sum" 'Previous finished main run: **failure**')"
check "uses the latest earlier run, not a later one" "$(has "$sum" 'bbbbbbbb')"
check "lists each merge with its pull request" "$(has "$sum" '([#12](https://github.com/o/r/pull/12))')"
check "counts the commits" "$(has "$sum" 'covers 2 commit(s)')"
check "names the failed job in the bisect command" "$(has "$sum" 'scripts/ci/dispatch.sh ci linux <sha>')"
check "bisects from the previous run's commit" "$(has "$sum" 'dispatch.sh ci linux bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb2')"
: >"$work/runs.json"
echo '{}' >"$work/runs.json"
sum=$(
  NEEDS_JSON='{}' GITHUB_STEP_SUMMARY=$work/sum2 bash "$here/main-range.sh"
  echo "exit $?"
  cat "$work/sum2"
)
check "no earlier run: says the range is unknown and exits 0" "$(has "$sum" 'exit 0')$(has "$sum" 'range is unknown' | sed 's/^ok$//')"
check "a green run keeps a placeholder job" "$(has "$sum" 'dispatch.sh ci <job> <sha>')"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
