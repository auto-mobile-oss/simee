#!/usr/bin/env bash
# needs: git jq
# Tests for scripts/release/reuse-dry-run.sh against a stub gh that runs the script's own filters on fixtures:
#
#   bash scripts/release/test-reuse-dry-run.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-reuse-dry-run.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
mkdir -p "$work/bin" "$work/repo"
cat >"$work/bin/gh" <<'STUB'
#!/usr/bin/env bash
case "$*" in
  *"/compare/$FAKE_PARENT...$FAKE_HEAD "*) what=compare ;;
  *"/git/commits/$FAKE_HEAD "*) what=commit ;;
  *"/pulls "*) what=pulls ;;
  *"/artifacts?"*) what=artifacts ;;
  *"/runs?"*) what=runs ;;
esac
[ "${FAKE_FAIL:-}" != "$what" ] || { echo "gh: HTTP 502" >&2; exit 1; }
filter=
while [ $# -gt 0 ]; do [ "$1" != --jq ] || filter=$2; shift; done
jq -r "$filter" "$FAKE/$what.json"
STUB
chmod +x "$work/bin/gh"
cd "$work/repo" || exit 1
git init -q
for m in one two; do git -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false commit -q --allow-empty -m $m; done
sha=$(git rev-parse HEAD)
head=$(printf 'a%.0s' {1..40})

good() {
  jq -n --arg t "$(git rev-parse 'HEAD^{tree}')" '{tree: {sha: $t}}' >"$work/commit.json"
  jq -n '{status: "ahead", ahead_by: 4, behind_by: 0}' >"$work/compare.json"
  jq -n --arg s "$sha" --arg h "$head" '[{merged_at: "x", merge_commit_sha: $s, base: {ref: "main"},
    head: {ref: "release/v1.2.3", sha: $h, repo: {full_name: "o/r"}}}]' >"$work/pulls.json"
  jq -n '{workflow_runs: [{id: 7, status: "completed", conclusion: "success", event: "pull_request", head_branch: "release/v1.2.3",
    head_repository: {full_name: "o/r"}, path: ".github/workflows/release.yml"}]}' >"$work/runs.json"
  jq -n '{artifacts: [{name: "oci-image", expired: false}, ("dist", "desktop") as $k | ("aarch64-apple-darwin", "x86_64-apple-darwin", "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc") | {name: "\($k)-\(.)", expired: false}]}' \
    >"$work/artifacts.json"
}
# expect <run or empty> <name> [env...]
expect() {
  local want=$1 name=$2 out rc
  shift 2
  out=$(env PATH="$work/bin:$PATH" FAKE="$work" FAKE_HEAD="$head" FAKE_PARENT="$(git rev-parse HEAD^)" GITHUB_REPOSITORY=o/r GITHUB_SHA="$sha" VERSION=1.2.3 "$@" bash "$here/reuse-dry-run.sh" 2>"$work/err")
  rc=$?
  if [ "$rc" = 0 ] && [ "$out" = "run=$want" ]; then echo "ok   $name"; else
    echo "FAIL $name: rc $rc, $out, $(cat "$work/err")"
    fails=$((fails + 1))
  fi
}
# change <file> <jq filter>
change() { jq "$2" "$work/$1.json" >"$work/new" && mv "$work/new" "$work/$1.json"; }

good
expect 7 "the same tree, a green run"
change runs '.workflow_runs += [.workflow_runs[0] | .id = 9]'
expect 9 "the newest of two"
for what in pulls compare commit runs artifacts; do
  good
  expect "" "GitHub doesn't answer for $what" FAKE_FAIL=$what
done
expect "" "another version" VERSION=1.2.4
expect "" "no version" VERSION=
expect "" "another commit than the checkout" GITHUB_SHA="$head"
while IFS='|' read -r name file filter; do
  good
  change "$file" "$filter"
  expect "" "$name"
done <<'CASES'
no pull request|pulls|[]
two pull requests|pulls|. + .
one that isn't merged|pulls|.[0].merged_at = null
one merged as another commit|pulls|.[0].merge_commit_sha = "b"
one into another branch|pulls|.[0].base.ref = "x"
a fork's pull request|pulls|.[0].head.repo.full_name = "x/r"
a fork that is gone|pulls|.[0].head.repo = null
another branch|pulls|.[0].head.ref = "work/x"
no run|runs|.workflow_runs = []
a red run|runs|.workflow_runs[0].conclusion = "failure"
a run still going|runs|.workflow_runs[0].status = "in_progress"
a run by hand|runs|.workflow_runs[0].event = "workflow_dispatch"
a fork's run|runs|.workflow_runs[0].head_repository.full_name = "x/r"
another workflow|runs|.workflow_runs[0].path = ".github/workflows/x.yml"
a run without one file|artifacts|.artifacts |= map(select(.name != "desktop-x86_64-pc-windows-msvc"))
an expired image|artifacts|.artifacts[0].expired = true
an expired file|artifacts|.artifacts[1].expired = true
main moved past the pull request|compare|.behind_by = 1
no answer on that|compare|{}
another tree|commit|.tree.sha = "0123"
no tree|commit|{}
CASES
[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
