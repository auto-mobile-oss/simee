#!/usr/bin/env bash
# One measured run of the sample app (docs/research/compose-trace/sample) with the capture simee
# makes, kept as files, and the app's own count beside what the trace says. See
# docs/research/compose-trace.md.
#
#   measure.sh <serial> <package> <names> <mode> <out prefix> [seconds] [ticks]
#
# names: none (the default sections only), sdk (Compose up to 1.12's runtime-tracing: the
#        tracing-perfetto broadcast, track events in the capture), own (Compose 1.13's: the app's
#        own trace), own-causes (the same with state reads and writes)
# mode:  ticker (<ticks> state changes 50 ms apart, each one recomposition), anim (a recomposition
#        every frame), idle (drive it yourself), bench (the cost of one trace section)
# Writes <out prefix>.pftrace, <out prefix>.perfetto-trace (own, own-causes) and <out prefix>.pid,
# and prints the app's `SIMEE_GT` log lines (its own counts) and the summary of the capture.
set -uo pipefail
serial=${1:?usage: measure.sh <serial> <package> <names> <mode> <out prefix> [seconds] [ticks]}
pkg=${2:?package}
names=${3:?names}
mode=${4:?mode}
out=${5:?out prefix}
secs=${6:-10}
ticks=${7:-100}
sdk=${ANDROID_HOME:-$HOME/Library/Android/sdk}
adb() { "$sdk/platform-tools/adb" -s "$serial" "$@"; }
broadcast() { adb shell am broadcast -a "$1" -n "$pkg/$2" | tail -1; }
own_dir=/sdcard/Android/media/$pkg/perfetto_traces
profiler=androidx.tracing.profiler.ConnectedProfilerTracingReceiver
recomposition=androidx.compose.runtime.tracing.RecompositionTracingReceiver

adb shell am force-stop "$pkg"
adb shell rm -rf "$own_dir"
adb logcat -c
adb shell am start -W -n "$pkg/dev.simee.composesample.MainActivity" --es mode "$mode" --ei ticks "$ticks" --ei interval 50 --ei wait 2500 >/dev/null
pid=$(adb shell pidof "$pkg" | tr -d '\r')
echo "$pid" >"$out.pid"
track_events=""
case $names in
  none) ;;
  sdk)
    echo "sdk: $(broadcast androidx.tracing.perfetto.action.ENABLE_TRACING androidx.tracing.perfetto.TracingReceiver)"
    track_events="data_sources { config { name: \"track_event\" track_event_config { disabled_categories: \"*\" enabled_categories: \"rendering\" } } producer_name_filter: \"$pkg\" }"
    ;;
  own | own-causes)
    echo "own: $(broadcast androidx.tracing.profiler.action.START $profiler)"
    if [ "$names" = own-causes ]; then
      echo "causes: $(broadcast androidx.compose.tracing.action.START_RECOMPOSE_TRACING $recomposition)"
    fi
    ;;
  *)
    echo "names: none, sdk, own or own-causes" >&2
    exit 2
    ;;
esac
config="buffers { size_kb: 65536 fill_policy: DISCARD } data_sources { config { name: \"linux.ftrace\" ftrace_config { ftrace_events: \"ftrace/print\" atrace_categories: \"view\" atrace_apps: \"$pkg\" } } } $track_events duration_ms: $((secs * 1000))"
adb exec-out "echo '$config' | perfetto -c - --txt -o - 2>/dev/null" >"$out.pftrace"
rm -f "$out.perfetto-trace"
case $names in
  own | own-causes)
    echo "flush: $(broadcast androidx.tracing.profiler.action.FLUSH_TRACES_GET_PATH $profiler)"
    adb exec-out "cat $own_dir/*.perfetto-trace" >"$out.perfetto-trace"
    broadcast androidx.tracing.profiler.action.STOP $profiler >/dev/null
    broadcast androidx.compose.tracing.action.STOP_RECOMPOSE_TRACING $recomposition >/dev/null
    adb shell rm -rf "$own_dir"
    ;;
  *) ;;
esac
echo "app: $(adb logcat -d --pid="$pid" -s SIMEE_GT:I | grep -E "ticker-|bench" | sed -E 's/^.*SIMEE_GT: //' | tr '\n' ';')"
own=()
[ -s "$out.perfetto-trace" ] && own=("$out.perfetto-trace")
cargo run -q --release -p simee-core --example compose_trace -- "$out.pftrace" "$pid" "$secs" ${own[@]+"${own[@]}"}
