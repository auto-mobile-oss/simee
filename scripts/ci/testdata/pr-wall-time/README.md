# Saved Actions responses for `pr-wall-time.py`

Real answers of this public repository's Actions API, saved 2026-12-12 for `scripts/test-pr-wall-time.sh`:

```sh
gh api 'repos/auto-mobile-oss/simee/actions/workflows/ci.yml/runs?event=pull_request&status=success&per_page=4' \
  > runs.json   # then kept the workflow_runs array
gh api 'repos/auto-mobile-oss/simee/actions/runs/<id>/jobs?filter=latest&per_page=100' > jobs-<id>.json
```

Runs 48923482322, 48923418885, 48922928152 and 48922895305. To keep the files small, `runs.json` lost
`repository`, `head_repository`, the actors, `head_commit`, `pull_requests` and `referenced_workflows`, and each
job lost `steps` and `labels`; nothing the script reads was touched. The runs include skipped jobs
(`lint-intel`, `emu-release`, `ondevice-android`, `nightly-red`, `cache-usage`).
