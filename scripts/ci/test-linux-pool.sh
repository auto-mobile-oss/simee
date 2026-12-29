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
  "linux_pool=fly ns_jobs=,kvm-arm64-smoke,mac-cross-lint,linux-tls-off,linux-lint, " "$(route)"

echo '{"workflow_runs":[{"id":1},{"id":9}]}' >"$tmp/runs.json"
jobs 1 "in_progress simee-fly" "in_progress simee-fly" "in_progress simee-fly" "queued simee-fly" \
  "in_progress nscloud-ubuntu-26.04-amd64-8x16" "queued nscloud-ubuntu-26.04-amd64-8x16" "completed nscloud-x"
check "Fly full: linux hosted, Namespace's two free places for lints" \
  "linux_pool=hosted ns_jobs=,kvm-arm64-smoke,mac-cross-lint, " "$(route)"
check "a bigger Namespace plan takes more" \
  "linux_pool=hosted ns_jobs=,kvm-arm64-smoke,mac-cross-lint,linux-tls-off,linux-lint,windows-cross-lint, " "$(route SIMEE_NS_POOL_SLOTS=20)"
jobs 1 "in_progress simee-fly" "in_progress simee-fly" "in_progress simee-fly" "queued simee-fly" \
  "in_progress nscloud-a" "in_progress nscloud-a" "in_progress nscloud-a" "queued nscloud-a"
check "both full: everything hosted" "linux_pool=hosted ns_jobs=, " "$(route)"
jobs 1 "in_progress simee-fly" "in_progress simee-fly" "in_progress simee-fly" "queued simee-fly" \
  "in_progress nscloud-a" "in_progress nscloud-a" "in_progress nscloud-a" "in_progress nscloud-a"
check "both full, nothing waiting for Namespace: linux doesn't go there either" "linux_pool=hosted ns_jobs=, " "$(route)"
check "no Namespace places: linux doesn't wait for one" "linux_pool=hosted ns_jobs=, " "$(route SIMEE_NS_POOL_SLOTS=0)"
check "Namespace off: no lint there" "linux_pool=hosted ns_jobs=, " "$(route SIMEE_NS_POOL_ENABLED=false)"
jobs 9
check "this run's own jobs don't count" "linux_pool=fly ns_jobs=,kvm-arm64-smoke,mac-cross-lint,linux-tls-off,linux-lint, " \
  "$(route GITHUB_RUN_ID=1)"

# A running Namespace job counts as free when its usual run ends within the soon window (25 s).
now="$(date +%s)"
# jq, since BSD and GNU `date` take a time in different flags.
stamp() { jq -nr --argjson t "$((now - $1))" '$t | todate'; }
namejobs() { # id, then one "status label name age" per job (age: seconds since it started)
  local id=$1 out="" sep=""
  shift
  for j in "$@"; do
    read -r st lab nm age <<<"$j"
    out+="$sep{\"status\":\"$st\",\"labels\":[\"$lab\"],\"name\":\"$nm\",\"started_at\":\"$(stamp "$age")\"}"
    sep=,
  done
  echo "{\"jobs\":[$out]}" >"$tmp/jobs-$id.json"
}
ns=nscloud-ubuntu-26.04-amd64-8x16
namejobs 1 "in_progress $ns kvm-arm64-smoke 120" "in_progress $ns mac-cross-lint 100" \
  "in_progress $ns linux-lint 95" "in_progress $ns linux-tls-off 105"
check "four Namespace jobs about to end: their places are free" \
  "linux_pool=fly ns_jobs=,kvm-arm64-smoke,mac-cross-lint,linux-tls-off,linux-lint, " "$(route)"
namejobs 1 "in_progress $ns kvm-arm64-smoke 60" "in_progress $ns mac-cross-lint 100" \
  "in_progress $ns linux-lint 20" "in_progress $ns linux-tls-off 105"
check "only the ones ending soon are free" "linux_pool=fly ns_jobs=,kvm-arm64-smoke,mac-cross-lint, " "$(route)"
check "a zero window counts every running job" "linux_pool=fly ns_jobs=, " "$(route LINUX_POOL_NS_SOON_SECONDS=0)"
namejobs 1 "queued $ns kvm-arm64-smoke 0" "in_progress $ns windows-cross-lint 500" \
  "in_progress $ns linux 900" "in_progress $ns linux-lint 400"
check "a queued job, an unknown job and one running long stay busy" "linux_pool=fly ns_jobs=, " "$(route)"
namejobs 1 "in_progress simee-fly linux 250" "in_progress simee-fly linux 250" "in_progress simee-fly linux 250" \
  "in_progress simee-fly linux 250"
check "Fly jobs are never freed by their age" "linux_pool=hosted ns_jobs=,kvm-arm64-smoke,mac-cross-lint,linux-tls-off,linux-lint, " "$(route)"
check "not eligible: earlier routes" "linux_pool= ns_jobs=, " "$(route ELIGIBLE=false)"
check "a failed API call: earlier routes" "linux_pool= ns_jobs=, " "$(route STUB_FAIL=1)"
echo 'not json' >"$tmp/jobs-1.json"
check "an unreadable answer: earlier routes" "linux_pool= ns_jobs=, " "$(route)"
check "a pull request of someone else: earlier routes" "linux_pool= ns_jobs=, " "$(route ELIGIBLE=)"
check "a bad window: earlier routes" "linux_pool= ns_jobs=, " "$(route LINUX_POOL_NS_SOON_SECONDS=-1)"
check "a bad count: earlier routes" "linux_pool= ns_jobs=, " "$(route SIMEE_NS_POOL_SLOTS=x)"

((fails == 0)) || exit 1
