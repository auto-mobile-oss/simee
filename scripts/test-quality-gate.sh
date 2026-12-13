#!/usr/bin/env bash
# Tests for scripts/media/quality-gate.sh on small synthetic videos (lossless FFV1 for the frame
# checks, a lossy mpeg4 re-encode for the encoder mode). Skips when ffmpeg is not installed.
#
#   bash scripts/test-quality-gate.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
gate="$here/media/quality-gate.sh"
if ! command -v ffmpeg >/dev/null 2>&1; then
  echo "skip quality-gate test: ffmpeg not installed"
  exit 0
fi
work=$(mktemp -d "${TMPDIR:-/tmp}/test-quality-gate.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
ff() { ffmpeg -nostdin -v error -y "$@"; }
src="testsrc2=size=160x120:rate=10:duration=2,format=yuv420p"

ff -f lavfi -i "$src" -pix_fmt yuv420p -c:v ffv1 "$work/ref.mkv"
cp "$work/ref.mkv" "$work/same.mkv"
ff -f lavfi -i "$src" -vf "drawbox=x=0:y=0:w=80:h=60:color=red:t=fill:enable='eq(n,7)'" -c:v ffv1 "$work/one-frame.mkv"
ff -f lavfi -i "$src" -vf "noise=all_strength=80:all_flags=t" -c:v ffv1 "$work/noisy.mkv"
ff -f lavfi -i "sine=duration=1" "$work/audio.wav"
have_x264=0
if [[ $(ffmpeg -hide_banner -encoders 2>/dev/null) == *" libx264 "* ]]; then
  have_x264=1
  ff -i "$work/ref.mkv" -c:v libx264 -crf 8 "$work/fine.mp4"
else
  echo "skip the encoder-change cases that need libx264: this ffmpeg has none"
fi
# -vsync was replaced by -fps_mode in ffmpeg 5.1 and removed later.
passthru="-fps_mode passthrough"
[[ $(ffmpeg -hide_banner -h full 2>/dev/null) == *fps_mode* ]] || passthru="-vsync 0"
# shellcheck disable=SC2086 # the option is two words
ff -i "$work/ref.mkv" -c:v ffv1 -vf "select='lt(n,15)'" $passthru "$work/short.mkv"

# expect <description> <0|1 exit status wanted> <output pattern> <gate args...>
expect() {
  local desc=$1 want=$2 pat=$3 out rc
  shift 3
  out=$(bash "$gate" "$@" 2>&1)
  rc=$?
  if ((rc == want)) && grep -q -- "$pat" <<<"$out"; then
    echo "ok   $desc"
  else
    echo "FAIL $desc: exit $rc (wanted $want), pattern '$pat'"
    printf '%s\n' "${out//$'\n'/$'\n'     }"
    fails=$((fails + 1))
  fi
}

expect "identical frames pass" 0 "all 20 frames identical" "$work/ref.mkv" "$work/same.mkv"
expect "one altered frame fails" 1 "1 of 20 frames differ; first at frame index 7" "$work/ref.mkv" "$work/one-frame.mkv"
expect "a different frame count fails" 1 "frame count differs" "$work/ref.mkv" "$work/short.mkv"
if ((have_x264)); then
  expect "a lossy re-encode fails the identity gate" 1 "frames differ" "$work/ref.mkv" "$work/fine.mp4"
  expect "a fine encoder change passes SSIM" 0 "SSIM .* >= 0.995" --mode encoder "$work/ref.mkv" "$work/fine.mp4"
  expect "a raised floor fails a fine encode" 1 "is below 1.1" --mode encoder --ssim-floor 1.1 "$work/ref.mkv" "$work/fine.mp4"
  if [[ $(ffmpeg -hide_banner -filters 2>/dev/null) == *" libvmaf "* ]]; then
    expect "VMAF is checked where libvmaf exists" 0 "VMAF .* >= 98" --mode encoder "$work/ref.mkv" "$work/fine.mp4"
  else
    expect "VMAF is named as skipped without libvmaf" 0 "VMAF skipped" --mode encoder "$work/ref.mkv" "$work/fine.mp4"
  fi
fi
expect "a truncated render fails encoder mode on the frame count" 1 "frame count differs" --mode encoder "$work/ref.mkv" "$work/short.mkv"
expect "a file with no video stream fails with a reason" 1 "could not decode candidate" "$work/ref.mkv" "$work/audio.wav"
expect "a low SSIM fails" 1 "SSIM .* is below 0.995" --mode encoder "$work/ref.mkv" "$work/noisy.mkv"
expect "a missing file is a usage error" 2 "is not a file" "$work/ref.mkv" "$work/none.mkv"

summary="$work/summary.md"
bash "$gate" --summary "$summary" "$work/ref.mkv" "$work/same.mkv" >/dev/null
bash "$gate" --summary "$summary" "$work/ref.mkv" "$work/one-frame.mkv" >/dev/null
if grep -q "framemd5 reference" "$summary" && grep -q "Quality gate: PASS" "$summary" && grep -q "Quality gate: FAIL" "$summary" && grep -Eq '\| [0-9]+ ms \|' "$summary"; then
  echo "ok   the summary file gets per-stage timings, appended"
else
  echo "FAIL the summary file"
  cat "$summary"
  fails=$((fails + 1))
fi
GITHUB_STEP_SUMMARY="$work/step.md" bash "$gate" "$work/ref.mkv" "$work/same.mkv" >/dev/null
if grep -q "Quality gate: PASS" "$work/step.md"; then
  echo "ok   GITHUB_STEP_SUMMARY is the default summary"
else
  echo "FAIL GITHUB_STEP_SUMMARY"
  fails=$((fails + 1))
fi

((fails == 0)) || {
  echo "$fails failed"
  exit 1
}
