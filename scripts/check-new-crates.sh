#!/usr/bin/env bash
# List the publishable workspace crates (`publish` not false, as scripts/publish.sh counts them)
# that crates.io has never heard of, and stop with the steps to take. crates.io's trusted
# publishing can't create a crate, so a crate's first version is published by hand and a trusted
# publisher is added to it before the release workflow can publish it (#1430). Run by
# scripts/release.sh before it opens the release PR, and by release.yml's `version` job.
#   scripts/check-new-crates.sh            # exit 1 when a crate is missing; 0 when none is, or
#                                          # when the index can't be asked (a warning: a dry run
#                                          # or release.sh offline isn't blocked)
#   scripts/check-new-crates.sh --strict   # also exit 1 when the index can't be asked: a real
#                                          # release must not go ahead unchecked (release.yml)
# SIMEE_CRATES_INDEX overrides the index URL (tests).
set -euo pipefail
strict=0
case "${1:-}" in
  --strict) strict=1 ;;
  "") ;;
  *)
    echo "usage: scripts/check-new-crates.sh [--strict]" >&2
    exit 2
    ;;
esac
cd "$(dirname "$0")/.."
index="${SIMEE_CRATES_INDEX:-https://index.crates.io}"

# crates.io sparse index path for a crate name.
index_path() {
  local n="$1"
  case ${#n} in
    1) echo "1/$n" ;;
    2) echo "2/$n" ;;
    3) echo "3/${n:0:1}/$n" ;;
    *) echo "${n:0:2}/${n:2:2}/$n" ;;
  esac
}

names="$(cargo metadata --no-deps --format-version 1 --locked | python3 -c '
import json, sys
for p in json.load(sys.stdin)["packages"]:
    if p["publish"] is None or p["publish"]:
        print(p["name"])
')"

missing=()
unknown=()
while read -r name; do
  [ -n "$name" ] || continue
  code="$(curl -sS -o /dev/null -w '%{http_code}' --max-time 20 "$index/$(index_path "$name")" 2>/dev/null)" || code=000
  case "$code" in
    200) ;;
    404) missing+=("$name") ;;
    *) unknown+=("$name") ;;
  esac
done <<<"$names"

if [ ${#unknown[@]} -gt 0 ]; then
  if [ "$strict" = 1 ]; then
    echo "error: could not ask the crates.io index about ${#unknown[@]} crate(s) (offline or the index is down): ${unknown[*]}; a release can't go ahead unchecked, rerun when the index answers" >&2
    exit 1
  fi
  echo "warning: could not ask the crates.io index about ${#unknown[@]} crate(s) (offline or the index is down): ${unknown[*]}" >&2
fi
if [ ${#missing[@]} -eq 0 ]; then
  echo "every publishable crate is on crates.io"
  exit 0
fi

{
  echo "These crates are not on crates.io yet, and trusted publishing can't create a crate:"
  printf '  %s\n' "${missing[@]}"
  cat <<'STEPS'

Before releasing:
  1. On crates.io, create an API token scoped to publish-new and publish-update, with the crate
     name pattern simee*, and a short expiry. Run `cargo login` with it (never paste it anywhere).
  2. From an up-to-date main checkout: `scripts/publish.sh --dry-run`, then `scripts/publish.sh`.
     crates.io rate-limits new crates: on HTTP 429, wait and rerun; it skips what is up.
  3. For each crate listed above, add a trusted publisher in its crates.io settings:
     repository auto-mobile-oss/simee, workflow release.yml, environment crates-io.
  4. Delete the token on crates.io and run `cargo logout`.
See docs/development.md "Releasing".
STEPS
} >&2
exit 1
