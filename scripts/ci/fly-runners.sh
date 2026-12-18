#!/usr/bin/env bash
# simee's Linux CI runners on Fly Machines (docs/development.md "Fly runners"): one machine per
# volume, each a GitHub Actions runner labeled `simee-fly` whose /work volume keeps build state
# between jobs. CI's fly-route job starts stopped machines; each stops itself after 10 idle
# minutes (ci/fly-runner/entrypoint.sh).
#
#   scripts/ci/fly-runners.sh image              # build and push the image; prints its reference
#   scripts/ci/fly-runners.sh add N [IMAGE]      # add N machines (each with a volume), registered
#   scripts/ci/fly-runners.sh update IMAGE       # move every machine to IMAGE (registration kept)
#   scripts/ci/fly-runners.sh start              # start every stopped machine
#   scripts/ci/fly-runners.sh list               # machines, their state and volumes
#
# Needs flyctl signed in to the app's organization and gh with admin on the repository (for the
# one-hour registration token). FLY_RUNNERS_APP, FLY_RUNNERS_REGION, FLY_RUNNERS_SIZE and
# FLY_RUNNERS_VOLUME_GB override the defaults below.
set -euo pipefail
app=${FLY_RUNNERS_APP:-simee-runners}
region=${FLY_RUNNERS_REGION:-iad}
size=${FLY_RUNNERS_SIZE:-performance-8x}
volume_gb=${FLY_RUNNERS_VOLUME_GB:-150}
repo=${FLY_RUNNERS_REPO:-auto-mobile-oss/simee}
here=$(cd "$(dirname "$0")/../.." && pwd)

machines_json() { flyctl machine list -a "$app" --json; }

image() {
  local label
  label=$(git -C "$here" rev-parse --short HEAD)-$(date +%Y%m%d%H%M)
  (cd "$here/ci/fly-runner" && flyctl deploy --build-only --push -a "$app" --image-label "$label" >&2)
  echo "registry.fly.io/$app:$label"
}

latest_image() {
  machines_json | python3 -I -c 'import json,sys; ms=json.load(sys.stdin); print(ms[0]["config"]["image"] if ms else "")'
}

add() {
  local n=${1:?add N [IMAGE]} img=${2:-} i vol token name
  [ -n "$img" ] || img=$(latest_image)
  [ -n "$img" ] || img=$(image)
  for ((i = 0; i < n; i++)); do
    vol=$(flyctl volumes create work -a "$app" -r "$region" -s "$volume_gb" --yes --json | python3 -I -c 'import json,sys; print(json.load(sys.stdin)["id"])')
    token=$(gh api -X POST "repos/$repo/actions/runners/registration-token" -q .token)
    name=runner-$vol
    # The token registers the runner on its first start and is useless an hour later; the
    # registration it makes lives on the volume.
    flyctl machine run "$img" -a "$app" -r "$region" --vm-size "$size" --name "$name" \
      --volume "$vol:/work" --restart no --detach \
      --env REGISTRATION_TOKEN="$token" --env RUNNER_REPO_URL="https://github.com/$repo" >&2
    echo "added $name ($vol)"
  done
}

update() {
  local img=${1:?update IMAGE} id
  for id in $(machines_json | python3 -I -c 'import json,sys; [print(m["id"]) for m in json.load(sys.stdin)]'); do
    flyctl machine update "$id" -a "$app" --image "$img" --yes --skip-start >&2 || flyctl machine update "$id" -a "$app" --image "$img" --yes >&2
  done
}

start() {
  # With FLY_API_TOKEN (CI's runner-scope job, the FLY_RUNNERS_TOKEN secret) through the Machines
  # API, so a hosted runner needs no flyctl; else with flyctl.
  local id api=https://api.machines.dev/v1/apps/$app/machines
  if [ -n "${FLY_API_TOKEN:-}" ]; then
    for id in $(curl -fsS --max-time 20 -H "Authorization: Bearer $FLY_API_TOKEN" "$api" |
      python3 -I -c 'import json,sys; [print(m["id"]) for m in json.load(sys.stdin) if m["state"] == "stopped"]'); do
      curl -fsS --max-time 20 -X POST -H "Authorization: Bearer $FLY_API_TOKEN" "$api/$id/start" >/dev/null &&
        echo "started $id" || echo "::warning::could not start Fly runner $id"
    done
    return 0
  fi
  for id in $(machines_json | python3 -I -c 'import json,sys; [print(m["id"]) for m in json.load(sys.stdin) if m["state"] == "stopped"]'); do
    flyctl machine start "$id" -a "$app" >&2 || true
  done
}

case ${1:-} in
  image) image ;;
  add)
    shift
    add "$@"
    ;;
  update)
    shift
    update "$@"
    ;;
  start) start ;;
  list) flyctl machine list -a "$app" ;;
  *)
    sed -n '2,15p' "$0" >&2
    exit 2
    ;;
esac
