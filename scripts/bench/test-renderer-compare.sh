#!/usr/bin/env bash
# Tests for renderer-compare.sh with no renderer, no build and no GPU:
#   - its command line: the lib64 directories are required and checked, --rounds and --warmup are
#     whole numbers, and the run order interleaves the arms (google, fork per round, warm-ups first);
#   - the table's math on fixture samples: median (odd and even counts), min, max, MAD, n, the
#     difference of the medians and its percentage, failed runs, a readback this host can't make,
#     and exit status 1 when an arm has no number;
#   - parse: renderer_caps' output into samples, and the runs that count as failed (no output, Vulkan
#     down, no init, pixels that differ);
#   - overlay: a copy of Google's lib64 with only the backend replaced, symlinks kept, Google's
#     directory untouched, and Google's name linked to a fork library of another name.
#
#   scripts/bench/test-renderer-compare.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
rc_sh="$here/renderer-compare.sh"
work=$(mktemp -d "${TMPDIR:-/tmp}/test-renderer-compare.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}

# --- The command line (dry run: nothing is built or run) ---

mkdir -p "$work/g/lib64/vulkan" "$work/f/lib64" "$work/empty"
echo google >"$work/g/lib64/libgfxstream_backend.so"
echo icd >"$work/g/lib64/vulkan/icd.json"
echo other >"$work/g/lib64/libother.so"
ln -s libother.so "$work/g/lib64/libother.so.1"
echo fork >"$work/f/lib64/libgfxstream_backend.so"
run() { # args; sets out and rc
  out=$("$rc_sh" --no-quiet-gate --out "$work/out" "$@" 2>&1)
  rc=$?
}
refused() { [ "$rc" = 2 ] && grep -q "$1" <<<"$out" && echo ok; }
run --fork "$work/f/lib64" --dry-run
check "no --google is refused (status 2)" "$(refused 'google LIB64 is required')"
run --google "$work/g/lib64" --dry-run
check "no --fork is refused (status 2)" "$(refused 'fork LIB64 is required')"
run --google "$work/nope" --fork "$work/f/lib64" --dry-run
check "a missing directory is refused" "$(refused 'not a directory')"
run --google "$work/empty" --fork "$work/f/lib64" --dry-run
check "a directory with no backend is refused" "$(refused 'no libgfxstream_backend')"
run --google "$work/g/lib64" --fork "$work/g/lib64/" --dry-run
check "the same directory twice is refused" "$(refused 'same directory')"
run --google "$work/g/lib64" --fork "$work/f/lib64" --rounds abc --dry-run
check "--rounds abc is refused" "$(refused 'whole number')"
run --google "$work/g/lib64" --fork "$work/f/lib64" --rounds 0 --dry-run
check "--rounds 0 is refused" "$(refused 'whole number')"
run --google "$work/g/lib64" --fork "$work/f/lib64" --warmup -1 --dry-run
check "--warmup -1 is refused" "$(refused 'whole number')"
run --google "$work/g/lib64" --fork "$work/f/lib64" --bogus
check "an unknown option is refused" "$(refused 'unknown option')"
run --google "$work/g/lib64" --fork "$work/f/lib64" --rounds 2 --dry-run
order=$(grep -E '^[0-9]+ ' <<<"$out" | tr '\n' ',')
check "the run order: a warm-up per arm, then google, fork per round ($order)" \
  "$([ "$rc" = 0 ] && [ "$order" = "0 google,0 fork,1 google,1 fork,2 google,2 fork," ] && echo ok)"
run --google "$work/g/lib64" --fork "$work/f/lib64" --rounds 1 --warmup 0 --dry-run
order=$(grep -E '^[0-9]+ ' <<<"$out" | tr '\n' ',')
check "--warmup 0: no warm-up runs" "$([ "$order" = "1 google,1 fork," ] && echo ok)"
check "a dry run writes no results" "$([ ! -e "$work/out" ] && echo ok)"

# --- The table's math ---

t=$'\t'
{
  echo "1${t}google${t}renderer init, ms${t}100${t}0.5"
  echo "2${t}google${t}renderer init, ms${t}110${t}0.5"
  echo "3${t}google${t}renderer init, ms${t}130${t}0.5"
  echo "1${t}google${t}720x1280 readback, ms${t}2.0${t}"
  echo "2${t}google${t}720x1280 readback, ms${t}3.0${t}"
} >"$work/g.tsv"
{
  echo "1${t}fork${t}renderer init, ms${t}80${t}0.5"
  echo "2${t}fork${t}renderer init, ms${t}90${t}0.5"
  echo "3${t}fork${t}renderer init, ms${t}91${t}0.5"
  echo "4${t}fork${t}renderer init, ms${t}200${t}0.5"
  echo "1${t}fork${t}720x1280 readback, ms${t}1.0${t}"
  echo "2${t}fork${t}run${t}failed: Vulkan did not come up${t}"
} >"$work/f.tsv"
echo '{"cpu": "Test CPU 9000", "cpus": 4, "os": "Linux"}' >"$work/host.json"
out=$("$rc_sh" table --google "$work/g.tsv" --fork "$work/f.tsv" --host "$work/host.json" \
  --load-start "0.10 0.20 0.30" --load-end "0.40 0.50 0.60" --label "GitHub runner, not publishable")
rc=$?
# row MEASURE TEXT: the table's row for MEASURE contains TEXT.
row() {
  local line
  line=$(grep -F "| $1 |" <<<"$out")
  grep -qF "$2" <<<"$line"
}
# google init: 100 110 130 -> median 110, MAD median(10, 0, 20) = 10. fork init: 80 90 91 200 ->
# median 90.5, MAD median(10.5, 0.5, 0.5, 109.5) = 5.5. Difference -19.5, -17.7%.
check "init: google median, min, max, MAD, n" "$(row 'renderer init, ms' '| 110 | 100 | 130 | 10.00 | 3 |' && echo ok)"
check "init: fork median of an even count, MAD" "$(row 'renderer init, ms' '| 90.50 | 80.00 | 200 | 5.50 | 4 |' && echo ok)"
check "init: fork - google and its percentage" "$(row 'renderer init, ms' '| -19.50 | -17.7% |' && echo ok)"
check "readback: medians 2.5 and 1, difference -1.5, -60%" "$(row '720x1280 readback, ms' '| 2.50 | 2.00 | 3.00 | 0.50 | 2 | 1.00 | 1.00 | 1.00 | 0.00 | 1 | -1.50 | -60.0% |' && echo ok)"
check "a failed run is named with its reason" "$(grep -q '^fork: 1 failed run(s): failed: Vulkan did not come up' <<<"$out" && echo ok)"
check "the 'run' pseudo-measure gets no row" "$(if ! grep -q '^| run |' <<<"$out"; then echo ok; fi)"
check "the host's CPU, cores and load average are under the table" \
  "$(grep -qF 'Host: Test CPU 9000, 4 cores, Linux; load average (1, 5, 15 min) 0.10 0.20 0.30 at the start, 0.40 0.50 0.60 at the end.' <<<"$out" && echo ok)"
check "the label is printed" "$(grep -qF '**GitHub runner, not publishable**' <<<"$out" && echo ok)"
check "both arms with numbers: status 0" "$([ "$rc" = 0 ] && echo ok)"
printf '1\tfork\trun\tfailed: Vulkan did not come up\t\n' >"$work/f2.tsv"
out=$("$rc_sh" table --google "$work/g.tsv" --fork "$work/f2.tsv")
rc=$?
check "an arm with no number: status 1, 'none' cells and a NO NUMBER line" \
  "$([ "$rc" = 1 ] && row 'renderer init, ms' '| 110 | 100 | 130 | 10.00 | 3 | none |' && grep -q '^NO NUMBER: .*every measure (fork)' <<<"$out" && echo ok)"
out=$("$rc_sh" table --google "$work/g.tsv" 2>&1)
check "table without --fork is refused (status 2)" "$([ $? = 2 ] && echo ok)"

{
  echo "1${t}fork${t}renderer init, ms${t}50${t}"
  echo "1${t}fork${t}720x1280 readback, ms${t}unavailable: no GL backend${t}"
} >"$work/f3.tsv"
{
  echo "1${t}google${t}renderer init, ms${t}60${t}"
  echo "1${t}google${t}720x1280 readback, ms${t}unavailable: no GL backend${t}"
} >"$work/g3.tsv"
out=$("$rc_sh" table --google "$work/g3.tsv" --fork "$work/f3.tsv")
rc=$?
check "a readback unavailable on this host: status 0, 'unavailable' cells, the reason named" \
  "$([ "$rc" = 0 ] && row '720x1280 readback, ms' '| unavailable |' && grep -q '^fork: 720x1280 readback, ms unavailable: no GL backend' <<<"$out" && echo ok)"
check "init still compared beside an unavailable readback" "$(row 'renderer init, ms' '| -10.00 | -16.7% |' && echo ok)"

# --- parse: renderer_caps' output into samples ---

parsed() { # name, renderer_caps output; sets out and rc
  printf '%s\n' "$2" >"$work/$1.out"
  out=$("$rc_sh" parse 3 fork "$work/$1.out" 0.25)
  rc=$?
}
parsed good $'loaded\ninitialized in 52 ms (Vulkan up)\ncapset 1: unsupported\nreadback 720x1280: matches (median 1.26 ms of 9)'
check "parse: init and readback, round, arm and load" \
  "$([ "$rc" = 0 ] && [ "$out" = "3${t}fork${t}renderer init, ms${t}52${t}0.25"$'\n'"3${t}fork${t}720x1280 readback, ms${t}1.26${t}0.25" ] && echo ok)"
parsed nogl $'initialized in 3069 ms (Vulkan up)\nError: Call("read_color_buffer: no GL backend", 0)'
check "parse: a readback without GL is unavailable, the init counts" \
  "$([ "$rc" = 0 ] && grep -q "^3${t}fork${t}renderer init, ms${t}3069${t}" <<<"$out" && grep -q "readback, ms${t}unavailable: no GL backend" <<<"$out" && echo ok)"
parsed novk $'initialized in 40 ms (Vulkan failed)\nreadback 720x1280: matches (median 1.00 ms of 9)'
check "parse: Vulkan down is a failed run, no number" \
  "$([ "$rc" = 1 ] && [ "$out" = "3${t}fork${t}run${t}failed: Vulkan did not come up${t}0.25" ] && echo ok)"
parsed differs $'initialized in 40 ms (Vulkan up)\nreadback 720x1280: DIFFERS (median 1.00 ms of 9)\nError: "read back pixels differ from the upload"'
check "parse: pixels that differ are a failed run" "$([ "$rc" = 1 ] && grep -q 'failed: readback failed' <<<"$out" && echo ok)"
parsed noinit $'loaded\nError: Call("stream_renderer_init", -1)'
check "parse: no init is a failed run, with its last line" "$([ "$rc" = 1 ] && grep -qF 'failed: renderer init failed: Error: Call("stream_renderer_init", -1)' <<<"$out" && echo ok)"
out=$("$rc_sh" parse 1 google "$work/missing.out")
check "parse: no output is a failed run" "$([ $? = 1 ] && grep -q 'failed: host-paths.sh made no renderer run' <<<"$out" && echo ok)"

# --- overlay ---

before=$(cd "$work/g/lib64" && find . -exec ls -ld {} + | awk '{print $1, $5, $NF}' | sort)
out=$("$rc_sh" overlay "$work/g/lib64" "$work/f" "$work/ov" 2>&1)
rc=$?
check "overlay: status 0" "$([ "$rc" = 0 ] && echo ok)"
check "overlay: the backend is the fork's" "$([ "$(cat "$work/ov/lib64/libgfxstream_backend.so")" = fork ] && echo ok)"
check "overlay: every other file is Google's" \
  "$([ "$(cat "$work/ov/lib64/libother.so")" = other ] && [ "$(cat "$work/ov/lib64/vulkan/icd.json")" = icd ] && echo ok)"
check "overlay: a symlink stays a symlink" "$([ -L "$work/ov/lib64/libother.so.1" ] && [ "$(readlink "$work/ov/lib64/libother.so.1")" = libother.so ] && echo ok)"
after=$(cd "$work/g/lib64" && find . -exec ls -ld {} + | awk '{print $1, $5, $NF}' | sort)
check "overlay: Google's lib64 is untouched" "$([ "$before" = "$after" ] && [ "$(cat "$work/g/lib64/libgfxstream_backend.so")" = google ] && echo ok)"
out=$("$rc_sh" overlay "$work/g/lib64" "$work/f" "$work/ov" 2>&1)
check "overlay: an existing output is refused" "$([ $? = 2 ] && grep -q 'exists already' <<<"$out" && echo ok)"
mkdir -p "$work/f0/lib64"
echo fork0 >"$work/f0/lib64/libgfxstream_backend.0.so"
"$rc_sh" overlay "$work/g/lib64" "$work/f0" "$work/ov0" >/dev/null 2>&1
check "overlay: a fork library of another name keeps it, and Google's name links to it" \
  "$([ -L "$work/ov0/lib64/libgfxstream_backend.so" ] && [ "$(readlink "$work/ov0/lib64/libgfxstream_backend.so")" = libgfxstream_backend.0.so ] && [ "$(cat "$work/ov0/lib64/libgfxstream_backend.so")" = fork0 ] && echo ok)"
out=$("$rc_sh" overlay "$work/g/lib64" "$work/empty" "$work/ov1" 2>&1)
check "overlay: a fork directory with no lib64 is refused" "$([ $? = 2 ] && grep -q 'no lib64' <<<"$out" && echo ok)"

echo
if [ "$fails" = 0 ]; then echo "all passed"; else
  echo "$fails failed"
  exit 1
fi
