#!/usr/bin/env bash
# needs: jq
# Tests scripts/ci/mac-hour-wait.sh with a stub `gh` and a stub `sleep` that prints what it was asked for.
set -euo pipefail
script="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/mac-hour-wait.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin"
cat >"$work/bin/gh" <<'GH'
#!/usr/bin/env bash
# The runs from $STUB_RUNS (FAIL: the API fails), a run's jobs from $STUB_DIR/<id>.json.
if [[ $2 == */jobs\?* ]]; then
  id=${2%/jobs*}
  cat "$STUB_DIR/${id##*/}.json"
  exit
fi
[[ $STUB_RUNS == FAIL ]] && exit 1
tr ' ' '\n' <<<"$STUB_RUNS"
GH
# shellcheck disable=SC2016 # the stub's own $1
printf '#!/usr/bin/env bash\necho "slept $1"\n' >"$work/bin/nap"
chmod +x "$work/bin/gh" "$work/bin/nap"
jobs() { # <run id> <minutes ago> <runner name>: its scope job, and a Mac half on that runner ("" = skipped)
  jq -n --argjson at "$(($(date +%s) - $2 * 60))" --arg runner "$3" '{jobs: [
    {name: "scope", runner_name: "GitHub Actions 1", started_at: ($at | todateiso8601)},
    {name: "lint-test (crates)", runner_name: $runner, started_at: ($at | todateiso8601)}]}' >"$work/$1.json"
}
jobs 1 20 "GitHub Actions 2"
jobs 2 5 ""
jobs 3 90 "simee-mac-1"
echo 'not json' >"$work/4.json"
fail=0
check() { # <name> <runs> <seconds it must sleep, about, or none>
  local got
  got="$(PATH="$work/bin:$PATH" STUB_DIR="$work" STUB_RUNS="$2" SLEEP=nap GITHUB_REPOSITORY=o/r GITHUB_RUN_ID=9 bash "$script" | sed -n 's/^slept //p')"
  if [[ $3 == none && -z $got ]] || [[ $3 != none && -n $got && $got -le $3 && $got -gt $(($3 - 30)) ]]; then
    echo "ok: $1"
  else
    echo "FAIL: $1: want $3, slept '${got:-none}'"
    fail=1
  fi
}
check "20 minutes after the last Mac job it waits 40" "1" 2400
check "its own run doesn't count" "9 1" 2400
check "a run that started no Mac job doesn't count" "2 1" 2400
check "an hour later it doesn't wait" "3" none
check "only the newest one counts" "3 1" none
check "no run before: no wait" "" none
check "only runs without a Mac job: no wait" "2" none
check "the API failing: no wait" FAIL none
check "jobs it can't read: no wait" "4" none
exit "$fail"
