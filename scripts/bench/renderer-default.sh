#!/usr/bin/env bash
# Is simee's gfxstream build right as emu's default on Apple silicon (#2102; it is since 2026-12-26)? One command: Google's
# SDK prebuilt renderer against the fork's build, same AVDs, host and day, arms interleaved.
#
#   scripts/bench/renderer-default.sh --fork PATH [--google LIB64] [--api "30 33 35 36"] [--burn N]
#                                     [--port N] [--dry-run] [--rounds N] [--quick] [--out DIR]
#
# --fork PATH     our build: a release's gfxstream-backend-<tag>-macos-arm64.tar.gz, or a directory
#                 holding lib64/libgfxstream_backend.dylib (an unpacked archive, or
#                 <sdk>/simee/renderer-fork/<tag>)
# --google LIB64  Google's (default: the one emu loads with SIMEE_RENDERER_SOURCE=prebuilt, the newer of the SDK's
#                 emulator/lib64 and <sdk>/simee/renderer/current/lib64)
# --api LEVELS    default 30, 33 and 36, which the answer needs, and 35, where emu picks KosmicKrisp
#                 instead of MoltenVK, when its image is installed
# --rounds N      default 5: few enough for a night, enough that one odd boot doesn't decide
# --burn N        CPU burners of the loaded pass (default: the CPU count)
# --dry-run       unpack, lay the fork over Google's lib64, print the versions and every command of
#                 the run, and stop: nothing is built, created or booted
#
# The measuring is renderers.sh --deep (its header says what each round does); this script makes
# the fork's lib64 (renderer-compare.sh overlay: Google's with one library replaced, as emu-sdk
# installs it), records both builds, keeps the Mac awake, then prints summarize.py check's verdict
# on each result and renderer-default.py's on the question. Each arm's turn in each round passes
# quiet.sh first and waits for it up to BENCH_QUIET_WAIT s (1800 here).
#
# The fork's lib64 has no Pkg.Revision beside it, as an installed fork has none. emu composes with GL,
# which API 30 to 34 phones need, only on a fork build it knows (FORK_BUILDS in
# crates/emu-gfxstream/src/lib.rs, which always has the pinned release). On another build those
# guests run on Vulkan composition, and the run says so: "emu composes as the guest's GLES needs"
# fails on the fork alone. A release without a row there gets a NOTE before anything runs.
#
# Needs an Apple silicon Mac, ffmpeg, javac, build-tools and a platform (android-decode-check.sh), and
# the google_apis arm64-v8a images of every --api: nothing is downloaded, a missing one is refused
# (35 by default: left out, and said). Ctrl-C and `kill <pid>` stop the device and the burners
# first, then exit (130, 143); the finished rounds are kept.
# Results: <out>/renderer-default-<time>/. Exit status: 0 the fork holds up, 1 it doesn't, 5 this
# run can't say, 4 the host never got quiet (the rounds before are kept), 2 or 3 it can't run here.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
fork=""
google=""
apis=""
burn=$(ncpu)
port=5700
dry=0
BENCH_ROUNDS=5
while [ $# -gt 0 ]; do
  case $1 in
    --fork | --google | --api | --burn | --port)
      [ $# -ge 2 ] || bench_die "$1 needs a value"
      case $1 in
        --fork) fork=$2 ;;
        --google) google=$2 ;;
        --api) apis=$2 ;;
        --burn) burn=$2 ;;
        --port) port=$2 ;;
        *) ;;
      esac
      shift 2
      ;;
    --dry-run)
      dry=1
      shift
      ;;
    --load) bench_die "--load measures the whole run on a busy host; --burn sets the loaded pass" ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
case $BENCH_ROUNDS in '' | *[!0-9]* | 0) bench_die "--rounds $BENCH_ROUNDS: a whole number, 1 or more" ;; *) ;; esac
[ -n "$fork" ] || bench_die "--fork PATH is required (a release archive or a directory with lib64)"
backend=libgfxstream_backend.dylib
[ -f "$fork" ] || [ -f "$fork/lib64/$backend" ] || bench_die "$fork is neither an archive nor a directory with lib64/$backend"
sdk=${ANDROID_HOME:-$HOME/Library/Android/sdk}
image() { echo "$sdk/system-images/android-$1/google_apis/arm64-v8a/system.img"; }
left_out=""
if [ -z "$apis" ]; then
  apis="30 33 35 36"
  if [ ! -f "$(image 35)" ]; then
    apis="30 33 36"
    left_out=" API 35 left out: no image (emu -provision 35 -tag google_apis -no-renderer)."
  fi
fi

revision() { # LIB64: Pkg.Revision of the package it came from
  cat "$1/../renderer.properties" "$1/../source.properties" 2>/dev/null | sed -n 's/^Pkg.Revision *= *//p' | head -1
}
if [ -z "$google" ]; then
  # emu_sdk::renderer::choose_pinned: simee's copy only when it is newer than the SDK's.
  a=$sdk/emulator/lib64 b=$sdk/simee/renderer/current/lib64
  if [ ! -f "$a/$backend" ]; then
    google=$b
  elif [ ! -f "$b/$backend" ] || [ "$(printf '%s\n%s\n' "$(revision "$a")" "$(revision "$b")" | sort -V | tail -1)" = "$(revision "$a")" ]; then
    google=$a
  else google=$b; fi
fi
[ -f "$google/$backend" ] || bench_die "no Google renderer at $google (emu -provision-renderer installs one, or --google)"
google=$(cd "$google" && pwd -P)

# Everything the run would miss hours in, first.
missing=""
for v in $apis; do
  [ -f "$(image "$v")" ] ||
    missing="$missing
  API $v: emu -provision $v -tag google_apis -no-renderer"
done
if [ "$dry" = 0 ]; then
  if [ "$(uname -s)" != Darwin ] || [ "$(uname -m)" != arm64 ]; then bench_skip "the question is about Apple silicon Macs"; fi
  for t in ffmpeg javac footprint timeout; do command -v "$t" >/dev/null 2>&1 || bench_skip "needs $t"; done
  [ -z "$missing" ] || bench_die "images not installed (install them, or leave them out with --api):$missing"
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/renderer-default.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT TERM
src=$fork
if [ -f "$fork" ]; then
  mkdir "$work/archive"
  tar -xzf "$fork" -C "$work/archive" || bench_die "can't unpack $fork"
  # The archive holds one directory, or lib64 itself.
  src=$(find "$work/archive" -maxdepth 3 -path "*/lib64/$backend" | head -1)
  [ -n "$src" ] || bench_die "$fork has no lib64/$backend"
  src=$(dirname "$(dirname "$src")")
fi
"$BENCH_DIR/renderer-compare.sh" overlay "$google" "$src" "$work/fork" >&2 || exit 2
fork_lib64=$work/fork/lib64

sha() { shasum -a 256 "$1/$backend" | cut -c1-16; }
fork_version() {
  python3 -I -c '
import json, sys
b = json.load(open(sys.argv[1]))
print(b.get("version", "?"), "commit", str(b.get("commit", "?"))[:12], "upstream", str(b.get("upstream_base", "?"))[:12])' "$src/BUILD-INFO.json" 2>/dev/null ||
    sed -n 's/^Fork.Release=//p' "$src/fork.properties" 2>/dev/null
}
v=$(fork_version)
versions="Google prebuilt: r$(revision "$google"), sha256 $(sha "$google"); simee fork: ${v:-version unknown}, sha256 $(sha "$fork_lib64"), over the same lib64.$left_out"
[ "$(sha "$google")" != "$(sha "$fork_lib64")" ] || bench_die "both arms are the same library ($(sha "$google"))"

out=$BENCH_OUT/renderer-default-$(date +%Y%m%d-%H%M%S)
args=(--deep --arms "google fork" --ref google --lib64 "$google" --fork-lib64 "$fork_lib64" --api "$apis"
  --rounds "$BENCH_ROUNDS" --burn "$burn" --port "$port" --out "$out" --note "$versions")
[ "$BENCH_QUICK" = 1 ] && args+=(--quick)
[ "$BENCH_QUIET_GATE" = 0 ] && args+=(--no-quiet-gate)
echo "$versions"
grep -qF "release: \"${v%% *}\"" "$BENCH_REPO/crates/emu-gfxstream/src/lib.rs" ||
  echo "NOTE: ${v:-this fork build} is not in FORK_BUILDS (crates/emu-gfxstream/src/lib.rs): API 30 to 34 will compose with Vulkan on it and fail the run"
if [ "$dry" = 1 ]; then
  [ -z "$missing" ] || echo "NOT INSTALLED, the run would refuse:$missing"
  echo "caffeinate -i -s -w <this script>"
  printf 'scripts/bench/renderers.sh'
  printf ' %q' "${args[@]}"
  echo
  "$BENCH_DIR/renderers.sh" "${args[@]}" --dry-run || exit $?
  echo "python3 -I scripts/bench/summarize.py check $out/*.host.json"
  echo "python3 -I scripts/bench/renderer-default.py $out/*.json"
  exit 0
fi

mkdir -p "$out"
caffeinate -i -s -w $$ &
# In the background, so a signal to this script is acted on at once and not when the run is over.
# renderers.sh gets a process group of its own: stop passes the signal to what it is waiting for too
# (a sleep, the gate). Python because a background job starts with SIGINT ignored, which bash can't
# undo. tee ignores both signals: it has to outlive renderers.sh's cleanup, whose output it reads.
tee=""
# shellcheck disable=SC2329 # the traps below call it
stop() { # EXIT_STATUS
  trap '' INT TERM
  if [ -n "$tee" ]; then
    echo "stopping the run, its device and its burners" >&2
    # $! is renderers.sh, the last job, unless the signal came before it was started.
    if [ "$!" != "$tee" ]; then
      kill -INT -- "-$!" 2>/dev/null || kill -TERM "$!" 2>/dev/null
      wait "$!"
    else kill -KILL "$tee"; fi
    wait "$tee"
  fi
  exit "$1"
}
trap 'stop 130' INT
trap 'stop 143' TERM
mkfifo "$work/log"
(
  trap '' INT TERM
  exec tee "$out/run.log"
) <"$work/log" &
tee=$!
BENCH_QUIET_WAIT=${BENCH_QUIET_WAIT:-1800} python3 -I -c 'import os, signal, sys
signal.signal(signal.SIGINT, signal.SIG_DFL)
os.setpgid(0, 0)
os.execv(sys.argv[1], sys.argv[1:])' "$BENCH_DIR/renderers.sh" "${args[@]}" >"$work/log" 2>&1 &
wait $!
status=$?
wait "$tee"
tee=""
results=("$out"/renderers-*.host.json)
[ -f "${results[0]}" ] || exit "$status"
echo
python3 -I "$BENCH_DIR/summarize.py" check "${results[@]}" | tee "$out/check.txt"
echo
python3 -I "$BENCH_DIR/renderer-default.py" "$out"/renderers-*.json | tee "$out/verdict.txt"
verdict=${PIPESTATUS[0]}
echo "results, shots and the log: $out"
[ "$status" = 0 ] || exit "$status"
exit "$verdict"
