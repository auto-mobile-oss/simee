#!/usr/bin/env bash
# needs: jq
# Tests for scripts/ci/nightly-red-issue.sh against a stub gh (jq is the real one):
#
#   bash scripts/ci/test-nightly-red-issue.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-nightly-red.XXXXXX")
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
  "api "*"/workflows/"*"/runs?"*) cat "$FAKE_RUNS" ;;
  "api "*"/compare/"*) cat "$FAKE_COMPARE" ;;
  "issue list"*) cat "$FAKE_ISSUES" ;;
  "issue create"*) if [ -n "${FAKE_LABEL_FAIL:-}" ] && [[ $* == *--label* ]]; then exit 1; fi ;;
esac
STUB
chmod +x "$bin/gh"

cat >"$work/jobs.json" <<'J'
{"jobs":[{"name":"fmt","conclusion":"success","steps":[]},
 {"name":"lint-test","conclusion":"failure","steps":[
  {"number":1,"name":"Set up job","conclusion":"success"},
  {"number":9,"name":"Desktop tests","conclusion":"failure"},
  {"number":5,"name":"Test the crates","conclusion":"failure"},
  {"number":12,"name":"Post checkout","conclusion":"success"}]}]}
J
cat >"$work/runs.json" <<'J'
{"workflow_runs":[{"head_sha":"aaaaaaaa11111111","html_url":"https://github.com/o/r/actions/runs/1"}]}
J
cat >"$work/compare.json" <<'J'
{"total_commits":2,"commits":[{"sha":"bbbbbbbb22222222","commit":{"message":"first\n\nbody"}},{"sha":"cccccccc33333333","commit":{"message":"second"}}]}
J
echo '[]' >"$work/issues-none.json"
echo '[{"number":7,"title":"Nightly full macOS run failed on main"},{"number":3,"title":"Other"}]' >"$work/issues-open.json"

run() { # extra env...: runs the script, output in $out, gh calls in $work/log
  : >"$work/log"
  out=$(env PATH="$bin:$PATH" FAKE_LOG="$work/log" FAKE_JOBS="$work/jobs.json" FAKE_RUNS="$work/runs.json" \
    FAKE_COMPARE="$work/compare.json" FAKE_ISSUES="$work/issues-none.json" GH_TOKEN=x \
    GITHUB_REPOSITORY=o/r GITHUB_RUN_ID=42 GITHUB_SHA=dddddddd44444444 "$@" bash "${from:-$here}/nightly-red-issue.sh" 2>&1)
}

run NIGHTLY_ISSUE_DRY_RUN=1
# shellcheck disable=SC2016 # backticks matched literally
check "names the lowest-numbered failed step" "$(is grep -qF 'First failing: step `Test the crates` of job `lint-test`' <<<"$out")"
check "links the run" "$(is grep -qF 'https://github.com/o/r/actions/runs/42' <<<"$out")"
check "names the range since the last green nightly" "$(is grep -qF 'aaaaaaaa11111111...dddddddd44444444' <<<"$out")"
check "lists the commits by first line" "$(is grep -qF -- '- bbbbbbbb first' <<<"$out")"
check "a dry run calls no issue endpoint" "$(is test -z "$(grep '^issue' "$work/log")")"

run
check "no open issue: creates one with the label" "$(is grep -q '^issue create .*--label nightly-macos-red' "$work/log")"
check "never closes" "$(is test -z "$(grep -E '^issue (close|reopen|delete)' "$work/log")")"
run FAKE_LABEL_FAIL=1
check "a failed label doesn't stop the issue" "$(is test "$(grep -c '^issue create' "$work/log")" = 2)"
run FAKE_ISSUES="$work/issues-open.json"
check "an open issue with the title gets a comment" "$(is grep -q '^issue comment 7 ' "$work/log")"
check "…and no second issue" "$(is test -z "$(grep '^issue create' "$work/log")")"

# Another scheduled workflow (#4108): its own title, label and history, and every job that failed.
cp "$work/jobs.json" "$work/jobs-nightly.json"
echo '{"jobs":[{"name":"images (3)","conclusion":"success","steps":[]},
 {"name":"images (8)","conclusion":"failure","steps":[{"number":7,"name":"Boot","conclusion":"failure"}]},
 {"name":"harness (watch)","conclusion":"failure","steps":[{"number":9,"name":"Harness","conclusion":"failure"}]}]}' >"$work/jobs.json"
other=(NIGHTLY_WORKFLOW=x86-images.yml "NIGHTLY_WHAT=Weekly x86 images run" NIGHTLY_LABEL=x86-images-red)
run "${other[@]}" NIGHTLY_ISSUE_DRY_RUN=1
check "another workflow: its own title" "$(is grep -qx 'Weekly x86 images run failed on main' <<<"$out")"
# shellcheck disable=SC2016 # backticks matched literally
check "…its first failed job" "$(is grep -qF 'First failing: step `Boot` of job `images (8)`' <<<"$out")"
# shellcheck disable=SC2016
check "…and all of them" "$(is grep -qF 'Failed jobs: `images (8)`, `harness (watch)`' <<<"$out")"
check "…compared with its own green run" "$(is grep -q 'workflows/x86-images.yml/runs' "$work/log")"
run "${other[@]}" FAKE_ISSUES="$work/issues-open.json"
check "…in an issue of its own, with its label" "$(is grep -q '^issue create .*--label x86-images-red' "$work/log")"
mv "$work/jobs-nightly.json" "$work/jobs.json"

echo '{"workflow_runs":[]}' >"$work/runs.json"
run NIGHTLY_ISSUE_DRY_RUN=1
check "no green nightly: says the range is unknown" "$(is grep -qF 'range is unknown' <<<"$out")"
echo '{"jobs":[{"name":"lint-test","conclusion":"cancelled","steps":[]}]}' >"$work/jobs.json"
run NIGHTLY_ISSUE_DRY_RUN=1
check "no failed step: says so" "$(is grep -qF 'no step failed' <<<"$out")"
echo '{"jobs":[{"name":"other","conclusion":"failure","steps":[{"number":2,"name":"X","conclusion":"failure"}]}]}' >"$work/jobs.json"
run NIGHTLY_ISSUE_DRY_RUN=1
check "the nightly job missing: unknown, not another job's step" "$(is grep -qF 'First failing: unknown' <<<"$out")"
# The job checks out these files only: with one missing it failed and filed nothing (2026-12-27).
mkdir -p "$work/sparse"
awk '/^  nightly-red:/ { on = 1; next } on && /^  [a-z]/ { exit } on' "$here/../../.github/workflows/ci.yml" |
  grep -oE '^ +(sparse-checkout: )?scripts/ci/[a-z-]+\.sh$' | grep -oE '[a-z-]+\.sh$' |
  while read -r f; do cp "$here/$f" "$work/sparse/"; done
from="$work/sparse" run NIGHTLY_ISSUE_DRY_RUN=1
check "runs with only the files its job checks out" "$(is grep -qF 'First failing: unknown' <<<"$out")"
run GH_TOKEN= NIGHTLY_ISSUE_DRY_RUN=1
check "missing token fails" "$(is grep -q 'GH_TOKEN is not set' <<<"$out")"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
