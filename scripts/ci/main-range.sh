#!/usr/bin/env bash
# needs: jq
# Writes what a push-to-main CI run covered to the run summary (stdout when GITHUB_STEP_SUMMARY is
# unset): the merges since the previous finished main run (main's runs coalesce, so one run covers
# several), that run's verdict, and the commands to bisect a red run. Advisory: it always exits 0.
#
# Usage: bash scripts/ci/main-range.sh
# Env:   GH_TOKEN (actions: read), GITHUB_REPOSITORY, GITHUB_SHA, GITHUB_RUN_ID,
#        NEEDS_JSON (`toJSON(needs)`: the failed jobs name the bisect commands),
#        GITHUB_SERVER_URL (default https://github.com), GITHUB_STEP_SUMMARY.
set -uo pipefail
repo=${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}
sha=${GITHUB_SHA:?GITHUB_SHA is not set}
run_id=${GITHUB_RUN_ID:?GITHUB_RUN_ID is not set}
server=${GITHUB_SERVER_URL:-https://github.com}
out=${GITHUB_STEP_SUMMARY:-/dev/stdout}

{
  echo "### Main run: merges covered"
  echo

  workflow_runs=$(gh api "/repos/$repo/actions/workflows/ci.yml/runs?branch=main&event=push&per_page=50" 2>/dev/null)
  prev=$(jq -r --argjson id "$run_id" '[.workflow_runs[] | select(.id < $id and (.conclusion == "success" or .conclusion == "failure"))] | sort_by(.id) | last // empty | "\(.head_sha) \(.conclusion) \(.html_url)"' <<<"${workflow_runs:-{\}}" 2>/dev/null)

  # An earlier run that is still going (or was cancelled) is not the base, but it checks part of
  # this range: say so rather than claim the whole range is new.
  open=$(jq -r --argjson id "$run_id" --arg base "${prev%% *}" '
    ([.workflow_runs[] | select(.id < $id and (.conclusion == "success" or .conclusion == "failure"))] | sort_by(.id) | last // {id: 0}).id as $b |
    [.workflow_runs[] | select(.id > $b and .id < $id and (.conclusion != "success" and .conclusion != "failure")) | "[\(.status) \(.conclusion // "")](\(.html_url))"] | join(", ")' <<<"${workflow_runs:-{\}}" 2>/dev/null)

  if [[ -z $prev ]]; then
    echo "No earlier finished main run was found, so the range is unknown. This run checked \`$sha\`."
  else
    read -r base verdict url <<<"$prev"
    echo "Previous finished main run: **$verdict** ([run]($url), \`${base:0:8}\`)."
    echo
    [[ -n $open ]] && {
      echo "Not finished or cancelled since then, so part of this range may also be in them: $open."
      echo
    }
    if [[ $base == "$sha" ]]; then
      echo "It ran this same commit: nothing new is covered."
    else
      compare=$(gh api "/repos/$repo/compare/$base...$sha" 2>/dev/null)
      n=$(jq -r '.total_commits // empty' <<<"${compare:-{\}}" 2>/dev/null)
      if [[ -z $n ]]; then
        echo "The commit list for \`${base:0:8}...${sha:0:8}\` could not be read."
      else
        echo "This run covers $n commit(s), [\`${base:0:8}...${sha:0:8}\`]($server/$repo/compare/$base...$sha):"
        echo
        jq -r --arg s "$server" --arg r "$repo" '.commits | reverse | .[:50][] |
          (.commit.message | split("\n")[0]) as $t |
          "- [`\(.sha[0:8])`](\($s)/\($r)/commit/\(.sha)) \($t | gsub("\\(#(?<n>[0-9]+)\\)$"; "([#\(.n)](\($s)/\($r)/pull/\(.n)))"))"' <<<"$compare"
        [[ $n -gt 50 ]] && echo "- ... and $((n - 50)) older commit(s)"
      fi
    fi
  fi

  failed=$(jq -r '[to_entries[] | select(.value.result == "failure") | .key | select(test("^[a-z0-9-]+$"))] | join(",")' <<<"${NEEDS_JSON:-{\}}" 2>/dev/null)
  echo
  echo "#### Bisecting"
  echo
  echo "Run one job at one commit, without a push (\`repository_dispatch\`, which needs only Contents write; docs/development.md \"Running one job at a commit\"):"
  echo
  echo '```sh'
  echo "scripts/ci/dispatch.sh ci ${failed:-<job>} <sha>"
  [[ -n ${base:-} && $base != "$sha" ]] && echo "scripts/ci/dispatch.sh ci ${failed:-<job>} $base   # the previous run's commit"
  echo '```'
} >>"$out"
exit 0
