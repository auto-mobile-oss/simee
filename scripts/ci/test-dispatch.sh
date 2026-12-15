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

# --- main-range.sh: an earlier run still going is named
cat >"$work/runs.json" <<'J'
{"workflow_runs":[
 {"id":48,"head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa3","status":"completed","conclusion":"success","html_url":"https://x/runs/48"},
 {"id":49,"head_sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb2","status":"in_progress","conclusion":null,"html_url":"https://x/runs/49"}]}
J
sum=$(NEEDS_JSON='{}' GITHUB_STEP_SUMMARY=$work/sum3 bash "$here/main-range.sh" && cat "$work/sum3")
check "the base skips a run still going and names it" "$(has "$sum" 'https://x/runs/49')$(has "$sum" 'Previous finished main run: **success**' | sed 's/^ok$//')"

# --- dispatch-verdict.sh (the dispatched `ci-ok`)
v() {
  env -i PATH="$PATH" "$@" bash "$here/dispatch-verdict.sh" >"$work/v.out" 2>&1
}
ok='{"plan":{"result":"success"},"mac-route":{"result":"success"},"linux":{"result":"success"},"lint-test":{"result":"skipped"}}'
v DISPATCH_JOBS=linux NEEDS_JSON="$ok"
rc=$?
check "a subset (linux alone) passes, a skipped lint-test is not wanted" "$([ $rc = 0 ] && echo ok)"
v DISPATCH_JOBS= NEEDS_JSON="$ok"
rc=$?
check "an empty jobs list means all" "$([ $rc = 0 ] && echo ok)"
v DISPATCH_JOBS=linux NEEDS_JSON='{"plan":{"result":"success"},"linux":{"result":"failure"}}'
rc=$?
check "a failed job fails" "$([ $rc = 1 ] && echo ok)"
v DISPATCH_JOBS=linux NEEDS_JSON='{"plan":{"result":"success"},"mac-route":{"result":"success"},"linux":{"result":"skipped"}}'
rc=$?
check "no job ran fails (plan and mac-route don't count)" "$([ $rc = 1 ] && echo ok)"
v DISPATCH_JOBS=linux,lnux NEEDS_JSON="$ok"
rc=$?
check "an unknown job id fails and lists the known ones" "$([ $rc = 1 ] && echo ok)$(has "$(cat "$work/v.out")" "unknown job id 'lnux'" | sed 's/^ok$//')"

# --- the workflows: a dispatch never writes the required `ci-ok`
root=$(cd "$here/../.." && pwd)
wfs=$root/.github/workflows
ci=$(cat "$wfs/ci.yml")
dispatch=$(cat "$wfs/ci-dispatch.yml")
# The known list is the ci.yml jobs that test `inputs.jobs` (mac-route and plan always run).
wf=$(grep -o "',[a-z0-9-]*,'))" "$wfs/ci.yml" | tr -d "',)" | sort -u | tr '\n' ' ')
# `mac-runner-queue` tests `jobs` too, but `ci-ok` doesn't wait for it, so it isn't a known id.
wf=$(tr ' ' '\n' <<<"$wf" | grep -vxe mac-runner-queue -e '' | tr '\n' ' ')
list=$(sed -n 's/^known="\(.*\)"$/\1/p' "$here/dispatch-verdict.sh" | tr ' ' '\n' | sort | tr '\n' ' ')
check "the known job ids are the jobs ci.yml filters on" "$([ "$wf" = "$list" ] && echo ok || echo "$wf != $list")"
# A run triggered on ci.yml itself writes the required `ci-ok` on its head: a dispatch calls it from
# ci-dispatch.yml instead, so ci.yml has no dispatch trigger of its own.
on_block=$(sed -n '/^on:/,/^concurrency:/p' "$wfs/ci.yml")
check "ci.yml has no repository_dispatch trigger" "$([[ $on_block != *repository_dispatch:* ]] && echo ok)"
check "ci.yml has no workflow_dispatch trigger" "$([[ $on_block != *workflow_dispatch:* ]] && echo ok)"
check "ci.yml is callable" "$(has "$on_block" 'workflow_call:')"
check "ci-dispatch.yml calls ci.yml" "$(has "$dispatch" 'uses: ./.github/workflows/ci.yml')"
# No job of ci-dispatch.yml is named `ci-ok`, nor sets a `name:` that could collide: a called job's
# check is "<caller job> / <job>".
check "no job of ci-dispatch.yml is called ci-ok" "$([[ $(grep -E '^  [a-z0-9-]+:$' "$wfs/ci-dispatch.yml") != *'ci-ok:'* ]] && echo ok)"
check "no job of ci-dispatch.yml sets a name" "$(! grep -qE '^    name:' "$wfs/ci-dispatch.yml" && echo ok)"
check "ci-ok runs the dispatch verdict on a dispatch" "$(has "$ci" 'bash scripts/ci/dispatch-verdict.sh')"
check "ci-ok's lint-test wanted check is off for a dispatch" "$(has "$ci" "MAC_WANTED: \${{ github.event_name != 'push' && !contains(fromJSON('[\"workflow_dispatch\",\"repository_dispatch\"]'), github.event_name)")"
# GitHub checks a called job's permissions statically: a caller that grants less than any job of the
# called workflow (or its top level) asks for fails every dispatch at startup.
perms=$(
  python3 -I - "$wfs" <<'PY'
import re, sys
wfs = sys.argv[1]
rank = {"none": 0, "read": 1, "write": 2}

def grants(lines):
    # `scope: level` lines of every `permissions:` block in a workflow file.
    out, indent = [], None
    for line in lines:
        m = re.match(r"^(\s*)permissions:\s*$", line)
        if m:
            indent = len(m.group(1))
            continue
        if indent is not None:
            m = re.match(r"^(\s+)([a-z-]+):\s*([a-z]+)", line)
            if m and len(m.group(1)) > indent:
                out.append((m.group(2), m.group(3)))
                continue
            indent = None
    return out

disp = open(wfs + "/ci-dispatch.yml").read().split("\n")
job = None
caller = {}
for line in disp:
    m = re.match(r"^  ([a-z0-9-]+):\s*$", line)
    if m:
        job = m.group(1)
    m = re.match(r"^    uses: \./\.github/workflows/(.+\.yml)$", line)
    if m and job:
        caller[m.group(1)] = job
for wf, job in caller.items():
    start = disp.index("  %s:" % job)
    block = []
    for line in disp[start + 1:]:
        if re.match(r"^  [a-z0-9-]+:\s*$", line):
            break
        block.append(line)
    have = dict(grants(block))
    for scope, level in grants(open(wfs + "/" + wf).read().split("\n")):
        if rank[have.get(scope, "none")] < rank[level]:
            print("%s: %s asks for %s: %s, which %s doesn't grant" % (wf, wf, scope, level, job))
PY
)
check "ci-dispatch.yml's caller jobs grant every permission the called jobs ask for" "$([ -z "$perms" ] && echo ok || echo "$perms")"
# Every event type dispatch.sh accepts is one ci-dispatch.yml listens for, and a choice it offers.
for w in ci windows post-merge-desktop-linux post-merge-desktop-windows post-merge-kvm-x86 post-merge-mediamtx; do
  check "ci-dispatch.yml handles $w" "$(has "$dispatch" "- $w")$(has "$dispatch" "== '$w'" | sed 's/^ok$//')"
  check "dispatch.sh accepts $w" "$(has "$(cat "$here/dispatch.sh")" "$w")"
done

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
