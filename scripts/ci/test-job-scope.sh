#!/usr/bin/env bash
# Tests scripts/ci/job-scope.sh (#4218), the scoping every scoped CI job runs as its first step:
# 1. The decisions are the ones the jobs' `needs.plan.outputs` conditions made: a table of changed-file
#    lists (what recent pull requests touched) goes through the real `ci-scope.py changes`, and each
#    job's decision is compared with those old conditions written out here.
# 2. Scoping fails safe: ci-scope.py failing, or an unknown job, runs the job.
# 2b. A job mek reports on its own follows its check, with a fallback.
# 3. ci.yml: no job needs a plan job for its scope but `lint-test` (a skipped job must not take a Mac
#    runner), and every scoped job runs the script first with its own name and gates every later step
#    on it.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../.." && pwd)"
script="$here/job-scope.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fail=0
ok() { echo "ok: $1"; }
bad() {
  echo "FAIL: $1"
  fail=1
}
check() { if [[ $2 == ok ]]; then ok "$1"; else bad "$1: $2"; fi; }

jobs=(linux linux-host linux-lint linux-tls-off linux-coverage ondevice-android kvm-arm64-smoke mac-cross-lint windows-cross-lint wasm)

# 1. The table: name, then the paths a pull request changed.
table=(
  "docs only|docs/build.md"
  "a sim-core source|crates/sim-core/src/accessibility.rs"
  "the desktop|desktop/src/main.rs"
  "an on-device module|ondevice/MAP.md ondevice/NOTICE"
  "host_app's tests|apps/simee/tests/e2e_host_app.rs"
  "the kvm smoke script|scripts/kvm-smoke.sh"
  "the KVM crate|crates/emu-kvm/src/vm.rs"
)
# The first row goes through `--base HEAD`, as the jobs' scope step does: it unpacks a second tree and
# scopes both, 14 s against 6 s for the rest, which scope this tree alone. The base only adds the paths
# the other tree has; with the base the head, the answer is the same (checked once, #3309).
n=0
for row in "${table[@]}"; do
  printf '%s\n' "${row#*|}" | tr ' ' '\n' >"$work/files.$n"
  base=()
  [[ $n == 0 ]] && base=(--base HEAD)
  (cd "$root" && python3 scripts/ci-scope.py changes ${base[@]+"${base[@]}"} <"$work/files.$n" >"$work/scopes.$n" 2>/dev/null) &
  n=$((n + 1))
done
wait
n=0
for row in "${table[@]}"; do
  for job in "${jobs[@]}"; do
    got=$(GITHUB_EVENT_NAME=push bash "$script" --decide "$job" <"$work/scopes.$n")
    want=$(
      python3 -I - "$job" "$work/scopes.$n" <<'PY'
import sys
job = sys.argv[1]
s = dict(l.rstrip("\n").split("=", 1) for l in open(sys.argv[2]) if "=" in l)
t = s.get("tests", "")
old = {  # the conditions the jobs carried while they needed `plan`
    "linux": s["linux"] == "true", "linux-host": s["linux"] == "true", "linux-lint": s["linux"] == "true", "linux-tls-off": s["linux"] == "true", "linux-coverage": s["linux"] == "true",
    "ondevice-android": s["ondevice"] == "true" or s["host_app"] == "true", "kvm-arm64-smoke": s["arm64"] == "true",
    "mac-cross-lint": s["lint"] == "true" or s["desktop"] == "true",
    "windows-cross-lint": s["lint"] == "true",
    "wasm": t == "all" or " simee-core " in " %s " % t or " simee-body " in " %s " % t,
}
print("run=%s" % str(old[job]).lower())
PY
    )
    [[ $got == "$want" ]] || bad "${row%%|*}: $job: got $got, the old condition said $want"
  done
  n=$((n + 1))
done
[[ $fail == 0 ]] && ok "the table's decisions match the old conditions (${#table[@]} changes, ${#jobs[@]} jobs)"
# Coverage runs after the merge only: a pull request or merge group skips it, whatever it changes;
# a push still runs it.
for event in pull_request merge_group; do
  got=$(echo linux=true | GITHUB_EVENT_NAME=$event bash "$script" --decide linux-coverage)
  check "a $event skips linux-coverage" "$([[ $got == run=false ]] && echo ok || echo "$got")"
done
got=$(echo linux=true | GITHUB_EVENT_NAME=push bash "$script" --decide linux-coverage)
check "a push runs linux-coverage" "$([[ $got == run=true ]] && echo ok || echo "$got")"
# A job mek owns (MEK_JOBS) skips its steps on a pull request, and only there; a name that only
# contains another job's doesn't count.
got=$(echo arm64=true | GITHUB_EVENT_NAME=pull_request MEK_JOBS=wasm,kvm-arm64-smoke bash "$script" --decide kvm-arm64-smoke)
check "a pull request skips a job mek owns" "$([[ $got == run=false ]] && echo ok || echo "$got")"
for event in push merge_group; do
  got=$(echo linux=true | GITHUB_EVENT_NAME=$event MEK_JOBS=linux-lint bash "$script" --decide linux-lint)
  check "a $event still runs a job mek owns" "$([[ $got == run=true ]] && echo ok || echo "$got")"
done
got=$(echo linux=true | GITHUB_EVENT_NAME=pull_request MEK_JOBS=linux-lint bash "$script" --decide linux-lint)
check "a job mek-route waits for has work once it starts: mek had no answer" "$([[ $got == run=true ]] && echo ok || echo "$got")"
got=$(echo linux=false | GITHUB_EVENT_NAME=pull_request MEK_JOBS=linux-lint bash "$script" --decide linux-lint)
check "and is still scoped" "$([[ $got == run=false ]] && echo ok || echo "$got")"
got=$(echo linux=true | GITHUB_EVENT_NAME=pull_request MEK_JOBS=linux-lint bash "$script" --decide linux)
check "mek owning linux-lint leaves linux alone" "$([[ $got == run=true ]] && echo ok || echo "$got")"
got=$(echo arm64=true | GITHUB_EVENT_NAME=pull_request MEK_JOBS=all bash "$script" --decide kvm-arm64-smoke)
check "MEK_JOBS=all hands every job to mek" "$([[ $got == run=false ]] && echo ok || echo "$got")"
# The table has to tell jobs apart: some job runs and some is skipped for at least one change.
runs=$(cat "$work"/scopes.* | grep -c '^linux=true' || true)
skips=$(cat "$work"/scopes.* | grep -c '^linux=false' || true)
check "the table has changes that run and changes that skip the Linux jobs" "$([[ $runs -gt 0 && $skips -gt 0 ]] && echo ok || echo "$runs run, $skips skip")"

# 2. Fail safe, in a scratch repository with a stub ci-scope.py.
cd "$work"
git init -q repo && cd repo
git config user.email t@example.com
git config user.name t
echo a >a && git add a && git commit -qm one
echo b >b && git add b && git commit -qm two
stub() { printf '#!/usr/bin/env python3\nimport sys\nif sys.argv[1] == "range":\n    print("%s")\nelif %s:\n    sys.exit(1)\nelse:\n    print("""%s""")\n' "$1" "$2" "$3"; }
scopes=$'linux=false\nondevice=false\narm64=false\nlint=false\ndesktop=false\ntests='
run() { # job stub-range fails
  stub "$2" "$3" "$scopes" >"$work/stub.py"
  GITHUB_OUTPUT='' SCOPE_PY=$work/stub.py bash "$script" "$1" 2>/dev/null | sed -n 's/^run=//p'
}
check "a change that reaches nothing skips the job" "$([[ $(run linux 'HEAD^1 HEAD' False) == false ]] && echo ok)"
check "ci-scope.py failing runs the job" "$([[ $(run linux 'HEAD^1 HEAD' True) == true ]] && echo ok)"
check "no range (a push, the nightly run) is scoped by --all" "$([[ $(run linux '' False) == false ]] && echo ok)"
check "an unreadable base runs the job" "$([[ $(run linux '1111111111111111111111111111111111111111 HEAD' False) == true ]] && echo ok)"
check "an unknown job runs" "$([[ $(run nothing 'HEAD^1 HEAD' False) == true ]] && echo ok)"
out=$(GITHUB_OUTPUT='' SCOPE_PY=$work/stub.py bash "$script" 2>/dev/null)
check "plan mode (no job) prints the scopes and sha, no run=" "$([[ $out == *'linux=false'* && $out == *"sha=$(git rev-parse HEAD)"* && $out != *run=* ]] && echo ok)"

# 2b. A job mek owns and reports on its own (tinkworks/mek#455): its steps follow mek's `mek / ondevice-android` check.
# A stub for mek-check.sh answers with $STUB_RC and records its arguments and MEK_WAIT.
cat >"$work/mek-check.sh" <<'STUB'
#!/usr/bin/env bash
echo "$1 wait=$MEK_WAIT" >>"$STUB_LOG"
exit "${STUB_RC:-3}"
STUB
reach=$'linux=false\nondevice=true\narm64=false\nlint=false\ndesktop=false\ntests='
mek() { # event, MEK_JOBS, stub exit code[, scopes]: prints `run=... rc=...`
  stub 'HEAD^1 HEAD' False "${4:-$reach}" >"$work/stub.py"
  : >"$work/stub.log"
  local out rc=0
  out=$(GITHUB_OUTPUT='' GITHUB_EVENT_NAME=$1 MEK_JOBS=$2 STUB_RC=$3 STUB_LOG=$work/stub.log MEK_CHECK=$work/mek-check.sh \
    SCOPE_PY=$work/stub.py bash "$script" ondevice-android 2>/dev/null) || rc=$?
  echo "$(sed -n 's/^run=//p' <<<"$out") rc=$rc"
}
check "mek's passed check (green or neutral) skips the job" "$([[ $(mek pull_request ondevice-android 0) == 'false rc=0' ]] && echo ok)"
check "mek's check is read by the job's report name, for 15 minutes" "$([[ $(cat "$work/stub.log") == 'ondevice-android wait=900' ]] && echo ok)"
check "mek's red check is red, never a fallback" "$([[ $(mek pull_request ondevice-android 1) == 'false rc=1' ]] && echo ok)"
check "no finished check in time runs the job here" "$([[ $(mek pull_request ondevice-android 3) == 'true rc=0' ]] && echo ok)"
check "MEK_REPORT_WAIT sizes the wait" "$(
  MEK_REPORT_WAIT=7 mek pull_request ondevice-android 0 >/dev/null
  [[ $(cat "$work/stub.log") == 'ondevice-android wait=7' ]] && echo ok
)"
check "a change the job can't reach skips it without asking mek" "$([[ $(mek pull_request ondevice-android 3 "${reach/ondevice=true/ondevice=false}") == 'false rc=0' && ! -s $work/stub.log ]] && echo ok)"
check "MEK_JOBS=all hands a reported job over too" "$([[ $(mek pull_request all 0) == 'false rc=0' ]] && echo ok)"
# MEK_JOBS unset, a job mek wasn't given, and every event but a pull request: nothing changes and mek isn't asked.
check "MEK_JOBS unset runs the job, with no mek read" "$([[ $(mek pull_request '' 1) == 'true rc=0' && ! -s $work/stub.log ]] && echo ok)"
check "another job in MEK_JOBS leaves the job alone" "$([[ $(mek pull_request linux-lint 1) == 'true rc=0' && ! -s $work/stub.log ]] && echo ok)"
for event in push merge_group workflow_dispatch; do
  check "a $event runs a job mek reports, with no mek read" "$([[ $(mek $event ondevice-android 0) == 'true rc=0' && ! -s $work/stub.log ]] && echo ok)"
done
# Whether ci-ok still takes mek's whole verdict: only for a job with no check of its own.
verdict() { MEK_JOBS=$1 bash "$script" --mek-verdict; }
check "no verdict for MEK_JOBS unset" "$([[ $(verdict '') == false ]] && echo ok)"
check "no verdict when every job has its own check" "$([[ $(verdict ondevice-android) == false ]] && echo ok)"
check "no verdict for the jobs mek-route waits for" "$([[ $(verdict linux,linux-lint,linux-tls-off,mac-cross-lint,windows-cross-lint,wasm,ondevice-android) == false ]] && echo ok)"
check "the verdict stands for a job with no check of its own" "$([[ $(verdict ondevice-android,kvm-arm64-smoke) == true ]] && echo ok)"
check "the verdict stands for MEK_JOBS=all" "$([[ $(verdict all) == true ]] && echo ok)"
cd "$root"

# 3. ci.yml.
ci="$root/.github/workflows/ci.yml"
before=$fail
job() { awk -v j="  $1:" '$0 == j { on = 1; print; next } on && /^  [a-z][a-z0-9-]*:$/ { exit } on' "$ci"; }
while read -r j; do
  # lint-test and the Windows jobs: a skipped job must not take a Mac or a Windows runner. ci-ok only reads the verdict.
  [[ $j == lint-test || $j == windows || $j == windows-openh264 || $j == ci-ok || $j == runner-scope ]] && continue
  b=$(job "$j")
  if grep -qE '^    needs:.*(plan|runner-scope)' <<<"$b" || grep -qE 'needs\.(plan|runner-scope)\.' <<<"$b"; then
    bad "ci.yml: $j waits for the scope job; run scripts/ci/job-scope.sh as its first step instead (#4218)"
  fi
done < <(sed -n 's/^  \([a-z][a-z0-9-]*\):$/\1/p' "$ci" | sed -n '/^runner-scope$/,$p')
[[ $fail == "$before" ]] && ok "ci.yml: only lint-test, the Windows jobs and ci-ok read the runner-scope job"
for j in "${jobs[@]}"; do
  b=$(job "$j")
  steps=$(grep -c '^      - ' <<<"$b")
  gated=$(grep -cE "if: .*steps\.scope\.outputs\.run == 'true'" <<<"$b")
  check "ci.yml: $j runs job-scope.sh with its own name" "$(grep -qxF "        run: bash scripts/ci/job-scope.sh $j" <<<"$b" && echo ok || echo missing)"
  # Every step but the checkout and the scope step itself carries the gate.
  check "ci.yml: $j gates every later step on the scope ($gated of $((steps - 2)))" "$([[ $gated -eq $((steps - 2)) ]] && echo ok || echo "$gated of $((steps - 2))")"
  check "ci.yml: $j has no job-level scope condition" "$(grep -qE '^    if:.*(outputs\.(linux|lint|desktop|ondevice|arm64|tests))' <<<"$b" && echo "has one" || echo ok)"
done
exit "$fail"
