#!/usr/bin/env bash
# Times nterp against the switch interpreter on the host ART build.sh made: how long the runtime
# takes to start, the two smoke programs, and (when given the inputs) framework-smoke.sh's class
# pass over a system image's framework. Median of N runs each, with the machine's facts. The
# numbers belong in docs/research/host-art.md and a pull request, not docs/benchmarks.md.
#
#   scripts/host-art/build/smoke/nterp-bench.sh <work dir> [runs]
#
# Environment (all of them optional):
#   SIMEE_NTERP_BENCH_FW="<framework dir> <android.jar> <layoutlib libandroid_runtime.so>"
#       also time the framework class pass (framework-smoke.sh, its first stage only).
#   SIMEE_NTERP_BENCH_FLAGS="-Xgc:CC ..."   dalvikvm flags for every run (the default collector
#       of a build without the read barrier is CMC; macOS runs CC).
#   SIMEE_HOST_ART_PLAIN_JNI                as framework-smoke.sh (layoutlib 16.0.1: the graphics
#       list plus android.os.Parcel).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
dir=$(cd "${1:?usage: nterp-bench.sh <work dir> [runs]}" && pwd)
runs=${2:-5}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# The machine.
{
  echo "date:    $(date -u +%Y-%m-%dT%H:%MZ)"
  echo "host:    $(uname -srm)"
  if [[ -r /proc/cpuinfo ]]; then
    echo "cpu:     $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ //') x $(nproc)"
  else
    echo "cpu:     $(sysctl -n machdep.cpu.brand_string 2>/dev/null || echo unknown) x $(sysctl -n hw.ncpu 2>/dev/null || echo ?)"
  fi
  echo "memory:  $(awk '/MemTotal/ { printf "%.1f GiB", $2 / 1048576 }' /proc/meminfo 2>/dev/null || echo "$(($(sysctl -n hw.memsize 2>/dev/null || echo 0) / 1073741824)) GiB")"
  echo "load:    $(cut -d' ' -f1-3 /proc/loadavg 2>/dev/null || uptime)"
  echo "heap window: $(strings "$dir/out/lib/libart.so" 2>/dev/null | grep -c art_heap_window_base | sed 's/^0$/no/; s/^[1-9].*$/yes/')"
} | tee "$tmp/machine"

javac --release 17 -nowarn -d "$tmp" "$here/Hello.java" "$here/NterpSmoke.java"
java -cp "$dir/r8-9.6.3.jar" com.android.tools.r8.D8 --min-api 36 --output "$tmp" "$tmp"/*.class

# Times a workload under both interpreters, alternating (so drift of a shared host hits both),
# after one warm-up run each (the page cache), and prints the medians: pair <label> <function>,
# where the function runs the workload with the interpreter flag it is given.
pair() {
  local label=$1 fn=$2 i start a=() b=()
  "$fn" -Xint >/dev/null 2>&1 || true
  "$fn" -Xusejit:false >/dev/null 2>&1 || true
  for ((i = 0; i < runs; i++)); do
    start=$(date +%s%N)
    "$fn" -Xint >/dev/null 2>&1 || echo "$label: switch run $i failed" >&2
    a+=($((($(date +%s%N) - start) / 1000000)))
    start=$(date +%s%N)
    "$fn" -Xusejit:false >/dev/null 2>&1 || echo "$label: nterp run $i failed" >&2
    b+=($((($(date +%s%N) - start) / 1000000)))
  done
  report "$label" "switch interpreter" "${a[@]}"
  report "$label" nterp "${b[@]}"
}

# report <label> <interpreter> <ms>...: the median and the sorted runs.
report() {
  local sorted
  sorted=$(printf '%s\n' "${@:3}" | sort -n)
  printf '%-24s %-19s %6s ms  (runs: %s)\n' "$1" "$2" "$(sed -n "$((($# - 2 + 1) / 2))p" <<<"$sorted")" "$(tr '\n' ' ' <<<"$sorted")"
}

read -ra extra <<<"${SIMEE_NTERP_BENCH_FLAGS:-}"
vm() { "$here/../run.sh" "$dir/out" ${extra[@]+"${extra[@]}"} "$@"; }

cat >"$tmp/Empty.java" <<'EOF'
public class Empty { public static void main(String[] a) { } }
EOF
javac --release 17 -nowarn -d "$tmp/e" "$tmp/Empty.java"
java -cp "$dir/r8-9.6.3.jar" com.android.tools.r8.D8 --min-api 36 --output "$tmp/e" "$tmp"/e/*.class

empty() { vm "$1" -cp "$tmp/e/classes.dex" Empty; }
hello() { vm "$1" -cp "$tmp/classes.dex" Hello; }
smoke() { vm "$1" -cp "$tmp/classes.dex" NterpSmoke; }
pair "start, empty main" empty
pair Hello hello
pair NterpSmoke smoke

if [[ -n ${SIMEE_NTERP_BENCH_FW:-} ]]; then
  read -r fw android_jar native <<<"$SIMEE_NTERP_BENCH_FW"
  # framework-smoke.sh's class pass alone: its hart_setup, then the one process that initializes every class.
  # shellcheck source=../../lib.sh
  . "$here/../../lib.sh"
  hart_setup "$dir/out" "$fw" "$android_jar" "$tmp/fw" "$native" >/dev/null
  base_flags=$SIMEE_HOST_ART_FLAGS
  class_pass() {
    SIMEE_HOST_ART_FLAGS="$base_flags ${SIMEE_NTERP_BENCH_FLAGS:-} $1"
    read -ra flags <<<"$SIMEE_HOST_ART_FLAGS"
    hart_probe "${jars[@]}"
  }
  pair "framework class pass" class_pass
fi
