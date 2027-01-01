#!/usr/bin/env bash
# What Android's kind of drawing costs on lavapipe alone, with no guest (docs/research/arm64-speed/lavapipe.md):
# the fork's quadbench (auto-mobile-oss/mesa simee/bench: composition of layers, solid fills, rounded
# rectangles, Skia-like images, glyphs, masks, the stretch effect, blur) at 1080x2400 and 540x960,
# under settings that might change the cost, several rounds, the configs in a different order each
# round so none always runs first on a warmer machine.
#
#   [LVP_NEW=DIR] [CONFIGS=a,b] scripts/bench/lavapipe-arm-draw.sh LAVAPIPE_DIR BENCH_DIR OUT_DIR [ROUNDS]
#
# LAVAPIPE_DIR is an unpacked lavapipe release (lib64/vulkan/lvp_icd.json), BENCH_DIR the fork's
# simee/bench, OUT_DIR gets results.jsonl (one line per run: wall, user and system seconds, the
# frame time quadbench measured, and whether the picture is the baseline's byte for byte) and
# summary.md. LVP_NEW, a second unpacked lavapipe, is what the configs that name `new` draw with, in the
# same job and the same rounds as the others (a build under test against the release). Needs cc, libvulkan-dev, glslangValidator, python3. A shared runner's numbers are
# not publishable (docs/research/bench-protocol.md): they go in docs/research/arm64-speed/.
set -euo pipefail
lvp=$(cd "$1" && pwd) src=$(cd "$2" && pwd) out=$3 rounds=${4:-3}
mkdir -p "$out"
out=$(cd "$out" && pwd)
cc -O2 -std=c11 -o "$out/quadbench" "$src/quadbench.c" -lvulkan -lm
sv() { glslangValidator -V -o "$out/$1.spv" "$src/$2" >/dev/null; }
sv compositor-vert compositor.vert
sv compositor compositor.frag
sv texture texture.frag
sv push3 push3.frag
# Shaders of our own, for the layer kinds the compositor's general shader draws: see docs/research/arm64-speed/lavapipe.md.
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
for s in alpha_texture alpha_push solid_layer; do
  glslangValidator -V -o "$out/$s.spv" "$here/lavapipe-shaders/$s.frag" >/dev/null
done
for s in solid round image glyph; do
  sv "$s-vert" "$s.vert"
  sv "$s" "$s.frag"
done
sv mask mask.frag
sv stretch stretch.frag
sv blur-vert blur.vert
sv blur blur.frag
# The same fragment shaders with `noperspective` inputs, which Skia's declare (as simee/bench/run.sh makes them).
for s in image glyph mask stretch; do
  sed -E 's/^(layout\(location = [0-9]+\)) in /\1 noperspective in /' "$src/$s.frag" >"$out/$s-np.frag"
  grep -q noperspective "$out/$s-np.frag"
  glslangValidator -V -o "$out/$s-np.spv" "$out/$s-np.frag" >/dev/null
done
cp "$out/image-vert.spv" "$out/mask-vert.spv"
cp "$out/image-vert.spv" "$out/stretch-vert.spv"

# name | vertex shader | fragment shader | quadbench arguments (after --width and --height)
workloads=(
  "compositor|compositor-vert|compositor|--frames 40 --warmup 4"
  "texture|compositor-vert|texture|--frames 100 --warmup 5"
  "layer-alpha|compositor-vert|alpha_texture|--frames 40 --warmup 4"
  "layer-alpha-push|compositor-vert|alpha_push|--push --frames 40 --warmup 4"
  "layer-fade|compositor-vert|texture|--fade --frames 40 --warmup 4"
  "layer-solid-push|compositor-vert|push3|--push --frames 40 --warmup 4"
  "layer-solid|compositor-vert|solid_layer|--frames 40 --warmup 4"
  "solid|solid-vert|solid|--scaled --instances 150 --frames 60 --warmup 5"
  "round|round-vert|round|--scaled --instances 150 --frames 60 --warmup 5"
  "image|image-vert|image|--scaled --instances 150 --frames 40 --warmup 4"
  "glyph|glyph-vert|glyph|--scaled --mask --nearest --instances 4000 --frames 60 --warmup 5"
  "mask|mask-vert|mask|--scaled --mask --instances 150 --frames 40 --warmup 4"
  "stretch|stretch-vert|stretch|--scaled --stretch --instances 150 --frames 40 --warmup 4"
  "blur|blur-vert|blur|--scaled --blur --instances 150 --frames 40 --warmup 4"
  "image-stencil|image-vert|image|--scaled --instances 150 --frames 40 --warmup 4 --stencil"
  "glyph-stencil|glyph-vert|glyph|--scaled --mask --nearest --instances 4000 --frames 60 --warmup 5 --stencil"
  "solid-stencil|solid-vert|solid|--scaled --instances 150 --frames 60 --warmup 5 --stencil"
  "round-stencil|round-vert|round|--scaled --instances 150 --frames 60 --warmup 5 --stencil"
  "image-np|image-vert|image-np|--scaled --instances 150 --frames 40 --warmup 4"
  "mask-np|mask-vert|mask-np|--scaled --mask --instances 150 --frames 40 --warmup 4"
  "stretch-np|stretch-vert|stretch-np|--scaled --stretch --instances 150 --frames 40 --warmup 4"
  "image-android|image-vert|image-np|--scaled --instances 150 --frames 40 --warmup 4 --stencil"
  "stretch-android|stretch-vert|stretch-np|--scaled --stretch --instances 150 --frames 40 --warmup 4 --stencil"
)
sizes=("1080 2400" "540 960")
# name | environment (space-separated, may be empty) | spinners: busy processes standing in for
# the guest's vCPU threads while the frame is drawn | lavapipe (`new` for LVP_NEW, else LAVAPIPE_DIR)
configs=(
  "default||0"
  "threads1|LP_NUM_THREADS=1|0"
  "threads2|LP_NUM_THREADS=2|0"
  "threads3|LP_NUM_THREADS=3|0"
  "busy4-default||4"
  "busy4-threads1|LP_NUM_THREADS=1|4"
  "busy4-threads2|LP_NUM_THREADS=2|4"
  "busy4-threads3|LP_NUM_THREADS=3|4"
  "vec256|LP_NATIVE_VECTOR_WIDTH=256|0"
  "no-shade|LP_PERF=no_shade|0"
  "no-linear|LP_PERF=no_rast_linear,no_solid|0"
  "new||0|new"
  "new-no-linear|LP_PERF=no_rast_linear,no_solid|0|new"
)
# CONFIGS (comma separated names) keeps only those configs, and always `default`, whose picture the
# others are compared with.
if [[ -z ${LVP_NEW:-} ]]; then
  kept=()
  for c in "${configs[@]}"; do [[ $c == *\|new ]] || kept+=("$c"); done
  configs=("${kept[@]}")
fi
if [[ -n ${CONFIGS:-} ]]; then
  kept=()
  for c in "${configs[@]}"; do
    [[ $c == default\|* || ",$CONFIGS," == *",${c%%|*},"* ]] && kept+=("$c")
  done
  configs=("${kept[@]}")
fi
: >"$out/results.jsonl"

run_one() { # config-index round workload-entry width height
  local cfg=${configs[$1]} round=$2 w=$3 width=$4 height=$5
  IFS='|' read -r cname cenv spin icd <<<"$cfg"
  local dir=$lvp
  [[ ${icd:-} != new ]] || dir=${LVP_NEW:?config $cname needs LVP_NEW}
  IFS='|' read -r wname vert frag args <<<"$w"
  local spids=() i
  for ((i = 0; i < spin; i++)); do
    (while :; do :; done) &
    spids+=($!)
  done
  local tf="$out/time.txt" rc=0 line
  # shellcheck disable=SC2086,SC2046
  line=$(env VK_DRIVER_FILES="$dir/lib64/vulkan/lvp_icd.json" VK_ICD_FILENAMES="$dir/lib64/vulkan/lvp_icd.json" \
    ${cenv:+$cenv} /usr/bin/time -f '%e %U %S' -o "$tf" \
    "$out/quadbench" "$out/$vert.spv" "$out/$frag.spv" --width "$width" --height "$height" $args --no-check \
    --dump "$out/$wname-$width-$cname.rgba") || rc=$?
  for i in "${spids[@]}"; do kill "$i" 2>/dev/null || true; done
  wait 2>/dev/null || true
  [[ $line == \{* ]] || {
    echo "quadbench failed ($rc): $cname $wname $width" >&2
    return 0
  }
  read -r wall user sys <"$tf"
  local ms same=null
  ms=$(sed -E 's/.*"ms_p50": ([0-9.]+).*/\1/' <<<"$line")
  if [[ $cname != default && -f "$out/$wname-$width-default.rgba" ]]; then
    if cmp -s "$out/$wname-$width-$cname.rgba" "$out/$wname-$width-default.rgba"; then same=true; else same=false; fi
  fi
  rm -f "$out/$wname-$width-$cname.rgba.tmp"
  [[ $cname == default || $cname == new ]] || rm -f "$out/$wname-$width-$cname.rgba"
  printf '{"config": "%s", "workload": "%s", "width": %s, "height": %s, "round": %s, "ms_p50": %s, "wall": %s, "user": %s, "sys": %s, "same_as_default": %s}\n' \
    "$cname" "$wname" "$width" "$height" "$round" "$ms" "$wall" "$user" "$sys" "$same" | tee -a "$out/results.jsonl"
}

n=${#configs[@]}
for ((r = 1; r <= rounds; r++)); do
  for sz in "${sizes[@]}"; do
    read -r width height <<<"$sz"
    for w in "${workloads[@]}"; do
      # Round 1 runs the default config first (its picture is what the others are compared with), round 2 last.
      order=()
      for ((c = 0; c < n; c++)); do order+=("$c"); done
      if ((r % 2 == 0)); then
        order=()
        for ((c = n - 1; c >= 0; c--)); do order+=("$c"); done
      fi
      for c in "${order[@]}"; do
        run_one "$c" "$r" "$w" "$width" "$height"
      done
    done
  done
done

# Do the compositor's shader and the branchless one with the layer's alpha draw the texture shader's picture?
: >"$out/pictures.txt"
for width in 1080 540; do
  for w in compositor layer-alpha; do
    if [[ -f $out/$w-$width-default.rgba && -f $out/texture-$width-default.rgba ]]; then
      if cmp -s "$out/$w-$width-default.rgba" "$out/texture-$width-default.rgba"; then r=same; else r="differs (first byte $(cmp "$out/$w-$width-default.rgba" "$out/texture-$width-default.rgba" | sed -E 's/.*byte ([0-9]+).*/\1/'))"; fi
      echo "$w $width: $r as texture" | tee -a "$out/pictures.txt"
    fi
  done
done

# Which of these draws take llvmpipe's scanline path, and why the others do not (its own debug output).
: >"$out/why.txt"
for w in texture compositor layer-alpha layer-alpha-push layer-fade layer-solid layer-solid-push; do
  for e in "${workloads[@]}"; do
    [[ $e == "$w|"* ]] || continue
    IFS='|' read -r wname vert frag args <<<"$e"
    echo "== $wname" >>"$out/why.txt"
    once=$(sed -E 's/--frames [0-9]+ --warmup [0-9]+//' <<<"$args")
    # shellcheck disable=SC2086
    env VK_DRIVER_FILES="$lvp/lib64/vulkan/lvp_icd.json" VK_ICD_FILENAMES="$lvp/lib64/vulkan/lvp_icd.json" \
      LP_DEBUG=linear,linear2 "$out/quadbench" "$out/$vert.spv" "$out/$frag.spv" --width 540 --height 960 \
      $once --frames 1 --warmup 0 --no-check 2>&1 >/dev/null | grep -E '^ *--|linear|Linear' | sort | uniq -c | sort -rn | head -12 >>"$out/why.txt" || true
  done
done
cat "$out/why.txt"

# How far the stencil and noperspective pictures are from the same picture drawn with neither (the reference: the
# shaders and the frame are the same), for the default lavapipe and for LVP_NEW: the largest channel difference and the
# share of bytes that differ.
: >"$out/pictures-ref.txt"
python3 -I - "$out" <<'PY' | tee -a "$out/pictures-ref.txt"
import os, sys
out = sys.argv[1]
ref = {"image-stencil": "image", "glyph-stencil": "glyph", "solid-stencil": "solid", "round-stencil": "round",
       "image-np": "image", "mask-np": "mask", "stretch-np": "stretch", "image-android": "image", "stretch-android": "stretch"}
def load(name):
    try:
        return open(f"{out}/{name}.rgba", "rb").read()
    except OSError:
        return None
for width in (1080, 540):
    for w, r in ref.items():
        want = load(f"{r}-{width}-default")
        for cfg in ("default", "new"):
            got = load(f"{w}-{width}-{cfg}")
            if want is None or got is None or len(got) != len(want):
                continue
            diff = [abs(a - b) for a, b in zip(got, want) if a != b]
            print(f"{w} {width} {cfg}: max {max(diff, default=0)}, {100 * len(diff) / len(got):.3f} % of bytes differ from {r} without a stencil buffer or noperspective")
PY

# The first frame, which pays for the shaders' compilation, with no cache, then with one the first run filled.
: >"$out/cold.jsonl"
for sz in "${sizes[@]}"; do
  read -r width height <<<"$sz"
  for w in "${workloads[@]}"; do
    IFS='|' read -r wname vert frag args <<<"$w"
    once=$(sed -E 's/--frames [0-9]+ --warmup [0-9]+//' <<<"$args")
    cache=$out/cache-$wname-$width
    rm -rf "$cache"
    mkdir -p "$cache"
    for pass in cold warm; do
      t0=$(date +%s.%N)
      # shellcheck disable=SC2086
      env VK_DRIVER_FILES="$lvp/lib64/vulkan/lvp_icd.json" VK_ICD_FILENAMES="$lvp/lib64/vulkan/lvp_icd.json" \
        MESA_SHADER_CACHE_DIR="$cache" "$out/quadbench" "$out/$vert.spv" "$out/$frag.spv" --width "$width" --height "$height" \
        $once --frames 1 --warmup 0 --no-check >/dev/null || true
      t1=$(date +%s.%N)
      printf '{"workload": "%s", "width": %s, "pass": "%s", "process_s": %.3f, "cache_files": %s}\n' \
        "$wname" "$width" "$pass" "$(awk -v a="$t0" -v b="$t1" 'BEGIN{print b-a}')" "$(find "$cache" -type f | wc -l)" | tee -a "$out/cold.jsonl"
    done
  done
done

python3 -I - "$out" <<'PY'
import json, statistics, sys
out = sys.argv[1]
rows = [json.loads(l) for l in open(out + "/results.jsonl")]
cold = [json.loads(l) for l in open(out + "/cold.jsonl")]
med = {}
for r in rows:
    med.setdefault((r["width"], r["workload"], r["config"]), []).append(r)
def m(k, f):
    return statistics.median(x[f] for x in med[k])
lines = []
for width in sorted({r["width"] for r in rows}, reverse=True):
    lines += [f"### {width} wide: frame ms (p50 over frames, median over rounds), CPU seconds per run (user+sys), against `default`", ""]
    cfgs = []
    for r in rows:
        if r["config"] not in cfgs:
            cfgs.append(r["config"])
    wls = []
    for r in rows:
        if r["workload"] not in wls:
            wls.append(r["workload"])
    lines += ["| config | " + " | ".join(wls) + " |", "|---|" + "---|" * len(wls)]
    for c in cfgs:
        cells = []
        for w in wls:
            k = (width, w, c)
            d = (width, w, "default")
            if k not in med or d not in med:
                cells.append("")
                continue
            ms = m(k, "ms_p50")
            cpu = m(k, "user") + m(k, "sys")
            same = all(x["same_as_default"] is not False for x in med[k])
            cells.append(f"{ms:.1f} ({ms / m(d, 'ms_p50'):.2f}x), {cpu:.1f} s{'' if same else ' DIFFERS'}")
        lines.append(f"| {c} | " + " | ".join(cells) + " |")
    lines.append("")
lines += ["### First run of the process: no shader cache, then the cache the first run filled", "", "| workload | width | cold s | warm s | cache files |", "|---|---|---|---|---|"]
for a in [c for c in cold if c["pass"] == "cold"]:
    b = next(c for c in cold if c["pass"] == "warm" and c["workload"] == a["workload"] and c["width"] == a["width"])
    lines.append(f"| {a['workload']} | {a['width']} | {a['process_s']:.2f} | {b['process_s']:.2f} | {b['cache_files']} |")
lines += ["", "### Stencil and noperspective pictures against the same draw without them", "", "```", open(out + "/pictures-ref.txt").read().rstrip(), "```"]
lines += ["", "### Pictures, against the texture-only shader's (default config)", "", "```", open(out + "/pictures.txt").read().rstrip(), "```"]
lines += ["", "### Why a draw takes the scanline path or not (`LP_DEBUG=linear,linear2`, 540x960, one frame; count, line)", "", "```", open(out + "/why.txt").read().rstrip(), "```"]
open(out + "/summary.md", "w").write("\n".join(lines) + "\n")
print("\n".join(lines))
PY
