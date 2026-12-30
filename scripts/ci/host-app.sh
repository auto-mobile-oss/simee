#!/usr/bin/env bash
# needs: curl, unzip, sha1sum, a C compiler, cargo, and an Android SDK whose folder can be written (ANDROID_HOME)
# simee's own Playground app on host ART, end to end, on a hosted Linux runner (#4487).
#
# The app runs confined (Landlock and seccomp, docs/host-app.md "The sandbox"): the job fails on a kernel that can't, since the
# sandbox's own tests would otherwise say "skipped" and pass. `install` runs no app, so it needs none.
# Only for an APK built from this repository, and only where no secret is left: `run` refuses to start beside one.
#
#   scripts/ci/host-app.sh start       `prepare` in the background, its output kept
#   scripts/ci/host-app.sh prepare     compile the tests, fetch and install what a run needs; starts no app
#   scripts/ci/host-app.sh wait        wait for `start`'s, print its output and fail if it failed
#   scripts/ci/host-app.sh forget-key  end Bazel and delete each file that holds the remote cache's key
#   scripts/ci/host-app.sh run APK     run the tests with that APK
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

# API 36's x86_64 image, whose framework matches the Linux runtime (Android 16). The SHA-1 is the one Google's manifest publishes
# (sys-img/android/sys-img2-3.xml). Under the Android SDK License: never in the Actions cache.
image_url=https://dl.google.com/android/repository/sys-img/android/x86_64-36_r02.zip
image_sha1=829c076e8ff448a336097ae25a355b495ba36e2c
pins=crates/emu-sdk/src/hostart.rs

sdk=${ANDROID_HOME:?"the folder of an SDK"}
# `linux`'s features and profile over the whole workspace, so its cache entry's builds are the ones this uses.
test=(cargo test --locked --workspace --features "simee/openh264,simee/hevc,simee/vp9,simee/av1" --profile ci --test e2e_host_app)
# The sandbox's own tests. Alone, their package's dependencies get fewer features than above, so this is a compile of its own.
sandbox=(cargo test --locked --profile ci -p simee-emu-hostart --lib)

die() {
  echo "::error::host-app: $*"
  exit 1
}

get() { curl -fsSL --retry 5 --retry-all-errors --max-time 600 -o "$2" "$1"; }

image() {
  local to="$sdk/system-images/android-36/default/x86_64" zip="$sdk/.downloads/host-app-image.zip"
  # Each step says itself that it failed: `timed` runs this where `set -e` is off.
  get "$image_url" "$zip" || die "the system image didn't download"
  [[ $(sha1sum "$zip") == "$image_sha1 "* ]] || die "the system image isn't the one Google published"
  { mkdir -p "$to" && unzip -qjo "$zip" x86_64/system.img -d "$to" && rm -f "$zip"; } || die "the system image didn't unpack"
}

# A pin of hostart.rs, fetched to where `--install` looks for a finished download; the install checks its size and SHA-256.
pinned() {
  local url sha
  url=$(sed -n "/^pub const $1: Pinned/,/^};/s/.*url: \"\(.*\)\",/\1/p" "$pins")
  sha=$(sed -n "/^pub const $1: Pinned/,/^};/s/.*sha256: \"\(.*\)\",/\1/p" "$pins")
  [[ $url == https://* && ${#sha} == 64 ]] || die "no pin $1 in $pins"
  # The runtime's pin names a release that doesn't exist until its archive is published (emu-sdk's `unreleased`).
  [[ $url != */NOT-RELEASED/* ]] || die "$1 is still a placeholder in $pins: its release isn't published"
  get "$url" "$sdk/.downloads/${sha:0:16}-${url##*/}.part"
}

# TEMPORARY (#5706): the Linux runtime has no release yet, so take its archive from the workflow artifact of the public repository's
# run that made it (host-art's pull request 4), with this job's own token (GH_TOKEN, set on the step that starts `prepare` alone), check it against the size and
# SHA-256 pinned in hostart.rs and unpack it where the install looks first. Reverted before the pull request is ready.
artifact_runtime() {
  local sha size release dir work
  sha=$(sed -n "/^pub const RUNTIME_LINUX: Pinned/,/^};/s/.*sha256: \"\(.*\)\",/\1/p" "$pins")
  size=$(sed -n "/^pub const RUNTIME_LINUX: Pinned/,/^};/s/.*size: \([0-9_]*\),/\1/p" "$pins")
  size=${size//_/}
  release=$(sed -n '/^pub static LINUX_X86_64: Build/,/^};/s/.*release: "\(.*\)",/\1/p' crates/sim-core/src/host_art.rs)
  [[ ${#sha} == 64 && $size =~ ^[0-9]+$ && -n $release ]] || die "no runtime pin to check the artifact against"
  work=$(mktemp -d)
  gh run download 52671114041 --repo auto-mobile-oss/host-art --name "$release-linux-x86_64" --dir "$work" || die "the runtime's workflow artifact didn't download"
  local archive=$work/$release-linux-x86_64.tar.gz
  [[ $(stat -c %s "$archive") == "$size" ]] || die "the runtime artifact's size isn't the pinned $size"
  [[ $(sha256sum "$archive") == "$sha "* ]] || die "the runtime artifact isn't the pinned archive"
  dir=$sdk/simee/host-art/$release
  mkdir -p "$dir"
  tar -xzf "$archive" -C "$dir" --strip-components=1 || die "the runtime artifact didn't unpack"
  rm -rf "$work"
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
  timed runtime artifact_runtime &
  pids+=($!)
  timed layoutlib pinned LAYOUTLIB_LINUX &
  pids+=($!)
  for i in "${!pids[@]}"; do wait "${pids[i]}" || failed+=("${names[i]}"); done
  ((${#failed[@]} == 0)) || die "failed: ${failed[*]}"
  # Neither needs the other. The install runs no cargo, so it doesn't wait for this one's lock.
  timed "compile of the sandbox's tests" "${sandbox[@]}" --no-run &
  i=$!
  # Builds emu, then fetches: after the compile above on cargo's lock, beside the install.
  timed renderer renderer &
  local r=$!
  # In a shell of its own, as a failed install ends its shell and the compile must be waited for all the same.
  timed install install &
  wait $! || failed+=(install)
  wait "$i" || failed+=("the sandbox's tests")
  wait "$r" || failed+=(renderer)
  ((${#failed[@]} == 0)) || die "failed: ${failed[*]}"
}

# simee's own Android renderer (ANGLE on SwiftShader), which `host_app`'s OpenGL tests need and which runs in the sandbox (#5841): the
# repository's own `emu -provision-renderer`, whose downloads are pinned and checked by emu-sdk. About 350 MB for Google's emulator
# package, of which the renderer's libraries are kept, and 24 MB for simee's gfxstream and lavapipe. The license is accepted here: CI has
# no terminal to ask at.
renderer() {
  cargo build --locked --profile ci -p simee-emu || die "emu didn't build"
  ANDROID_SDK_ROOT=$sdk SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 target/ci/emu -provision-renderer || die "the renderer didn't install"
  [[ -n $(find "$sdk/simee/renderer" -path '*/gles_angle/libGLESv2.so' -print -quit 2>/dev/null) ]] || die "no ANGLE in the renderer"
}

# An APK with nothing in it: `host-app` installs the runtime and builds what each run shares, then finds no app to start.
install() {
  local dir out
  dir=$(mktemp -d)
  # An empty zip is its end record alone.
  printf 'PK\005\006' >"$dir/empty.apk"
  head -c 18 /dev/zero >>"$dir/empty.apk"
  if out=$(target/ci/simee host-app "$dir/empty.apk" --no-sandbox --install --json 2>&1); then die "an empty APK started: $out"; fi
  rm -rf "$dir"
  [[ -n $(find "$sdk/simee/host-art/framework" -type f -print -quit 2>/dev/null) ]] || die "nothing was installed: $out"
}

log=${RUNNER_TEMP:-/tmp}/host-app-prepare.log

start() {
  rm -f "$log.rc"
  # Made here, not by the shell below: `wait` takes a missing file for no start at all, and may come first.
  : >"$log"
  nohup bash -c '"$0" prepare >"$1" 2>&1; echo $? >"$1.rc"' "scripts/ci/host-app.sh" "$log" >/dev/null 2>&1 </dev/null &
}

wait_for_it() {
  [[ -e $log ]] || die "it was never started"
  local i
  for ((i = 0; i < 1200; i++)); do
    [[ -s $log.rc ]] && break
    sleep 0.5
  done
  cat "$log"
  [[ -s $log.rc ]] || die "compiling and fetching didn't end"
  [[ $(<"$log.rc") == 0 ]] || die "compiling and fetching failed"
}

# Bazel's output base, from the link it leaves here: asking Bazel would start a server, and a new java.log.
output_base() {
  local out
  out=$(readlink bazel-out) || return 0
  echo "${out%/execroot/*}"
}

# The key is a request header, which Bazel's server writes to java.log (it is still there after a shutdown) and
# `--announce_rc` to command.log.
key_files() {
  local base
  base=$(output_base)
  [[ ! -e user.bazelrc ]] || echo user.bazelrc
  [[ -z $base ]] || find "$base" -maxdepth 1 \( -name 'java.log*' -o -name command.log \)
  # And of any other server this user had.
  find "$HOME/.cache/bazel" -maxdepth 3 \( -name 'java.log*' -o -name command.log \) 2>/dev/null || true
}

forget_key() {
  local f
  bazel shutdown
  key_files | while IFS= read -r f; do rm -f "$f"; done
  [[ -z $(key_files) ]] || die "files that may hold the key are still there: $(key_files | tr '\n' ' ')"
}

trial() {
  local apk=$1 images=$sdk/simee/host-art/host-app/boot-image i out
  for mode in with without; do
    [[ $mode == without ]] && mv "$images" "$images.aside"
    for i in 1 2 3 4 5; do
      out=$(target/ci/simee host-app "$apk" --json --step observe 2>&1) || true
      echo "trial: $mode image: $(grep -m1 '"start_ms"' <<<"$out" | tr -d ' ') $(grep -m1 '"boot_image"' <<<"$out" | tr -d ' ')"
    done
  done
  mv "$images.aside" "$images"
}

run() {
  local apk=${1:-} log left
  [[ -s $apk ]] || die "no APK at '$apk'"
  # The app runs unconfined: nothing it could read may hold a secret.
  left=$(key_files)
  [[ -z $left ]] || die "files that may hold the remote cache's key are still there: ${left//$'\n'/ }"
  [[ ! -e $HOME/.config/simee/grotz.bazelrc ]] || die "this user has grotz's key: ~/.config/simee/grotz.bazelrc"
  ! pgrep -f 'A-server\.jar' >/dev/null || die "Bazel's server, which has the key in memory, still runs"
  local name
  for name in GH_TOKEN GITHUB_TOKEN GROTZ_KEY; do [[ -z ${!name:-} ]] || die "$name is set"; done
  log=$(mktemp)
  # The sandbox's own tests, on this kernel, then the Playground in it.
  SIMEE_REQUIRE_SANDBOX=1 timed sandbox "${sandbox[@]}" sandbox -- --nocapture 2>&1 | tee "$log"
  SIMEE_REQUIRE_SANDBOX=1 SIMEE_E2E_HOST_APP=$(realpath "$apk") timed tests "${test[@]}" -- --include-ignored --nocapture 2>&1 | tee -a "$log"
  # TEMPORARY: a rough trial of start_ms with the boot image and without it (the folder moved aside), on the sample the tests used.
  trial "$apk" || true
  # A test that finds something missing says so and passes: here that is a failure.
  ! grep -q skipped: "$log" || die "a test skipped itself: $(grep -m 1 skipped: "$log")"
  grep -Eq '^test result: ok\. [1-9][0-9]* passed' "$log" || die "no test ran"
}

case ${1:-} in
  start) start ;;
  prepare) prepare ;;
  wait) wait_for_it ;;
  forget-key) forget_key ;;
  run) run "${2:-}" ;;
  *)
    sed -n 's/^#   //p' "${BASH_SOURCE[0]}" >&2
    exit 2
    ;;
esac
