#!/usr/bin/env bash
# The GitHub Actions runner of a Fly machine, as `runner` (entrypoint.sh starts it). On the volume (/work) it keeps the runner's registration,
# the job workspace (each job's checkout and its `target`) and the jobs' HOME (~/.cargo, ~/.rustup). It registers once,
# with REGISTRATION_TOKEN (scripts/ci/fly-runners.sh passes one that GitHub expires within the
# hour), runs jobs, and exits after IDLE_SECONDS with no job (0: never), which stops the machine:
# CI's runner-scope job starts it again when a pull request needs it.
set -euo pipefail
work=/work
runner=$work/runner
idle=${IDLE_SECONDS:-600}
repo_url=${RUNNER_REPO_URL:-https://github.com/auto-mobile-oss/simee}
labels=${RUNNER_LABELS:-simee-fly}

# The runner's files follow the image; its registration (.runner, .credentials*) stays.
if [ "$(cat "$runner/VERSION" 2>/dev/null)" != "$(cat /opt/runner/VERSION)" ]; then
  mkdir -p "$runner"
  cp -a /opt/runner/. "$runner/"
fi
cd "$runner"
cat >.env <<ENV
HOME=$work/home
TMPDIR=$work/tmp
PATH=$work/home/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
SIMEE_FLY_RUNNER=1
ACTIONS_RUNNER_HOOK_JOB_STARTED=/opt/simee/job-started.sh
ACTIONS_RUNNER_HOOK_JOB_COMPLETED=/opt/simee/job-completed.sh
ENV

if [ ! -f .runner ]; then
  : "${REGISTRATION_TOKEN:?no registration on the volume and no REGISTRATION_TOKEN to make one}"
  ./config.sh --unattended --replace --url "$repo_url" --token "$REGISTRATION_TOKEN" \
    --name "simee-fly-${FLY_MACHINE_ID:-$(hostname)}" --labels "$labels" --work "$work/_work"
fi
unset REGISTRATION_TOKEN

date +%s >"$work/last-job"
./run.sh &
run=$!
# Stop when no job has run for $idle seconds: the job hooks stamp $work/last-job, and a job in
# progress (a Runner.Worker process) always counts as busy.
while kill -0 "$run" 2>/dev/null; do
  sleep 15
  if pgrep -f Runner.Worker >/dev/null; then
    date +%s >"$work/last-job"
    continue
  fi
  last=$(cat "$work/last-job" 2>/dev/null || echo 0)
  if [ "$idle" -gt 0 ] && [ $(($(date +%s) - last)) -ge "$idle" ]; then
    echo "fly-runner: idle ${idle}s, stopping"
    # TERM, not INT: bash starts a background job with SIGINT ignored, and run.sh can't trap a
    # signal ignored on entry, so INT never reached the runner and the machine kept running.
    # run.sh traps TERM and stops the runner's process group. Exit within a minute either way:
    # the machine stops when this script ends.
    kill -TERM "$run" 2>/dev/null || true
    for _ in $(seq 60); do
      kill -0 "$run" 2>/dev/null || break
      sleep 1
    done
    exit 0
  fi
done
wait "$run"
