#!/usr/bin/env bash
# Sourced by nightly-red-issue.sh and main-red-issue.sh: names the first failing step of a run
# from the jobs API answer (`jq -s '[.[].jobs[]]'` over `gh api --paginate .../jobs`). Needs jq.

# first_failing_step JOBS_JSON [JOB]: the lowest-numbered failed step of job JOB (of the first
# failed job when JOB is empty; a matrix job `JOB (half)` counts as JOB), as markdown; empty when no job failed or JOB isn't in the run.
first_failing_step() {
  jq -r --arg job "${2:-}" '
    def failed: .conclusion == "failure";
    # A matrix job is named `JOB (value)`: its failed half first, else its first.
    [.[] | select(.name == $job or (.name | startswith($job + " (")))] as $all
    | (([$all[] | select(failed)] | first) // ($all | first)) as $named
    | (if $job != "" then $named else ([.[] | select(failed)] | first) end) as $j
    | ( [($j.steps // [])[] | select(failed)] | sort_by(.number) | first | .name ) as $s
    | if $j == null then empty
      elif $s != null then "step `\($s)` of job `\($j.name)`"
      else "job `\($j.name)` (no step failed: the runner may have been lost)" end
  ' <<<"$1"
}

# first_failing_job_id JOBS_JSON: the id of the first failed job, empty when none failed.
first_failing_job_id() {
  jq -r '[.[] | select(.conclusion == "failure")] | first | .id // empty' <<<"$1"
}
