#!/usr/bin/env bash
# needs: curl, unzip, sha1sum, a C compiler, cargo, and an Android SDK whose folder can be written (ANDROID_HOME)
# simee's own Playground app on host ART, end to end, on a hosted Linux runner (#4487).
#
# It doesn't test the sandbox: Linux has none yet, so the app runs as this user (`--no-sandbox`, docs/host-app.md).
# Only for an APK built from this repository, and only where no secret is left: `run` refuses to start beside one.
#
#   scripts/ci/host-app.sh prepare     compile the test and fetch what a run needs, side by side
#   scripts/ci/host-app.sh run APK     install the runtime and run the tests with that APK
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

# API 35's x86_64 image, whose framework matches the Linux runtime. The SHA-1 is the one Google's manifest publishes
# (sys-img/android/sys-img2-3.xml). Under the Android SDK License: never in the Actions cache.
image_url=https://dl.google.com/android/repository/sys-img/android/x86_64-35_r02.zip
image_sha1=2d857d170c0d1b827149565da34b3383e5306f7f
pins=crates/emu-sdk/src/hostart.rs

sdk=${ANDROID_HOME:?"the folder of an SDK"}
# `linux`'s features and profile over the whole workspace, so its cache entry's builds are the ones this uses.
test=(cargo test --locked --workspace --features "simee/openh264,simee/hevc,simee/vp9,simee/av1" --profile ci --test e2e_host_app)

die() {
  echo "::error::host-app: $*"
  exit 1
}

get() { curl -fsSL --retry 5 --retry-all-errors --max-time 600 -o "$2" "$1"; }

image() {
  local to="$sdk/system-images/android-35/default/x86_64" zip="$sdk/.downloads/host-app-image.zip"
  get "$image_url" "$zip"
  sha1sum -c --quiet <<<"$image_sha1  $zip" || die "the system image isn't the one Google published"
  mkdir -p "$to"
  unzip -qjo "$zip" x86_64/system.img -d "$to"
  rm -f "$zip"
}

# A pin of hostart.rs, fetched to where `--install` looks for a finished download; the install checks its size and SHA-256.
pinned() {
  local url sha
  url=$(sed -n "/^pub const $1: Pinned/,/^};/s/.*url: \"\(.*\)\",/\1/p" "$pins")
  sha=$(sed -n "/^pub const $1: Pinned/,/^};/s/.*sha256: \"\(.*\)\",/\1/p" "$pins")
  [[ $url == https://* && ${#sha} == 64 ]] || die "no pin $1 in $pins"
  get "$url" "$sdk/.downloads/${sha:0:16}-${url##*/}.part"
}

timed() {
  local name=$1 from=$SECONDS
  shift
  "$@" || return
  echo "host-app: $name took $((SECONDS - from)) s" >&2
}

prepare() {
  mkdir -p "$sdk/.downloads"
  local names=(compile image runtime layoutlib) pids=() i failed=()
  timed compile "${test[@]}" --no-run &
  pids+=($!)
  timed image image &
  pids+=($!)
  timed runtime pinned RUNTIME &
  pids+=($!)
  timed layoutlib pinned LAYOUTLIB &
  pids+=($!)
  for i in "${!pids[@]}"; do wait "${pids[i]}" || failed+=("${names[i]}"); done
  ((${#failed[@]} == 0)) || die "failed: ${failed[*]}"
}

run() {
  local apk=${1:-} log
  [[ -s $apk ]] || die "no APK at '$apk'"
  # The app runs unconfined: nothing it could read may hold a secret.
  [[ ! -e user.bazelrc ]] || die "user.bazelrc (the remote cache's key) is still there"
  local name
  for name in GH_TOKEN GITHUB_TOKEN GROTZ_KEY; do [[ -z ${!name:-} ]] || die "$name is set"; done
  timed install target/ci/simee host-app "$apk" --no-sandbox --install --step observe --json >/dev/null
  log=$(mktemp)
  SIMEE_E2E_HOST_APP=$(realpath "$apk") timed tests "${test[@]}" -- --include-ignored --nocapture 2>&1 | tee "$log"
  # A test that finds something missing says so and passes: here that is a failure.
  ! grep -q skipped: "$log" || die "a test skipped itself: $(grep -m 1 skipped: "$log")"
  grep -Eq '^test result: ok\. [1-9][0-9]* passed' "$log" || die "no test ran"
}

case ${1:-} in
  prepare) prepare ;;
  run) run "${2:-}" ;;
  *)
    sed -n 's/^#   //p' "${BASH_SOURCE[0]}" >&2
    exit 2
    ;;
esac
