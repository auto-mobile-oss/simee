#!/usr/bin/env bash
# Two gfxstream renderers on this host, device-free: Google's SDK prebuilt against simee's fork
# (auto-mobile-oss/gfxstream) laid over a copy of it. Each run is host-paths.sh's renderer item
# (renderer_caps: the renderer's init as emu runs it, and a 720x1280 readback), one round per run,
# the two arms interleaved (google, fork, google, fork...) so drift on the host hits both alike.
#
#   scripts/bench/renderer-compare.sh --google LIB64 --fork LIB64 [--warmup N] [--label TEXT]
#                                     [--dry-run] [--rounds N] [--out DIR] [--no-quiet-gate]
#   scripts/bench/renderer-compare.sh overlay GOOGLE_LIB64 FORK_DIR OUT_DIR
#   scripts/bench/renderer-compare.sh table --google TSV --fork TSV [--host JSON]
#                                     [--load-start TEXT] [--load-end TEXT] [--label TEXT]
#   scripts/bench/renderer-compare.sh parse ROUND ARM RENDERER_CAPS_OUTPUT [LOAD1]
#
# --google, --fork  the two lib64 directories (Google's: emu -provision-renderer's
#                   <sdk>/simee/renderer/<revision>/lib64, or the SDK's emulator/lib64)
# --warmup N        unmeasured runs per arm before round 1 (default 1): Metal's shader cache and
#                   the build are warm for both arms when measuring starts
# --label TEXT      the line under the table that says what the numbers are (default: "GitHub
#                   runner, not publishable" under GitHub Actions, else this host's)
# --dry-run         print the run order and exit; nothing is built or run
# A run whose renderer reports Vulkan down, or whose readback differs, counts as failed, never as
# a number. On macOS the readback is "unavailable": renderer_caps reads color buffers through GL
# there, and emu's init (-emu) leaves GL out; the init is compared alone. Results in --out: renderer-compare-<time>-<arm>.tsv (the samples) and .json (lib.sh's
# result, which summarize.py check judges), and renderer-compare-<time>.md, the table: median,
# min, max and MAD (median absolute deviation) per measure for each arm, and fork minus google.
# The table goes to stdout and, when set, to $GITHUB_STEP_SUMMARY. The host's CPU model, cores and
# load average at the start and the end go under it. Exit status 5: an arm gave no number for a
# measure (the table says which, and why).
#
# overlay: builds OUT_DIR/lib64, a copy of GOOGLE_LIB64 with only libgfxstream_backend replaced
# by the one in FORK_DIR/lib64 (an unpacked release archive), as crates/emu-sdk/src/fork.rs
# installs it: every other file is Google's, symlinks stay symlinks, Google's directory is never
# written. The fork's library keeps its own file name; when that differs from Google's, Google's
# name links to it, since the loader asks for Google's.
#
# table: the comparison table from two sample files; parse: one run's samples from renderer_caps'
# output (the tests run both on fixtures).
set -uo pipefail

here=$(cd "$(dirname "$0")" && pwd)

die() {
  echo "renderer-compare.sh: $*" >&2
  exit 2
}

# The backend library in DIR: libgfxstream_backend.dylib or .so, the name the loader asks for.
backend_in() {
  local n
  for n in libgfxstream_backend.dylib libgfxstream_backend.so; do
    if [ -e "$1/$n" ] || [ -L "$1/$n" ]; then
      echo "$n"
      return 0
    fi
  done
  return 1
}

overlay() {
  [ $# = 3 ] || die "usage: renderer-compare.sh overlay GOOGLE_LIB64 FORK_DIR OUT_DIR"
  local google=$1 fork=$2 out=$3 name forklibs=() f lib
  [ -d "$google" ] || die "overlay: $google is not a directory"
  [ -d "$fork/lib64" ] || die "overlay: $fork has no lib64 (an unpacked fork release archive)"
  name=$(backend_in "$google") || die "overlay: $google has no libgfxstream_backend"
  for f in "$fork/lib64"/libgfxstream_backend*; do
    [ -e "$f" ] || [ -L "$f" ] || continue
    forklibs+=("$f")
  done
  [ ${#forklibs[@]} -gt 0 ] || die "overlay: $fork/lib64 has no libgfxstream_backend"
  [ ! -e "$out/lib64" ] || die "overlay: $out/lib64 exists already"
  mkdir -p "$out" || die "overlay: cannot create $out"
  # -R keeps symlinks as symlinks (BSD and GNU cp alike); -p keeps modes and times. A copy, never
  # a hard link: replacing the backend below must not write through to Google's file.
  cp -Rp "$google" "$out/lib64" || die "overlay: copying $google failed"
  rm -f "$out/lib64/$name"
  for f in "${forklibs[@]}"; do
    cp -Rp "$f" "$out/lib64/" || die "overlay: copying $f failed"
  done
  if [ ! -e "$out/lib64/$name" ]; then
    # The fork's file has another name (libgfxstream_backend.0.dylib): Google's name points at it.
    lib=""
    for f in "${forklibs[@]}"; do [ -L "$f" ] || lib=$(basename "$f"); done
    [ -n "$lib" ] || die "overlay: $fork/lib64 holds only symlinks"
    ln -s "$lib" "$out/lib64/$name" || die "overlay: linking $name failed"
  fi
  [ -f "$fork/BUILD-INFO.json" ] && cp "$fork/BUILD-INFO.json" "$out/"
  [ -f "$fork/LICENSE" ] && cp "$fork/LICENSE" "$out/"
  local names=""
  for f in "${forklibs[@]}"; do names="$names $(basename "$f")"; done
  echo "$out/lib64: $google with $name from $fork/lib64 (${names# })"
}

# parse ROUND ARM FILE [LOAD1]: the samples (round, arm, metric, value, load1) of one renderer_caps
# run from its output, as host-paths.sh reads them, or one "run failed: <why>" sample: no output,
# Vulkan down (a number from a renderer without Vulkan would compare something else), no init, or
# pixels read back that differ. A readback renderer_caps can't make here (macOS reads color buffers
# through GL, which emu's init leaves out) is "unavailable", and the init still counts.
parse() {
  [ $# -ge 3 ] || die "usage: renderer-compare.sh parse ROUND ARM FILE [LOAD1]"
  local r=$1 arm=$2 f=$3 l=${4:-} why="" v
  if [ ! -f "$f" ]; then
    why="host-paths.sh made no renderer run"
  elif grep -q '(Vulkan failed)' "$f"; then
    why="Vulkan did not come up"
  elif ! grep -q '^initialized in [0-9.]* ms' "$f"; then
    why="renderer init failed: $(grep -v '^ *$' "$f" | tail -1 | cut -c1-160)"
  elif ! grep -q '^readback [0-9]*x[0-9]*: matches (median [0-9.]* ms' "$f" && ! grep -q 'no GL backend' "$f"; then
    why="readback failed: $(grep -E '^readback|rror' "$f" | tail -1 | cut -c1-160)"
  fi
  if [ -n "$why" ]; then
    printf '%s\t%s\trun\tfailed: %s\t%s\n' "$r" "$arm" "$why" "$l"
    return 1
  fi
  v=$(sed -n 's/^initialized in \([0-9.]*\) ms.*/\1/p' "$f" | head -1)
  printf '%s\t%s\trenderer init, ms\t%s\t%s\n' "$r" "$arm" "$v" "$l"
  if grep -q '^readback [0-9]*x[0-9]*: matches' "$f"; then
    sed -n 's/^readback \([0-9]*x[0-9]*\): matches (median \([0-9.]*\) ms.*/\1 readback, ms\t\2/p' "$f" | head -1 |
      while IFS= read -r line; do printf '%s\t%s\t%s\t%s\n' "$r" "$arm" "$line" "$l"; done
  else
    printf '%s\t%s\t720x1280 readback, ms\tunavailable: no GL backend (on macOS renderer_caps reads color buffers through GL, which emu'"'"'s init leaves out)\t%s\n' "$r" "$arm" "$l"
  fi
}

table() {
  local g="" f="" host="" ls="" le="" label=""
  while [ $# -gt 0 ]; do
    [ $# -ge 2 ] || die "table: $1 needs a value"
    case $1 in
      --google) g=$2 ;;
      --fork) f=$2 ;;
      --host) host=$2 ;;
      --load-start) ls=$2 ;;
      --load-end) le=$2 ;;
      --label) label=$2 ;;
      *) die "table: unknown option $1" ;;
    esac
    shift 2
  done
  [ -f "$g" ] && [ -f "$f" ] || die "table: --google and --fork name sample files"
  python3 -I - "$g" "$f" "$host" "$ls" "$le" "$label" <<'PY'
import json, statistics, sys

g_path, f_path, host_path, load_start, load_end, label = sys.argv[1:7]

def read(path):
    """{metric: [numbers]} and {metric: [words]} (a failed run's reason) from round, arm, metric,
    value[, load1] lines."""
    nums, words = {}, {}
    with open(path) as fh:
        for line in fh:
            parts = line.rstrip('\n').split('\t')
            if len(parts) < 4:
                continue
            metric, value = parts[2], parts[3]
            try:
                x = float(value)
            except ValueError:
                words.setdefault(metric, []).append(value)
                continue
            nums.setdefault(metric, []).append(x)
    return nums, words

def stats(v):
    med = statistics.median(v)
    return med, min(v), max(v), statistics.median([abs(x - med) for x in v])

def fmt(x):
    return f'{x:.2f}' if abs(x) < 100 else f'{x:.0f}'

arms = [('google', *read(g_path)), ('fork', *read(f_path))]
metrics = []
for _, nums, words in arms:
    for m in list(nums) + list(words):
        if m not in metrics and m != 'run':
            metrics.append(m)
missing = []
head = '| Measure | ' + ' | '.join(f'{a} median | min | max | MAD | n' for a, _, _ in arms) + ' | fork - google | % |'
print(head)
print('| --- |' + ' ---: |' * (5 * len(arms) + 2))
for m in metrics:
    cells, meds = [], []
    for name, nums, words in arms:
        v = nums.get(m, [])
        if v:
            med, lo, hi, mad = stats(v)
            cells += [fmt(med), fmt(lo), fmt(hi), fmt(mad), str(len(v))]
            meds.append(med)
        elif words.get(m) and all(w.startswith('unavailable') for w in words[m]):
            cells += ['unavailable', '', '', '', '0']
            meds.append(None)
        else:
            cells += ['none', '', '', '', '0']
            meds.append(None)
            missing.append(f'{m} ({name})')
    if None in meds:
        cells += ['', '']
    else:
        d = meds[1] - meds[0]
        cells += [f'{d:+.2f}', f'{100 * d / meds[0]:+.1f}%' if meds[0] else '']
    print(f'| {m} | ' + ' | '.join(cells) + ' |')
print()
for name, nums, words in arms:
    failed = [w for m, ws in words.items() for w in ws if not w.startswith('unavailable')]
    if failed:
        print(f'{name}: {len(failed)} failed run(s): ' + '; '.join(sorted(set(failed))))
    for m, ws in words.items():
        gone = sorted({w for w in ws if w.startswith('unavailable')})
        if gone:
            print(f'{name}: {m} ' + '; '.join(gone))
    if not nums:
        missing.append(f'every measure ({name})')
if missing:
    print('NO NUMBER: ' + ', '.join(dict.fromkeys(missing)))
h = {}
if host_path:
    try:
        with open(host_path) as fh:
            h = json.load(fh)
    except (OSError, ValueError):
        h = {}
cpu = h.get('cpu') or 'unknown CPU'
cores = h.get('cpus') or '?'
print(f'Host: {cpu}, {cores} cores, {h.get("os") or "?"}'
      + f'; load average (1, 5, 15 min) {load_start or "?"} at the start, {load_end or "?"} at the end.')
print('Lower is better. Medians, min, max and MAD (median absolute deviation) over the rounds, in ms; '
      'fork - google is the difference of the medians.')
if label:
    print(f'**{label}**')
sys.exit(1 if missing else 0)
PY
}

case ${1:-} in
  overlay)
    shift
    overlay "$@"
    exit $?
    ;;
  table)
    shift
    table "$@"
    exit $?
    ;;
  parse)
    shift
    parse "$@"
    exit $?
    ;;
  *) ;;
esac

# shellcheck source=lib.sh
. "$here/lib.sh"
google=""
fork=""
warmup=1
label=""
dry=0
while [ $# -gt 0 ]; do
  case $1 in
    --google | --fork | --warmup | --label)
      [ $# -ge 2 ] || bench_die "$1 needs a value"
      case $1 in
        --google) google=$2 ;;
        --fork) fork=$2 ;;
        --warmup) warmup=$2 ;;
        --label) label=$2 ;;
        *) ;;
      esac
      shift 2
      ;;
    --dry-run)
      dry=1
      shift
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
case $BENCH_ROUNDS in '' | *[!0-9]* | 0) bench_die "--rounds $BENCH_ROUNDS: a whole number, 1 or more" ;; *) ;; esac
case $warmup in '' | *[!0-9]*) bench_die "--warmup $warmup: a whole number, 0 or more" ;; *) ;; esac
[ -n "$google" ] || bench_die "--google LIB64 is required"
[ -n "$fork" ] || bench_die "--fork LIB64 is required"
for d in "$google" "$fork"; do
  [ -d "$d" ] || bench_die "$d is not a directory"
  backend_in "$d" >/dev/null || bench_die "$d has no libgfxstream_backend (not a renderer lib64)"
done
google=$(cd "$google" && pwd)
fork=$(cd "$fork" && pwd)
[ "$google" != "$fork" ] || bench_die "--google and --fork are the same directory"
if [ -z "$label" ]; then
  if [ "${GITHUB_ACTIONS:-}" = true ]; then label="GitHub runner, not publishable"; else label="This host; publishable only where summarize.py check says so"; fi
fi

# The run order: warm-ups (round 0), then google, fork per round.
plan() {
  local r i
  for ((i = 1; i <= warmup; i++)); do printf '0 google\n0 fork\n'; done
  for ((r = 1; r <= BENCH_ROUNDS; r++)); do printf '%s google\n%s fork\n' "$r" "$r"; done
}
if [ "$dry" = 1 ]; then
  echo "google $google"
  echo "fork   $fork"
  plan
  exit 0
fi

loadavg() {
  if [ -r /proc/loadavg ]; then cut -d' ' -f1-3 /proc/loadavg; else sysctl -n vm.loadavg | tr -d '{}' | awk '{print $1, $2, $3}'; fi
}
version_of() { # lib64: Google's revision or the fork's release, from the files beside it
  local p=$1/.. v=""
  v=$(version_files "$p")
  echo "${v:-version unknown}"
}
version_files() {
  local p=$1
  if [ -f "$p/BUILD-INFO.json" ]; then
    python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("version", "?"))' "$p/BUILD-INFO.json" 2>/dev/null
  elif [ -f "$p/fork.properties" ]; then
    sed -n 's/^release=//p' "$p/fork.properties" | head -1
  elif [ -f "$p/renderer.properties" ]; then
    sed -n 's/^Pkg.Revision=/r/p' "$p/renderer.properties" | head -1
  elif [ -f "$p/source.properties" ]; then
    sed -n 's/^Pkg.Revision=/r/p' "$p/source.properties" | head -1
  fi
}

bench_start renderer-compare
load_start=$(loadavg)
stamp=$(date +%Y%m%d-%H%M%S)
base="$BENCH_OUT/renderer-compare-$stamp"
mkdir -p "$BENCH_WORK/raw"
: >"$BENCH_WORK/google.tsv"
: >"$BENCH_WORK/fork.tsv"

# One host-paths.sh renderer run of ARM's lib64 as round R, its samples read from renderer_caps'
# own output (parse, above) into the arm's file; a warm-up's (round 0) go nowhere.
measure() {
  local r=$1 arm=$2 lib dir out
  if [ "$arm" = google ]; then lib=$google; else lib=$fork; fi
  dir="$BENCH_WORK/raw/$arm-$r"
  [ "$r" = 0 ] && dir="$dir-$RANDOM"
  mkdir -p "$dir/tmp"
  # host-paths keeps its work directory (renderer_caps' output) under ours: TMPDIR, BENCH_KEEP_WORK.
  TMPDIR="$dir/tmp" BENCH_KEEP_WORK=1 "$here/host-paths.sh" --only renderer --lib64 "$lib" --rounds 1 \
    --no-quiet-gate --out "$dir" </dev/null >"$dir/stdout" 2>"$dir/stderr"
  out=$(find "$dir/tmp" -name renderer.out 2>/dev/null | head -1)
  parse "$r" "$arm" "${out:-$dir/none}" "$(load1)" >"$dir/samples.tsv"
  bench_log "round $r $arm: $(cut -f3,4 "$dir/samples.tsv" | tr '\t\n' '= ')"
  [ "$r" = 0 ] || cat "$dir/samples.tsv" >>"$BENCH_WORK/$arm.tsv"
}

while read -r r arm; do
  BENCH_ROUND=$r
  measure "$r" "$arm" || true
done < <(plan)

load_end=$(loadavg)
python3 -I "$BENCH_DIR/summarize.py" host >"$BENCH_WORK/host-end.json"
for arm in google fork; do
  cp "$BENCH_WORK/$arm.tsv" "$base-$arm.tsv"
  lib=$google
  [ "$arm" = fork ] && lib=$fork
  python3 -I "$BENCH_DIR/summarize.py" finish --name "renderer-compare-$arm" --samples "$BENCH_WORK/$arm.tsv" \
    --host-start "$BENCH_WORK/host-start.json" --host-end "$BENCH_WORK/host-end.json" --out "$base-$arm.json" \
    --args "$BENCH_ARGS" --arms "$arm" --note "$arm: $lib ($(version_of "$lib"))" >/dev/null
done
{
  echo "### Renderer: Google's prebuilt against simee's fork"
  echo
  echo "google: \`$google\` ($(version_of "$google")); fork: \`$fork\` ($(version_of "$fork")). $BENCH_ROUNDS round(s), interleaved google, fork; $warmup unmeasured warm-up run(s) per arm first."
  echo
  table --google "$base-google.tsv" --fork "$base-fork.tsv" --host "$BENCH_WORK/host-start.json" \
    --load-start "$load_start" --load-end "$load_end" --label "$label"
} >"$base.md"
status=$?
cat "$base.md"
[ -z "${GITHUB_STEP_SUMMARY:-}" ] || cat "$base.md" >>"$GITHUB_STEP_SUMMARY"
bench_log "results: $base-google.json $base-fork.json $base.md"
[ "$status" = 0 ] || exit 5
