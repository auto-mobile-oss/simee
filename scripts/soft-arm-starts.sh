#!/usr/bin/env bash
# needs: a booted arm64 guest on adb, adb
# What an app start and an app install make a guest of simee's own arm64 CPU do (#6235, docs/research/arm64-speed/app-start.md):
# what else runs after the boot, a Perfetto trace of cold starts, compile filters, zygote settings, and installs.
# Meant for a throwaway guest: it restarts adbd as root, the framework and changes settings.
#
#   scripts/soft-arm-starts.sh <serial> <out-dir>
#
# STARTS_PARTS (default `census trace filters knobs install`) picks the parts. Writes <out-dir>/starts.txt, one `key value...` a
# line: `MS` (a time), `START` (an `am start -W`), `FAIL`, `GUEST` (what the guest said), and the Perfetto traces beside it.
set -uo pipefail

serial=${1:?usage: soft-arm-starts.sh <serial> <out-dir>}
out=${2:?usage: soft-arm-starts.sh <serial> <out-dir>}
adb=${ADB:-adb}
parts=${STARTS_PARTS:-census trace filters knobs install}
mkdir -p "$out"
result=$out/starts.txt
: >"$result"
start=$SECONDS
settings=com.android.settings
settings_main=com.android.settings/.Settings

say() { echo "$*" | tee -a "$result"; }
phase() {
  say "PHASE $1 at $((SECONDS - start)) s"
  [ -z "${EMU_LOG:-}" ] || say "PHASE-LINE $1 $(wc -l <"$EMU_LOG")"
}
has() { [[ " $parts " == *" $1 "* ]]; }
sh_() {
  local t=$1
  shift
  timeout "$t" "$adb" -s "$serial" shell "$@" </dev/null | tr -d '\r'
}
# A root shell line's output into a file, with the first argument as its name in the result.
keep() {
  local name=$1 t=$2
  shift 2
  sh_ "$t" "$@" >"$out/$name.out" 2>&1 || say "FAIL $name"
}
now_ms() { date +%s%3N; }

# One cold start of a component: stopped, at the home screen, then `am start -W`.
cold() {
  local label=$1 component=$2 p text status total wait_
  p=${component%%/*}
  sh_ 120 "am force-stop $p; input keyevent HOME" >/dev/null
  sleep 3
  text=$(sh_ 600 "am start -W -n $component")
  status=$(echo "$text" | sed -n 's/^Status: //p')
  total=$(echo "$text" | sed -n 's/^TotalTime: //p')
  wait_=$(echo "$text" | sed -n 's/^WaitTime: //p')
  if [ "$status" = ok ] && [ -n "$wait_" ]; then
    say "START $label total ${total:-none} wait $wait_"
  else
    say "FAIL start $label: $(echo "$text" | tr '\n' ' ' | cut -c1-200)"
  fi
  sleep 5
  # Which compiled files the process maps, to confirm what runs.
  sh_ 60 "grep -hoE '[^ ]*\\.(odex|oat|vdex|art)\$' /proc/\$(pidof $p | cut -d' ' -f1)/maps | sort -u | tr '\\n' ' '" | sed "s/^/GUEST maps-$label /" | tee -a "$result"
}

# Waits for the framework to be up again after `stop; start`: a package manager that answers, then its broadcasts.
framework_up() {
  local from=$SECONDS
  sleep 20
  for _ in $(seq 1 90); do
    [ "$(sh_ 30 "getprop sys.boot_completed")" = 1 ] && [ -n "$(sh_ 60 "pm path android")" ] && break
    sleep 10
  done
  sh_ 900 "am wait-for-broadcast-idle" >/dev/null 2>&1 || say "FAIL broadcast-idle"
  sh_ 60 "input keyevent 82; wm dismiss-keyguard" >/dev/null
  say "MS framework-up $(((SECONDS - from) * 1000))"
  for _ in $(seq 1 40); do
    load=$(sh_ 60 "cat /proc/loadavg" | cut -d' ' -f1)
    [ -n "$load" ] && [ "${load%%.*}" -lt 2 ] && break
    sleep 30
  done
  sleep 30
}

phase wait
if ! timeout 900 "$adb" -s "$serial" wait-for-device; then
  say "FAIL adb never-answered"
  exit 1
fi
timeout 120 "$adb" -s "$serial" root </dev/null >>"$result" 2>&1
sleep 5
timeout 600 "$adb" -s "$serial" wait-for-device
sh_ 60 "logcat -G 16M; settings put system screen_off_timeout 2147483647; svc power stayon true; wm dismiss-keyguard; input keyevent 82"
# Right after adb answers, with the boot's own work still running: Messaging's and Settings' first starts, labeled `early`.
phase early
sh_ 60 "cat /proc/loadavg" | sed 's/^/GUEST loadavg-early /' | tee -a "$result"
for pkg in com.android.messaging $settings; do
  component=$(sh_ 120 "cmd package resolve-activity --brief -a android.intent.action.MAIN -c android.intent.category.LAUNCHER $pkg" | tail -1)
  case $component in */*) cold "early-${pkg##*.}" "$component" ;; *) say "SKIP $pkg no-launcher-activity" ;; esac
done
sh_ 900 "am wait-for-broadcast-idle" >/dev/null 2>&1 || say "FAIL broadcast-idle"
# Settled: the one-minute load average under 2, at most 30 minutes.
for _ in $(seq 1 60); do
  load=$(sh_ 60 "cat /proc/loadavg" | cut -d' ' -f1)
  [ -n "$load" ] && [ "${load%%.*}" -lt 2 ] && break
  sleep 30
done
sleep 30
sh_ 60 "cat /proc/loadavg" | sed 's/^/GUEST loadavg-settled /' | tee -a "$result"
phase settled

if has census; then
  # Who has the CPU right after the boot's broadcasts, and what the guest is set to.
  phase census
  keep props 120 "getprop"
  keep settings-dex 300 "dumpsys package $settings | grep -iE -A6 'dexopt state|Dexopt state'"
  keep system-oat 120 "ls -lR /system_ext/priv-app/Settings /system/framework/arm64 2>&1 | head -60"
  keep dalvik-cache 120 "ls -l /data/dalvik-cache/arm64 2>&1 | head -40; ls -ld /data/dalvik-cache/arm64/*boot* 2>&1 | head"
  keep disks 120 "for d in /sys/block/*; do echo \$d \$(cat \$d/queue/read_ahead_kb 2>/dev/null) \$(cat \$d/queue/scheduler 2>/dev/null); done; getconf PAGE_SIZE; cat /proc/cpuinfo | head -12; cat /proc/meminfo | head -12; mount | grep -E ' /(data|system|vendor) '"
  keep jobs 300 "dumpsys jobscheduler | grep -iE 'dexopt|running|idle|charging' | head -40"
  keep dexopt-job 300 "cmd package bg-dexopt-job --help 2>&1 | head -5; dumpsys package dexopt 2>&1 | head -120"
  # CPU time by process over 30 s of the guest's clock (toybox top has no per-thread total): /proc/<pid>/stat deltas.
  # shellcheck disable=SC2016
  keep cpu-by-process 300 '
snap() { for p in /proc/[0-9]*; do read -r line <$p/stat 2>/dev/null || continue; name=${line#*(}; name=${name%)*}; set -- ${line##*) }; echo "${p#/proc/} $name $((${12}+${13}))"; done; }
snap >/data/local/tmp/cpu1; cat /proc/loadavg; cat /proc/stat | head -1; sleep 30; snap >/data/local/tmp/cpu2; cat /proc/loadavg; cat /proc/stat | head -1
join -j1 <(sort /data/local/tmp/cpu1) <(sort /data/local/tmp/cpu2) 2>/dev/null | while read -r pid n a _ n2 b; do echo "$((b-a)) $pid $n"; done | sort -rn | head -25
cat /proc/pressure/cpu /proc/pressure/io /proc/pressure/memory 2>&1'
  say "CENSUS $(head -3 "$out/cpu-by-process.out" | tr '\n' ' ')"
fi

if has trace; then
  phase trace
  cat >"$out/trace.cfg" <<'CFG'
buffers { size_kb: 131072 fill_policy: DISCARD }
data_sources { config { name: "linux.ftrace" ftrace_config {
  ftrace_events: "sched/sched_switch"
  ftrace_events: "sched/sched_waking"
  ftrace_events: "sched/sched_process_exit"
  ftrace_events: "sched/sched_process_free"
  ftrace_events: "task/task_newtask"
  ftrace_events: "task/task_rename"
  ftrace_events: "binder/binder_transaction"
  ftrace_events: "binder/binder_transaction_received"
  ftrace_events: "mm_event/mm_event_record"
  ftrace_events: "filemap/mm_filemap_add_to_page_cache"
  ftrace_events: "block/block_rq_issue"
  ftrace_events: "block/block_rq_complete"
  atrace_categories: "am"
  atrace_categories: "wm"
  atrace_categories: "view"
  atrace_categories: "res"
  atrace_categories: "dalvik"
  atrace_categories: "binder_driver"
  atrace_categories: "pm"
  atrace_categories: "ss"
  atrace_categories: "gfx"
  atrace_categories: "input"
  atrace_categories: "sm"
  atrace_apps: "*"
} } }
data_sources { config { name: "linux.process_stats" process_stats_config { scan_all_processes_on_start: true proc_stats_poll_ms: 2000 } } }
CFG
  timeout 120 "$adb" -s "$serial" push "$out/trace.cfg" /data/local/tmp/trace.cfg </dev/null >/dev/null
  # `traced` may be off: then there is no trace, and the rest goes on.
  sh_ 60 "getprop persist.traced.enable; pidof traced; which perfetto" | sed 's/^/GUEST traced /' | tee -a "$result"
  traced_start() {
    # $1 the trace's name, $2 the app component, $3 the seconds to trace after the start returns
    local name=$1 pid
    pid=$(sh_ 60 "perfetto --txt -c /data/local/tmp/trace.cfg -o /data/misc/perfetto-traces/$name.pftrace --background")
    say "GUEST perfetto $name pid ${pid:-none}"
    sleep 15
    cold "$name" "$2"
    sleep "$3"
    sh_ 60 "kill -TERM $pid; sleep 20; ls -l /data/misc/perfetto-traces/$name.pftrace" | tee -a "$result"
    timeout 900 "$adb" -s "$serial" pull "/data/misc/perfetto-traces/$name.pftrace" "$out/$name.pftrace" </dev/null >/dev/null || say "FAIL pull $name"
    sh_ 60 "rm -f /data/misc/perfetto-traces/$name.pftrace"
  }
  # The first start of Settings since the boot, then a second cold start; and Messaging, a small app.
  traced_start settings-first "$settings_main" 20
  traced_start settings-cold "$settings_main" 20
  msg=$(sh_ 120 "cmd package resolve-activity --brief -a android.intent.action.MAIN -c android.intent.category.LAUNCHER com.android.messaging" | tail -1)
  case $msg in */*) traced_start messaging-first "$msg" 20 ;; *) say "SKIP messaging no-launcher-activity" ;; esac
fi

if has filters; then
  # One app under each compile filter: what it costs to compile, and what a cold start is after. `reset` puts the image's own back.
  phase filters
  for pkg in $settings com.android.messaging; do
    component=$(sh_ 120 "cmd package resolve-activity --brief -a android.intent.action.MAIN -c android.intent.category.LAUNCHER $pkg" | tail -1)
    case $component in */*) ;; *) continue ;; esac
    label=${pkg##*.}
    for mode in reset extract verify speed-profile speed; do
      from=$(now_ms)
      if [ "$mode" = reset ]; then
        sh_ 1800 "cmd package compile --reset $pkg" >"$out/compile-$label-$mode.out" 2>&1
      else
        sh_ 1800 "cmd package compile -m $mode -f $pkg" >"$out/compile-$label-$mode.out" 2>&1
      fi
      say "MS compile-$label-$mode $(($(now_ms) - from))"
      sh_ 120 "dumpsys package $pkg | grep -iE -A3 'Dexopt state' | tr '\n' ' '" | sed "s/^/GUEST dexopt-$label-$mode /" | tee -a "$result"
      for round in 1 2 3; do cold "$label-$mode-$round" "$component"; done
    done
  done
fi

if has knobs; then
  # Zygote settings: each set is applied, the framework restarted, and Settings started cold three times. The first and last
  # sets are the image's own, so that the guest's drift shows.
  phase knobs
  sets=${STARTS_KNOBS:-"base|usap|jit_lo|heap|jit_off|gc_cc|base"}
  declare -A knob=(
    [base]=""
    [usap]="dalvik.vm.usap_pool_enabled=true persist.device_config.runtime_native.usap_pool_enabled=true dalvik.vm.usap_pool_size_max=2 dalvik.vm.usap_pool_size_min=1 dalvik.vm.usap_refill_threshold=1"
    [jit_lo]="dalvik.vm.jitthreshold=200 dalvik.vm.jit.warmupthreshold=100"
    [heap]="dalvik.vm.heapstartsize=32m dalvik.vm.heapminfree=2m dalvik.vm.heaptargetutilization=0.9"
    [jit_off]="dalvik.vm.usejit=false"
    [gc_cc]="dalvik.vm.gctype=CC"
  )
  IFS='|' read -ra list <<<"$sets"
  n=0
  for name in "${list[@]}"; do
    n=$((n + 1))
    props=${knob[$name]-}
    say "KNOBS $n $name: $props"
    for kv in $props; do sh_ 60 "setprop ${kv%%=*} ${kv#*=}" >/dev/null; done
    sh_ 60 "stop; start" >/dev/null 2>&1
    framework_up
    say "GUEST knob-$n-$name load $(sh_ 60 "cat /proc/loadavg") usap-processes $(sh_ 60 "ps -A | grep -c usap")"
    for round in 1 2 3; do cold "knob-$n-$name-$round" "$settings_main"; done
    for kv in $props; do sh_ 60 "setprop ${kv%%=*} ''" >/dev/null; done
  done
fi

if has install; then
  # The guest's own install of an app it already has (Settings' APK, a same-signature update): through adb and from a file in the guest.
  phase install
  apk=$(sh_ 60 "pm path $settings | head -1" | sed 's/^package://')
  say "GUEST apk $apk"
  timeout 300 "$adb" -s "$serial" pull "$apk" "$out/base.apk" </dev/null >/dev/null || say "FAIL pull apk"
  say "GUEST apk-bytes $(stat -c %s "$out/base.apk")"
  from=$(now_ms)
  timeout 1800 "$adb" -s "$serial" install -r "$out/base.apk" </dev/null >"$out/install-adb.out" 2>&1
  say "MS install-adb $(($(now_ms) - from))"
  say "GUEST install-adb $(tr '\n' ' ' <"$out/install-adb.out" | cut -c1-200)"
  sh_ 120 "dumpsys package $settings | grep -iE -A3 'Dexopt state' | tr '\n' ' '" | sed 's/^/GUEST dexopt-after-install /' | tee -a "$result"
  for round in 1 2 3; do cold "settings-after-install-$round" "$settings_main"; done
  timeout 300 "$adb" -s "$serial" push "$out/base.apk" /data/local/tmp/base.apk </dev/null >/dev/null
  from=$(now_ms)
  sh_ 1800 "pm install -r /data/local/tmp/base.apk" >"$out/install-pm.out" 2>&1
  say "MS install-pm $(($(now_ms) - from))"
  from=$(now_ms)
  sh_ 1800 "pm install -r --skip-verification /data/local/tmp/base.apk" >"$out/install-pm-skip.out" 2>&1 || true
  say "MS install-pm-2 $(($(now_ms) - from))"
  from=$(now_ms)
  sh_ 1800 "pm install -r -d --install-reason 0 /data/local/tmp/base.apk" >"$out/install-pm-3.out" 2>&1 || true
  say "MS install-pm-3 $(($(now_ms) - from))"
  timeout 600 "$adb" -s "$serial" logcat -d -b main,system -v threadtime -s PackageManager:I PackageInstaller:I installd:I dex2oat:I ArtService:I </dev/null | tail -150 >"$out/install-logcat.txt"
fi

phase collect
timeout 600 "$adb" -s "$serial" logcat -d -b main,system,crash,events -v threadtime </dev/null >"$out/starts-logcat.txt" || say "FAIL logcat"
say "SEEN-COUNT fatal-exception $(grep -c 'FATAL EXCEPTION' "$out/starts-logcat.txt")"
say "SEEN-COUNT anr $(grep -cE ' am_anr |ANR in ' "$out/starts-logcat.txt")"
phase end
