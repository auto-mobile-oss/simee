#!/usr/bin/env bash
# needs: jq
# Tests for scripts/ci/main-red-issue.sh against a stub gh (jq is the real one):
#
#   bash scripts/ci/test-main-red-issue.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-main-red.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() {
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }

bin="$work/bin"
mkdir -p "$bin"
cat >"$bin/gh" <<'STUB'
#!/usr/bin/env bash
echo "$*" >>"$FAKE_LOG"
case "$*" in
  "api --paginate "*"/jobs?"*) cat "$FAKE_JOBS" ;;
  "api --allow-escape-sequences "*"/jobs/"*"/logs"*) [ -n "${FAKE_OLD_GH:-}" ] && exit 1; cat "$FAKE_JOBLOG" ;;
  "api "*"/jobs/"*"/logs"*) if [ -n "${FAKE_NEW_GH:-}" ]; then echo "refusing to print escapes" >&2; exit 1; fi; cat "$FAKE_JOBLOG" ;;
  "api "*"/workflows/"*"/runs?"*) cat "$FAKE_RUNS" ;;
  "api "*"/compare/"*) cat "$FAKE_COMPARE" ;;
  "api "*"/actions/runs/"*) cat "$FAKE_RUN" ;;
  "issue list"*) cat "$FAKE_ISSUES" ;;
  "issue view"*) cat "$FAKE_VIEW" ;;
  "issue create"*) if [ -n "${FAKE_LABEL_FAIL:-}" ] && [[ $* == *--label* ]]; then exit 1; fi ;;
esac
STUB
chmod +x "$bin/gh"

run_of() { # conclusion event branch repo
  cat <<J
{"name":"Website","workflow_id":99,"head_sha":"dddddddd44444444","html_url":"https://github.com/o/r/actions/runs/42",
 "conclusion":"$1","event":"$2","head_branch":"$3","head_repository":{"full_name":"$4"}}
J
}
run_of failure push main o/r >"$work/run.json"
cat >"$work/jobs.json" <<'J'
{"jobs":[{"id":1,"name":"fmt","conclusion":"success","steps":[]},
 {"id":2,"name":"build","conclusion":"failure","steps":[
  {"number":1,"name":"Set up job","conclusion":"success"},
  {"number":9,"name":"Site tests","conclusion":"failure"},
  {"number":5,"name":"Test the crates","conclusion":"failure"}]}]}
J
esc=$'\x1b'
cat >"$work/log-libtest.txt" <<L
2026-12-13T01:00:00.1Z test other::passes ... ok
2026-12-13T01:00:01.2Z ${esc}[31mtest tooltip::table_one ... FAILED${esc}[0m
2026-12-13T01:00:02.3Z test tooltip::later ... FAILED
L
cat >"$work/log-nextest.txt" <<L
2026-12-13T01:00:00.1Z         PASS [   0.010s] simee tests::fine
2026-12-13T01:00:01.2Z         FAIL [   0.123s] simee-desktop take_fonts::sidebar_hash
L
cat >"$work/log-retry.txt" <<L
2026-12-13T01:00:00.1Z TRY 1 FAIL [   0.100s] simee flaky::retried
2026-12-13T01:00:01.2Z         FAIL [   0.120s] simee real::final_failure
L
echo 'cargo: error: could not compile' >"$work/log-none.txt"
cat >"$work/runs.json" <<'J'
{"workflow_runs":[
 {"id":41,"event":"push","conclusion":"cancelled","head_sha":"c1","html_url":"u41"},
 {"id":40,"event":"push","conclusion":"cancelled","head_sha":"c0","html_url":"u40"},
 {"id":39,"event":"push","conclusion":"success","head_sha":"aaaaaaaa11111111","html_url":"https://github.com/o/r/actions/runs/39"},
 {"id":38,"event":"push","conclusion":"failure","head_sha":"older","html_url":"u38"},
 {"id":50,"event":"push","conclusion":"failure","head_sha":"newer","html_url":"u50"}]}
J
cat >"$work/compare.json" <<'J'
{"total_commits":3,"commits":[{"sha":"bbbbbbbb22222222","commit":{"message":"site: first (#101)\n\nbody"}},
 {"sha":"cccccccc33333333","commit":{"message":"desktop: second (#102)"}},{"sha":"eeeeeeee55555555","commit":{"message":"third (#103)"}}]}
J
echo '[]' >"$work/issues-none.json"
echo '[{"number":7,"title":"Main is red: Website"},{"number":3,"title":"Main is red: Windows"}]' >"$work/issues-open.json"
printf '{"body":"opened\\n<!-- main-red-first-failing: test tooltip::table_one -->","comments":[]}' >"$work/view-same.json"
printf '{"body":"opened\\n<!-- main-red-first-failing: test tooltip::table_one -->","comments":[{"body":"again\\n<!-- main-red-first-failing: test other::second -->"}]}' >"$work/view-moved.json"

run() { # extra env...: runs the script, output in $out, gh calls in $work/log
  : >"$work/log"
  out=$(env PATH="$bin:$PATH" FAKE_LOG="$work/log" FAKE_RUN="$work/run.json" FAKE_JOBS="$work/jobs.json" \
    FAKE_JOBLOG="$work/log-libtest.txt" FAKE_RUNS="$work/runs.json" FAKE_COMPARE="$work/compare.json" \
    FAKE_ISSUES="$work/issues-none.json" FAKE_VIEW="$work/view-same.json" GH_TOKEN=x \
    GITHUB_REPOSITORY=o/r MAIN_RED_RUN_ID=42 "$@" bash "$here/main-red-issue.sh" 2>&1)
}
no_issue_calls() { is test -z "$(grep -E '^issue (create|comment|close)' "$work/log")"; }

run MAIN_RED_DRY_RUN=1
check "titles the issue by workflow" "$(is grep -qxF 'Main is red: Website' <<<"$out")"
# shellcheck disable=SC2016 # backticks matched literally
check "names the first failing test and step" "$(is grep -qF 'First failing: test `tooltip::table_one` (of step `Test the crates` of job `build`)' <<<"$out")"
check "strips escapes and timestamps from the test name" "$(is grep -q 'main-red-first-failing: test tooltip::table_one -->' <<<"$out")"
check "links the run" "$(is grep -qF 'https://github.com/o/r/actions/runs/42' <<<"$out")"
check "a dry run calls no issue endpoint" "$(is test -z "$(grep '^issue' "$work/log")")"
check "red after green with cancelled runs between: lists the range" "$(is grep -qF 'aaaaaaaa11111111...dddddddd44444444' <<<"$out")"
for c in '- bbbbbbbb site: first (#101)' '- cccccccc desktop: second (#102)' '- eeeeeeee third (#103)'; do
  check "…lists ${c##*(}" "$(is grep -qF -- "$c" <<<"$out")"
done
check "…and doesn't call it already red" "$(is test -z "$(grep -F 'already red' <<<"$out")")"

run
check "new failure: opens an issue with the label" "$(is grep -q '^issue create .*--label main-red' "$work/log")"
check "never closes" "$(is test -z "$(grep -E '^issue (close|reopen|delete)' "$work/log")")"
run FAKE_LABEL_FAIL=1
check "a failed label doesn't stop the issue" "$(is test "$(grep -c '^issue create' "$work/log")" = 2)"

run FAKE_ISSUES="$work/issues-open.json"
check "same failure again: no comment and no issue" "$(no_issue_calls)"
run FAKE_ISSUES="$work/issues-open.json" FAKE_VIEW="$work/view-moved.json"
check "a different test than the last recorded: comments" "$(is grep -q '^issue comment 7 ' "$work/log")"
check "…and no second issue" "$(is test -z "$(grep '^issue create' "$work/log")")"
run FAKE_ISSUES="$work/issues-open.json" FAKE_JOBLOG="$work/log-nextest.txt"
check "another test than the issue's: comments" "$(is grep -q '^issue comment 7 ' "$work/log")"

run MAIN_RED_DRY_RUN=1 FAKE_JOBLOG="$work/log-nextest.txt"
# shellcheck disable=SC2016 # backticks matched literally
check "nextest FAIL line names the test" "$(is grep -qF 'test `simee-desktop take_fonts::sidebar_hash`' <<<"$out")"
run MAIN_RED_DRY_RUN=1 FAKE_JOBLOG="$work/log-retry.txt"
# shellcheck disable=SC2016 # backticks matched literally
check "a nextest TRY line isn't the first failing test" "$(is grep -qF 'test `simee real::final_failure`' <<<"$out")"
run MAIN_RED_DRY_RUN=1 FAKE_JOBLOG="$work/log-none.txt"
# shellcheck disable=SC2016
check "no test name in the log: falls back to the step" "$(is grep -qF 'First failing: step `Test the crates` of job `build` (no failed test line' <<<"$out")"
run FAKE_JOBLOG="$work/log-none.txt" FAKE_ISSUES="$work/issues-open.json"
check "a step fallback differs from a recorded test: comments" "$(is grep -q '^issue comment 7 ' "$work/log")"
run MAIN_RED_DRY_RUN=1 FAKE_OLD_GH=1
check "a gh without --allow-escape-sequences still reads the log" "$(is grep -qF 'tooltip::table_one' <<<"$out")"
run MAIN_RED_DRY_RUN=1 FAKE_NEW_GH=1
check "a gh that needs the flag reads the log with it" "$(is grep -qF 'tooltip::table_one' <<<"$out")"

# red after red: the run before this one failed, so main was already red
cat >"$work/runs-red.json" <<'J'
{"workflow_runs":[
 {"id":41,"event":"push","conclusion":"failure","head_sha":"c1","html_url":"u41"},
 {"id":39,"event":"push","conclusion":"success","head_sha":"aaaaaaaa11111111","html_url":"https://github.com/o/r/actions/runs/39"}]}
J
run MAIN_RED_DRY_RUN=1 FAKE_RUNS="$work/runs-red.json"
check "red after red: says main was already red" "$(is grep -qF 'Main was already red' <<<"$out")"
check "…and keeps the range from the last green run" "$(is grep -qF 'aaaaaaaa11111111...dddddddd44444444' <<<"$out")"
cat >"$work/runs-skipped.json" <<'J'
{"workflow_runs":[
 {"id":41,"event":"push","conclusion":"success","head_sha":"c1","html_url":"u41"},
 {"id":40,"event":"push","conclusion":"failure","head_sha":"c1","html_url":"u40"},
 {"id":39,"event":"push","conclusion":"success","head_sha":"aaaaaaaa11111111","html_url":"https://github.com/o/r/actions/runs/39"}]}
J
run MAIN_RED_DRY_RUN=1 FAKE_RUNS="$work/runs-skipped.json"
check "a run that skipped a red commit isn't the last green one" "$(is grep -qF 'aaaaaaaa11111111...dddddddd44444444' <<<"$out")"
check "...and main was already red" "$(is grep -qF 'Main was already red' <<<"$out")"
cat >"$work/runs-sched.json" <<'J'
{"workflow_runs":[
 {"id":41,"event":"push","conclusion":"success","head_sha":"pushgreen","html_url":"u41"},
 {"id":39,"event":"schedule","conclusion":"success","head_sha":"aaaaaaaa11111111","html_url":"https://github.com/o/r/actions/runs/39"}]}
J
echo '{"workflow_runs":[]}' >"$work/runs-none.json"
run MAIN_RED_DRY_RUN=1 FAKE_RUNS="$work/runs-none.json"
check "no green run: says the range is unknown" "$(is grep -qF 'range is unknown' <<<"$out")"

run_of failure schedule main o/r >"$work/run.json"
run MAIN_RED_DRY_RUN=1 FAKE_RUNS="$work/runs-sched.json"
check "a schedule-only workflow's range uses its scheduled runs" "$(is grep -qF 'aaaaaaaa11111111...dddddddd44444444' <<<"$out")"
sed 's/"name":"Website"/"name":"CI"/' "$work/run.json" >"$work/run-ci.json"
run FAKE_RUN="$work/run-ci.json"
check "the nightly CI run is left to nightly-red" "$(no_issue_calls)"
check "…and says why" "$(is grep -q '^skipped: .*nightly-red' <<<"$out")"
run_of cancelled push main o/r >"$work/run.json"
run
check "a cancelled run does nothing" "$(no_issue_calls)"
check "…and says why" "$(is grep -q '^skipped: .*cancelled' <<<"$out")"
check "…without reading a job" "$(is test -z "$(grep -E 'jobs|logs' "$work/log")")"
run_of success push main o/r >"$work/run.json"
run
check "a green run does nothing" "$(no_issue_calls)"
run_of failure pull_request main o/r >"$work/run.json"
run
check "a pull request event does nothing" "$(no_issue_calls)"
run_of failure push main someone/r >"$work/run.json"
run
check "a fork's run does nothing" "$(no_issue_calls)"
run_of failure push topic o/r >"$work/run.json"
run
check "a run on another branch does nothing" "$(no_issue_calls)"
run_of failure schedule main o/r >"$work/run.json"
run MAIN_RED_DRY_RUN=1
check "a scheduled run counts" "$(is grep -qxF 'Main is red: Website' <<<"$out")"

run GH_TOKEN= MAIN_RED_DRY_RUN=1
check "missing token fails" "$(is grep -q 'GH_TOKEN is not set' <<<"$out")"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
