#!/usr/bin/env bash
# Where lavapipe's time goes for the workloads scripts/bench/lavapipe-arm-draw.sh builds (run it
# first: its OUT_DIR holds quadbench and the shaders). `perf record` samples every thread of a run;
# the report is split by thread name (llvmpipe-N rasterizer threads, the submitting thread, the
# shader compiler) and lists the top symbols of the unstripped driver. JIT-compiled shader code has
# no symbols: it shows as one "[JIT]" line, which is the time in shaders. Writes OUT_DIR/profile.md.
#
#   scripts/bench/lavapipe-arm-profile.sh SYMBOLS_LAVAPIPE_DIR OUT_DIR
#
# SYMBOLS_LAVAPIPE_DIR is an unpacked `-symbols` release (lib64/vulkan/libvulkan_lvp.so with its
# symbol table). Needs perf.
set -euo pipefail
lvp=$(cd "$1" && pwd) out=$(cd "$2" && pwd)
command -v perf >/dev/null || {
  echo "perf is missing" >&2
  exit 1
}
: >"$out/profile.md"
# name | vertex | fragment | arguments
cases=(
  "compositor|compositor-vert|compositor|--frames 20 --warmup 2"
  "solid|solid-vert|solid|--scaled --instances 150 --frames 60 --warmup 5"
  "image|image-vert|image|--scaled --instances 150 --frames 40 --warmup 4"
  "glyph|glyph-vert|glyph|--scaled --mask --nearest --instances 4000 --frames 60 --warmup 5"
  "blur|blur-vert|blur|--scaled --blur --instances 150 --frames 40 --warmup 4"
)
profile() { # title width height case-entry
  local title=$1 width=$2 height=$3
  IFS='|' read -r name vert frag args <<<"$4"
  # shellcheck disable=SC2086
  env VK_DRIVER_FILES="$lvp/lib64/vulkan/lvp_icd.json" VK_ICD_FILENAMES="$lvp/lib64/vulkan/lvp_icd.json" \
    perf record -q -F 1999 -o "$out/perf.data" -- \
    "$out/quadbench" "$out/$vert.spv" "$out/$frag.spv" --width "$width" --height "$height" $args --no-check >/dev/null 2>&1 || true
  {
    echo "### $title: $name, ${width}x${height}"
    echo
    echo "By thread name:"
    echo '```'
    perf report -i "$out/perf.data" --stdio --sort comm 2>/dev/null | grep -v '^#' | grep -v '^$' | head -8
    echo '```'
    echo "Top symbols:"
    echo '```'
    perf report -i "$out/perf.data" --stdio --sort dso,sym 2>/dev/null | grep -v '^#' | grep -v '^$' | head -28
    echo '```'
    echo
  } >>"$out/profile.md"
}
for c in "${cases[@]}"; do
  profile "Steady frames" 1080 2400 "$c"
  profile "Steady frames" 540 960 "$c"
done
# The first frame, shader compilation included.
for c in compositor solid image; do
  for entry in "${cases[@]}"; do
    [[ $entry == "$c|"* ]] || continue
    once=$(sed -E 's/--frames [0-9]+ --warmup [0-9]+//' <<<"${entry##*|}")
    profile "First frame only" 1080 2400 "${entry%|*}|$once --frames 1 --warmup 0"
  done
done
cat "$out/profile.md"
