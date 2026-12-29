#!/usr/bin/env bash
# Runs a build step of a macOS job in a grant of the owner's build scheduler (`waaagh build run`), so CI on the
# owner's Mac and the builds running there share its cores. The steps name it as their shell:
#
#   shell: bash scripts/ci/mac-grant.sh {0}
#
# On a GitHub-hosted runner it only runs the step (`bash -e`, as Actions does). On the owner's Mac it asks for
# MAC_GRANT_CORES_MIN to MAC_GRANT_CORES_MAX cores at priority `review`: before the normal local builds, after a
# `red-main` one. A job never fails or hangs for want of a grant: with waaagh missing or down (its exit 69), or no
# grant in time (75), the step runs without one on MAC_GRANT_CORES_MIN cores. The waits of all of a job's steps together
# stay under MAC_GRANT_WAIT_SECONDS; the rest of the steps then ask for a second each. A step's own exit code is the
# script's, 69 and 75 included: the step's start leaves a mark, and only a step without one runs again.
# docs/development.md "Self-hosted macOS runners".
#
# Usage: bash scripts/ci/mac-grant.sh <step-script>
# Env:   RUNNER_ENVIRONMENT, RUNNER_TEMP, GITHUB_JOB, GITHUB_RUN_ID, GITHUB_REPOSITORY (Actions); SIMEE_CI_WAAAGH_DIR,
#        the owner's waaagh state directory (`self-hosted-mac.sh setup` writes it: the job has its own HOME);
#        CARGO_TARGET_DIR; WAAAGH_BIN (default waaagh), MAC_GRANT_WAIT_SECONDS (600), MAC_GRANT_CORES_MIN (4),
#        MAC_GRANT_CORES_MAX (8).
# shellcheck disable=SC2154 # RUNNER_TEMP comes from Actions, MAC_GRANT_SCRIPT from this script's own call below
set -euo pipefail

script=${1:?usage: mac-grant.sh <step-script>}

# Started by waaagh, in the grant: `waaagh build run --launcher` runs this script with the label `simee-ci`.
if [[ -n ${MAC_GRANT_STARTED:-} ]]; then
  step=$MAC_GRANT_SCRIPT
  date +%s >"$MAC_GRANT_STARTED"
  unset MAC_GRANT_STARTED MAC_GRANT_SCRIPT
  exec bash -e "$step"
fi

[[ ${RUNNER_ENVIRONMENT:-} == self-hosted ]] || exec bash -e "$script"

self=$(cd "$(dirname "$0")" && pwd)/${0##*/}
waaagh=${WAAAGH_BIN:-waaagh}
least=${MAC_GRANT_CORES_MIN:-4}
most=${MAC_GRANT_CORES_MAX:-8}
budget=${MAC_GRANT_WAIT_SECONDS:-600}
spent_file=$RUNNER_TEMP/mac-grant-waited
spent=$(cat "$spent_file" 2>/dev/null || echo 0)
left=$((budget - spent))
((left > 0)) || left=1

# The step without a grant, kept to the fewest cores it would have had with one.
without() { # why
  echo "::notice title=Mac build queue::$1: this step runs without a grant, on $least cores"
  export WAAAGH_BUILD_CORES=$least CARGO_BUILD_JOBS=$least NEXTEST_TEST_THREADS=$least RUST_TEST_THREADS=$least
  exec nice -n 5 bash -e "$script"
}

command -v "$waaagh" >/dev/null 2>&1 || without "waaagh is not installed"
[[ -n ${SIMEE_CI_WAAAGH_DIR:-} ]] || without "SIMEE_CI_WAAAGH_DIR is not set"

mark=$RUNNER_TEMP/mac-grant-started.$$
rm -f -- "$mark"
asked=$(date +%s)
code=0
MAC_GRANT_STARTED=$mark MAC_GRANT_SCRIPT=$script "$waaagh" build run \
  --state-dir "$SIMEE_CI_WAAAGH_DIR" --lane "simee-ci-${GITHUB_RUN_ID:-0}-${GITHUB_JOB:-job}-${RUNNER_NAME:-mac}" \
  --repo "${GITHUB_REPOSITORY:-auto-mobile-oss/simee}" --kind test --priority review \
  --cores-min "$least" --cores-max "$most" --serial-key "${CARGO_TARGET_DIR:-$PWD}" --wait "${left}s" \
  --launcher "$self" -- simee-ci || code=$?
started=false
now=$(date +%s)
if [[ -s $mark ]]; then
  started=true
  now=$(cat "$mark")
  rm -f -- "$mark"
fi
spent=$((spent + now - asked))
echo "$spent" >"$spent_file"
echo "mac-grant: waited $((now - asked)) s for the Mac's build queue ($spent s in this job)"
[[ $started == true ]] && exit "$code"
case $code in
  69) without "waaagh's daemon is not running" ;;
  75) without "no grant within $left s" ;;
  *) without "waaagh ended with $code before it started the step" ;;
esac
