#!/usr/bin/env bash
# needs: jq
# Main's Mac run starts at most once an hour (#5627). A merge starts post-merge-mac.yml, and its `scope` job runs this
# first: it waits until an hour after the last Mac job of that workflow on main started. The workflow's group keeps one
# run waiting and one pending, so an hour's merges end up in one or two runs. A schedule can't do this alone: GitHub
# started every scheduled run of this repository 5 to 11 hours late (19 to 28 December 2026).
#
# What it can't read is no reason to wait. Needs `actions: read` on the token.
#
# Usage: bash scripts/ci/mac-hour-wait.sh
# Env:   GITHUB_REPOSITORY, GITHUB_RUN_ID, GH_TOKEN, MAC_WORKFLOW (default post-merge-mac.yml), MAC_EVERY_SECONDS (3600),
#        SLEEP (default sleep, for the test).
set -uo pipefail
repo="${GITHUB_REPOSITORY:?}"
every="${MAC_EVERY_SECONDS:-3600}"
[[ $every =~ ^[0-9]+$ ]] || every=3600
# The last runs are enough: one that started no Mac job is followed by one that did, or the hour is long over.
runs="$(gh api "/repos/$repo/actions/workflows/${MAC_WORKFLOW:-post-merge-mac.yml}/runs?branch=main&per_page=8" \
  --jq '.workflow_runs[] | select(.event == "push" or .event == "schedule") | .id' 2>/dev/null)" || runs=
last=
while read -r id; do
  [[ $id =~ ^[0-9]+$ && $id != "${GITHUB_RUN_ID:-}" ]] || continue
  # A skipped job has a start too, and no runner.
  last="$(gh api "/repos/$repo/actions/runs/$id/jobs?per_page=50" 2>/dev/null |
    jq -r '[.jobs[] | select((.name | startswith("lint-test")) and (.runner_name // "") != "") | .started_at | fromdateiso8601] | min // empty' 2>/dev/null)" || last=
  [[ -z $last ]] || break
done <<<"$runs"
if [[ ! $last =~ ^[0-9]+$ ]]; then
  echo "mac-hour-wait: no Mac job of main in the last runs: not waiting"
  exit 0
fi
wait=$((last + every - $(date +%s)))
((wait <= every)) || wait=$every
if ((wait <= 0)); then
  echo "mac-hour-wait: main's last Mac job started more than $((every / 60)) minutes ago: not waiting"
  exit 0
fi
echo "mac-hour-wait: main's last Mac job started $(((every - wait) / 60)) minutes ago: waiting $(((wait + 59) / 60)) minutes"
"${SLEEP:-sleep}" "$wait"
