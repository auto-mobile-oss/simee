#!/usr/bin/env bash
# The quality gate for a faster demo render: compares a new render with the previous master and
# fails when the speedup cost quality. Prints per-stage times to a job summary.
#
#   scripts/media/quality-gate.sh [--mode identical|encoder] [--summary FILE]
#       [--ssim-floor 0.995] [--vmaf-floor 98] REFERENCE.mp4 CANDIDATE.mp4
#
#   identical (default)  every decoded frame has the same MD5 (`ffmpeg -f framemd5`): for a change
#                        that must not alter a pixel (parallel clips, cached builds, skipped frames).
#   encoder              the encoder settings changed: the candidate's SSIM against the reference
#                        is at least the floor, and its VMAF too where this ffmpeg has libvmaf
#                        (without it VMAF is named as skipped, not passed).
#
# The summary goes to $GITHUB_STEP_SUMMARY when set, else to --summary, else stdout only. Exit 0
# passes, 1 fails the gate, 2 is a usage error or a missing tool. SSIM here is ffmpeg's `ssim`
# filter's All value on the two videos as they are, so they must be the same size.
set -euo pipefail
# shellcheck source=scripts/media/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

mode=identical
summary=${GITHUB_STEP_SUMMARY:-}
ssim_floor=0.995
vmaf_floor=98
args=()
while (($#)); do
  case $1 in
    --mode)
      mode=${2:?--mode needs a value}
      shift 2
      ;;
    --summary)
      summary=${2:?--summary needs a path}
      shift 2
      ;;
    --ssim-floor)
      ssim_floor=${2:?--ssim-floor needs a value}
      shift 2
      ;;
    --vmaf-floor)
      vmaf_floor=${2:?--vmaf-floor needs a value}
      shift 2
      ;;
    -h | --help)
      sed -n '2,16p' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    *)
      args+=("$1")
      shift
      ;;
  esac
done
if [[ $mode != identical && $mode != encoder ]] || ((${#args[@]} != 2)); then
  echo "usage: quality-gate.sh [--mode identical|encoder] [--summary FILE] REFERENCE CANDIDATE" >&2
  exit 2
fi
ref=${args[0]}
cand=${args[1]}
for f in "$ref" "$cand"; do
  [[ -f $f ]] || {
    echo "quality-gate: $f is not a file" >&2
    exit 2
  }
done
need ffmpeg || exit 2

work=$(mktemp -d "${TMPDIR:-/tmp}/quality-gate.XXXXXX")
trap 'rm -rf "$work"' EXIT

now_ms() {
  local t
  t=$(date +%s%N 2>/dev/null || true)
  if [[ $t =~ ^[0-9]{12,}$ ]]; then echo $((t / 1000000)); else echo $(($(date +%s) * 1000)); fi
}

rows=()
# stage NAME COMMAND...: runs the command, records its wall time in milliseconds.
stage() {
  local name=$1 start rc=0
  shift
  start=$(now_ms)
  "$@" || rc=$?
  rows+=("$name|$(($(now_ms) - start)) ms")
  return "$rc"
}

# framemd5 FILE OUT: one line per decoded video frame, comments dropped. Fails when ffmpeg can't
# decode the file (no video stream, a corrupt file).
framemd5() {
  ffmpeg -nostdin -v error -i "$1" -map 0:v:0 -f framemd5 - >"$work/raw.md5" || return 1
  { grep -v '^#' "$work/raw.md5" || true; } >"$2"
}

# ssim: All value of the candidate against the reference.
ssim() {
  ffmpeg -nostdin -i "$cand" -i "$ref" -lavfi ssim -f null - 2>&1 | grep -o 'All:[0-9.]*' | tail -n 1 | cut -d: -f2
}

vmaf() {
  ffmpeg -nostdin -i "$cand" -i "$ref" -lavfi libvmaf -f null - 2>&1 | sed -n 's/.*VMAF score: *\([0-9.]*\).*/\1/p' | tail -n 1
}

verdict=PASS
detail=()
fail() {
  verdict=FAIL
  detail+=("$1")
}

# Both modes decode both videos to frame hashes: identical mode compares them, encoder mode needs
# the counts (the ssim filter repeats the shorter input's last frame, so a truncated render scores 1).
decoded=1
for which in ref cand; do
  file=$ref
  label=reference
  if [[ $which == cand ]]; then
    file=$cand
    label=candidate
  fi
  if ! stage "framemd5 $label" framemd5 "$file" "$work/$which.md5"; then
    fail "could not decode $label video from $file"
    decoded=0
  elif [[ ! -s $work/$which.md5 ]]; then
    fail "$label $file has no decodable video frames"
    decoded=0
  fi
done

if ((decoded)); then
  nref=$(wc -l <"$work/ref.md5" | tr -d ' ')
  ncand=$(wc -l <"$work/cand.md5" | tr -d ' ')
  if ((nref != ncand)); then
    fail "frame count differs: reference $nref, candidate $ncand"
    decoded=0
  elif [[ $mode == identical ]]; then
    if ! cmp -s "$work/ref.md5" "$work/cand.md5"; then
      read -r count first < <(awk 'NR == FNR { a[FNR] = $0; next } a[FNR] != $0 { c++; if (!f) f = FNR - 1 } END { print c + 0, f + 0 }' "$work/ref.md5" "$work/cand.md5")
      fail "$count of $nref frames differ; first at frame index $first"
    else
      detail+=("all $nref frames identical")
    fi
  else
    detail+=("frame count matches: $nref")
  fi
fi

if [[ $mode == encoder ]] && ((decoded)); then
  start=$(now_ms)
  score=$(ssim) || true
  rows+=("ssim|$(($(now_ms) - start)) ms")
  if [[ -z $score ]]; then
    fail "ssim could not be computed (are the two videos the same size?)"
  elif awk -v s="$score" -v f="$ssim_floor" 'BEGIN { exit !(s + 0 >= f + 0) }'; then
    detail+=("SSIM $score >= $ssim_floor")
  else
    fail "SSIM $score is below $ssim_floor"
  fi
  if [[ $(ffmpeg -hide_banner -filters 2>/dev/null) == *" libvmaf "* ]]; then
    start=$(now_ms)
    vm=$(vmaf) || true
    rows+=("vmaf|$(($(now_ms) - start)) ms")
    if [[ -z $vm ]]; then
      fail "vmaf could not be computed"
    elif awk -v s="$vm" -v f="$vmaf_floor" 'BEGIN { exit !(s + 0 >= f + 0) }'; then
      detail+=("VMAF $vm >= $vmaf_floor")
    else
      fail "VMAF $vm is below $vmaf_floor"
    fi
  else
    detail+=("VMAF skipped: this ffmpeg has no libvmaf")
  fi
fi

report() {
  printf '### Quality gate: %s (%s)\n\n' "$verdict" "$mode"
  printf '| Stage | Time |\n| --- | --- |\n'
  local r
  for r in "${rows[@]}"; do printf '| %s | %s |\n' "${r%%|*}" "${r#*|}"; done
  printf '\n'
  for r in "${detail[@]}"; do printf -- '- %s\n' "$r"; done
  printf '\n'
}
report
if [[ -n $summary ]]; then
  report >>"$summary"
fi
[[ $verdict == PASS ]]
