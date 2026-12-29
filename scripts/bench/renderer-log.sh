# shellcheck shell=bash
# Which renderer an Android emulator ran, read from its own log; sourced by lib.sh and
# ../android-bench.sh, never run. Without -gpu, SDK emulator 37.2.13 on a Mac draws on the CPU
# (lavapipe and SwANGLE), and emu draws on the GPU, so a result says which each arm had (#5426).

# emu_not_simees_renderer LOG: the line of emu's LOG that says it runs Google's renderer in place of
# simee's own (its failed, or it is the default and isn't installed), if there is one. A number
# measured on that isn't the arm's. An arm that asks for Google's by name prints no such line.
emu_not_simees_renderer() {
  grep -m1 -e "^emu: running Google's gfxstream renderer from" -e '^emu: gfxstream renderer from .*preferred but not installed' "$1"
}

# log_renderer LOG: the renderer in one line: the SDK emulator's own choice where it prints one
# (`vulkan=lavapipe gles=swangle`), then the Vulkan device both tools print (`on llvmpipe (...)`), then
# the renderer library emu says it loaded, from the SDK's root (`from simee/renderer-fork/<release>`, simee's
# own; `from simee/renderer/<version>` or `from emulator`, Google's; a directory given with -renderer by its
# last name), with the release its BUILD-INFO.json names and the start of the library file's SHA-256 while
# they are there to read. `not recorded` when LOG has none.
log_renderer() {
  local modes device dir lib out f v sha
  modes=$(sed -n 's/.*emuglConfig_init: vulkan_mode_selected:\([^ ]*\) gles_mode_selected:\([^ ]*\).*/vulkan=\1 gles=\2/p' "$1" 2>/dev/null | head -1)
  device=$(sed -n 's/.*Selecting Vulkan device: \(.*\), Version.*/on \1/p' "$1" 2>/dev/null | head -1)
  dir=$(sed -n -e 's#^emu: gfxstream renderer from \([^ ]*\)/lib64$#\1#p' -e 's#^emu: gfxstream renderer from \([^ ]*\)/lib64 .*#\1#p' "$1" 2>/dev/null | head -1)
  case $dir in
    '') lib="" ;;
    */simee/renderer*) lib="from simee/${dir##*/simee/}" ;;
    *) lib="from ${dir##*/}" ;;
  esac
  v=$(sed -n 's/^ *"version": *"\([^"]*\)".*/\1/p' "$dir/BUILD-INFO.json" 2>/dev/null | head -1)
  for f in "$dir"/lib64/libgfxstream_backend.dylib "$dir"/lib64/libgfxstream_backend.so; do
    [ -n "$dir" ] && [ -f "$f" ] || continue
    sha=$({ shasum -a 256 "$f" 2>/dev/null || sha256sum "$f"; } | cut -c1-16)
    lib="$lib (${v:+$v, }sha256 $sha)"
    break
  done
  out="$modes $device $lib"
  out=$(printf '%s\n' "$out" | sed 's/  */ /g; s/^ //; s/ $//')
  echo "${out:-not recorded}"
}

# emu_not_renderer LOG LIB64: for an emu told to load LIB64 (BENCH_RENDERER): prints what its LOG says
# and succeeds unless that is LIB64.
emu_not_renderer() {
  if grep -qxF "emu: gfxstream renderer from $2" "$1" || grep -qF "emu: gfxstream renderer from $2 (" "$1"; then return 1; fi
  log_renderer "$1"
}

# stock_gpu_wrong LOG: for the SDK emulator started with -gpu host: prints what it ran and
# succeeds unless LOG says that both its Vulkan and its GLES are the host's. A log that doesn't
# say fails the arm too: its numbers can't be called the GPU's.
stock_gpu_wrong() {
  local r
  r=$(log_renderer "$1")
  case $r in
    *llvmpipe* | *SwiftShader*) ;;
    "vulkan=host gles=host" | "vulkan=host gles=host on "*) return 1 ;;
    *) ;;
  esac
  echo "$r"
}
