#!/usr/bin/env bash
# Tests linux-pool-routing.sh with a stub gh: how busy pools route each job, and that every
# failure keeps the earlier routes.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin"
# The stub answers from $STUB: runs.json for the runs lists, jobs-<id>.json for a run's jobs.
cat >"$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
[[ -n ${STUB_FAIL:-} ]] && exit 1
path="${*: -1}"
case $path in
  */workflows/*/runs*) cat "$STUB/runs.json" ;;
  */runs/*/jobs*) id="${path#*/runs/}"; cat "$STUB/jobs-${id%%/*}.json" ;;
  *) exit 1 ;;
esac
EOF
chmod +x "$tmp/bin/gh"

fails=0
check() { # name expected actual
  if [[ $2 == "$3" ]]; then echo "ok   $1"; else
    echo "FAIL $1: want '$2', got '$3'"
    fails=$((fails + 1))
  fi
}
route() { # env assignments...
  env PATH="$tmp/bin:$PATH" STUB="$tmp" GITHUB_REPOSITORY=o/r GITHUB_RUN_ID=9 QUEUE_READ_TOKEN=t \
    SIMEE_NS_POOL_ENABLED=true SIMEE_FLY_POOL_ENABLED=true ELIGIBLE=true GITHUB_OUTPUT= GITHUB_STEP_SUMMARY= \
    "$@" bash "$here/linux-pool-routing.sh" | grep -E '^(linux_pool|ns_jobs)=' | tr '\n' ' '
}
jobs() { # id, then one "status label" per job
  local id=$1 out="" sep=""
  shift
  for j in "$@"; do
    out+="$sep{\"status\":\"${j%% *}\",\"labels\":[\"${j#* }\"]}"
    sep=,
  done
  echo "{\"jobs\":[$out]}" >"$tmp/jobs-$id.json"
}

echo '{"workflow_runs":[]}' >"$tmp/runs.json"
check "idle pools: linux on Fly, four lints on Namespace" \
  "linux_pool=fly ns_jobs=,mac-cross-lint,linux-lint,kvm-arm64-smoke,linux-tls-off, " "$(route)"

echo '{"workflow_runs":[{"id":1},{"id":9}]}' >"$tmp/runs.json"
jobs 1 "in_progress simee-fly" "in_progress simee-fly" "in_progress simee-fly" "queued simee-fly" \
  "in_progress nscloud-ubuntu-26.04-amd64-8x16" "queued nscloud-ubuntu-26.04-amd64-8x16" "completed nscloud-x"
check "Fly full: linux on Namespace, one lint left there" \
  "linux_pool=ns ns_jobs=,mac-cross-lint, " "$(route)"
check "a bigger Namespace plan takes more" \
  "linux_pool=ns ns_jobs=,mac-cross-lint,linux-lint,kvm-arm64-smoke,linux-tls-off,windows-cross-lint, " "$(route SIMEE_NS_POOL_SLOTS=20)"
jobs 1 "in_progress simee-fly" "in_progress simee-fly" "in_progress simee-fly" "queued simee-fly" \
  "in_progress nscloud-a" "in_progress nscloud-a" "in_progress nscloud-a" "queued nscloud-a"
check "both full: everything hosted" "linux_pool=hosted ns_jobs=, " "$(route)"
check "Namespace off: no lint there" "linux_pool=hosted ns_jobs=, " "$(route SIMEE_NS_POOL_ENABLED=false)"
jobs 9
check "this run's own jobs don't count" "linux_pool=fly ns_jobs=,mac-cross-lint,linux-lint,kvm-arm64-smoke,linux-tls-off, " \
  "$(route GITHUB_RUN_ID=1)"
check "not eligible: earlier routes" "linux_pool= ns_jobs=, " "$(route ELIGIBLE=false)"
check "a failed API call: earlier routes" "linux_pool= ns_jobs=, " "$(route STUB_FAIL=1)"
echo 'not json' >"$tmp/jobs-1.json"
check "an unreadable answer: earlier routes" "linux_pool= ns_jobs=, " "$(route)"
check "a bad count: earlier routes" "linux_pool= ns_jobs=, " "$(route SIMEE_NS_POOL_SLOTS=x)"

((fails == 0)) || exit 1
