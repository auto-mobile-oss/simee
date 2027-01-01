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
# Each part sets the state it needs (an app's compile filter) and says which in the file. Settings the parts take:
#   STARTS_TRACE_STATES   compile filters to trace Settings under, in order (default `verify speed`)
#   STARTS_FILTERS        filters of the `filters` part, in order; one may come twice (default `reset verify speed-profile speed verify speed`)
#   STARTS_ROUNDS         cold starts under each filter (default 5)
#   STARTS_KNOBS          zygote settings of the `knobs` part, `|` between sets (default `base|usap|usap|base`)
#   STARTS_KNOB_ROUNDS    cold starts in each set (default 12)
#   STARTS_INSTALLS       `pm.dexopt.install` values, one install each (default `default verify skip default verify skip`)
#   STARTS_INSTALL_APPS   apps whose own APK is installed over itself (default `settings messaging`)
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

# What the guest runs is pushed as files: a long command through `adb shell` meets the shell's quoting twice.
guest_scripts() {
  cat >"$out/cpu.sh" <<'GUEST_SH'
# CPU ticks (utime + stime) of every process over 30 s: "<ticks> <pid> <name>", the largest first.
snap() {
  for p in /proc/[0-9]*; do
    read -r line <"$p/stat" 2>/dev/null || continue
    name=${line#*(}
    name=${name%)*}
    rest=${line##*) }
    set -- $rest
    echo "${p#/proc/} $((${12} + ${13})) $name"
  done
}
snap >/data/local/tmp/cpu1
cat /proc/loadavg
head -1 /proc/stat
sleep 30
snap >/data/local/tmp/cpu2
cat /proc/loadavg
head -1 /proc/stat
while read -r pid t2 name; do
  t1=$(grep "^$pid " /data/local/tmp/cpu1 | head -1 | cut -d' ' -f2)
  echo "$((t2 - ${t1:-0})) $pid $name"
done </data/local/tmp/cpu2 | sort -rn | head -25
cat /proc/pressure/cpu /proc/pressure/io /proc/pressure/memory 2>&1
GUEST_SH
  cat >"$out/pidstat.sh" <<'GUEST_SH'
# What a process and its main and render threads have used since they began: page faults, ticks, scheduler time (ns run, ns
# waiting for a CPU, time slices), context switches. $1 is the pid.
pid=$1
one() {
  tid=$1
  label=$2
  read -r line <"/proc/$pid/task/$tid/stat" || return 0
  rest=${line##*) }
  set -- $rest
  minflt=$8
  majflt=${10}
  ticks=$((${12} + ${13}))
  sched=$(cat "/proc/$pid/task/$tid/schedstat" 2>/dev/null)
  ctx=$(grep -E 'ctxt_switches' "/proc/$pid/task/$tid/status" | tr -s '\t\n ' ' ')
  echo "$label minflt $minflt majflt $majflt ticks $ticks schedstat $sched ctx $ctx"
}
one "$pid" main
for t in /proc/$pid/task/*; do
  tid=${t##*/}
  comm=$(cat "$t/comm" 2>/dev/null)
  case $comm in RenderThread | HeapTaskDaemon | Jit*thread*pool | "Jit thread pool") one "$tid" "$(echo "$comm" | tr ' ' '_')" ;; *) ;; esac
done
GUEST_SH
  timeout 120 "$adb" -s "$serial" push "$out/cpu.sh" "$out/pidstat.sh" /data/local/tmp/ </dev/null >/dev/null || say "FAIL push-scripts"
}

# One cold start of a component: stopped, at the home screen, then `am start -W`.
cold() {
  local label=$1 component=$2 p text status total wait_ pid
  p=${component%%/*}
  sh_ 120 "am force-stop $p; input keyevent HOME" >/dev/null
  sleep 3
  [ -z "${USAP_CHECK:-}" ] || say "GUEST usap-before-$label $(sh_ 30 "pidof usap64 usap32 | wc -w")"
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
  pid=$(sh_ 30 "pidof $p" | cut -d' ' -f1)
  if [ -n "$pid" ]; then
    # Which compiled files the process maps, to confirm what runs; and what it and its threads have used.
    sh_ 60 "grep -hoE '[^ ]*\\.(odex|oat|vdex|art)\$' /proc/$pid/maps | sort -u | tr '\\n' ' '" | sed "s/^/GUEST maps-$label /" | tee -a "$result"
    sh_ 60 "sh /data/local/tmp/pidstat.sh $pid" | sed "s/^/GUEST pidstat-$label /" | tee -a "$result"
  fi
}

# Waits until the guest is quiet: the broadcasts idle, the one-minute load average under 2 (at most $1 half minutes).
settle() {
  sh_ 900 "am wait-for-broadcast-idle" >/dev/null 2>&1 || say "FAIL broadcast-idle"
  for _ in $(seq 1 "${1:-60}"); do
    load=$(sh_ 60 "cat /proc/loadavg" | cut -d' ' -f1)
    [ -n "$load" ] && [ "${load%%.*}" -lt 2 ] && break
    sleep 30
  done
  sleep 30
}

launcher() { sh_ 120 "cmd package resolve-activity --brief -a android.intent.action.MAIN -c android.intent.category.LAUNCHER $1" | tail -1; }

# The app's compile state as ART reports it, and which compiled files exist.
dexopt_state() {
  sh_ 120 "dumpsys package $2 | grep -iE -A3 'Dexopt state' | tr '\n' ' '" | sed "s/^/GUEST dexopt-$1 /" | tee -a "$result"
  sh_ 120 "dumpsys package dexopt | grep -F -A6 '[$2]' | head -9 | tr '\n' ' '" | sed "s/^/GUEST dexopt-dump-$1 /" | tee -a "$result"
}

# Compiles an app with a filter (`reset`: the image's own state, profiles cleared) and says what ART then reports.
set_filter() {
  local pkg=$1 mode=$2 label=$3 from
  from=$(now_ms)
  if [ "$mode" = reset ]; then
    sh_ 1800 "cmd package compile --reset $pkg" >"$out/compile-$label.out" 2>&1
  else
    sh_ 1800 "cmd package compile -m $mode -f $pkg" >"$out/compile-$label.out" 2>&1
  fi
  say "MS compile-$label $(($(now_ms) - from))"
  dexopt_state "$label" "$pkg"
}

# Gives an app a profile of its own: starts it, uses it, and has ART save it (SIGUSR1 forces a save in the app's process).
make_profile() {
  local pkg=$1 component=$2 label=$3 pid cur n size
  sh_ 120 "am force-stop $pkg; input keyevent HOME" >/dev/null
  sh_ 600 "am start -W -n $component" >/dev/null
  sleep 20
  for _ in 1 2 3; do
    sh_ 60 "input swipe 540 1700 540 500 300; input swipe 540 500 540 1700 300" >/dev/null
    sleep 5
  done
  cur=/data/misc/profiles/cur/0/$pkg/primary.prof
  for n in 1 2 3; do
    pid=$(sh_ 30 "pidof $pkg" | cut -d' ' -f1)
    [ -z "$pid" ] || sh_ 30 "kill -USR1 $pid" >/dev/null
    sleep 15
    size=$(sh_ 30 "stat -c %s $cur 2>&1")
    [[ $size =~ ^[1-9][0-9]*$ ]] && break
  done
  say "GUEST profile-$label cur $(sh_ 30 "stat -c %s $cur 2>&1") ref $(sh_ 30 "stat -c %s /data/misc/profiles/ref/$pkg/primary.prof 2>&1")"
  sh_ 120 "/apex/com.android.art/bin/profman --dump-only --profile-file=$cur 2>&1 | tail -4 | tr '\n' ' '" | sed "s/^/GUEST profile-dump-$label /" | tee -a "$result"
  sh_ 60 "pidof $pkg | xargs kill -9; am force-stop $pkg" >/dev/null
}

# Waits for the framework to be up again after `stop; start`: a package manager that answers, then its broadcasts.
framework_up() {
  local from=$SECONDS
  sleep 20
  for _ in $(seq 1 90); do
    [ "$(sh_ 30 "getprop sys.boot_completed")" = 1 ] && [ -n "$(sh_ 60 "pm path android")" ] && break
    sleep 10
  done
  sh_ 60 "input keyevent 82; wm dismiss-keyguard" >/dev/null
  say "MS framework-up $(((SECONDS - from) * 1000))"
  settle 40
}

# Puts both apps in the image's own compile state, so that no earlier part's compiling carries over.
reset_apps() {
  for pkg in $settings com.android.messaging; do set_filter "$pkg" reset "reset-${pkg##*.}-$1"; done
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
guest_scripts
# Right after adb answers, with the boot's own work still running: Messaging's and Settings' first starts, labeled `early`.
phase early
sh_ 60 "cat /proc/loadavg" | sed 's/^/GUEST loadavg-early /' | tee -a "$result"
for pkg in com.android.messaging $settings; do
  component=$(launcher "$pkg")
  case $component in */*) cold "early-${pkg##*.}" "$component" ;; *) say "SKIP $pkg no-launcher-activity" ;; esac
done
settle 60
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
  keep cpu-by-process 600 "sh /data/local/tmp/cpu.sh"
  say "CENSUS $(head -3 "$out/cpu-by-process.out" | tr '\n' ' ')"
fi

if has trace; then
  phase trace
  cat >"$out/trace.cfg" <<'CFG'
buffers { size_kb: 102400 fill_policy: DISCARD }
data_sources { config { name: "linux.ftrace" ftrace_config {
  ftrace_events: "sched/sched_switch"
  ftrace_events: "sched/sched_waking"
  ftrace_events: "sched/sched_blocked_reason"
  ftrace_events: "sched/sched_process_exit"
  ftrace_events: "sched/sched_process_free"
  ftrace_events: "task/task_newtask"
  ftrace_events: "task/task_rename"
  ftrace_events: "binder/binder_transaction"
  ftrace_events: "binder/binder_transaction_received"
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
  atrace_apps: "*"
} } }
data_sources { config { name: "linux.process_stats" process_stats_config { scan_all_processes_on_start: true proc_stats_poll_ms: 2000 } } }
CFG
  # `traced` may be off: then there is no trace, and the rest goes on.
  sh_ 60 "getprop persist.traced.enable; pidof traced; which perfetto" | sed 's/^/GUEST traced /' | tee -a "$result"
  # Starts Perfetto in the background and prints its pid. SELinux lets `perfetto` read a config from standard input or from
  # /data/misc/perfetto-configs, not from /data/local/tmp; the last try is its built-in categories, no config file.
  perfetto_start() {
    local name=$1 pid try
    for try in stdin dir categories; do
      case $try in
        stdin) pid=$(timeout 120 "$adb" -s "$serial" shell "perfetto --txt -c - -o /data/misc/perfetto-traces/$name.pftrace --background" <"$out/trace.cfg" 2>&1 | tr -d '\r' | tail -1) ;;
        dir)
          timeout 120 "$adb" -s "$serial" push "$out/trace.cfg" /data/misc/perfetto-configs/trace.cfg </dev/null >/dev/null 2>&1
          pid=$(sh_ 120 "perfetto --txt -c /data/misc/perfetto-configs/trace.cfg -o /data/misc/perfetto-traces/$name.pftrace --background 2>&1" | tail -1)
          ;;
        *) pid=$(sh_ 120 "perfetto -o /data/misc/perfetto-traces/$name.pftrace -b 100mb -t 60s --background sched freq idle am wm gfx view binder_driver dalvik res pm ss input 2>&1" | tail -1) ;;
      esac
      sleep 3
      if [[ $pid =~ ^[0-9]+$ ]] && [ -n "$(sh_ 30 "ls /proc/$pid >/dev/null 2>&1 && echo up")" ]; then
        say "GUEST perfetto $name via $try pid $pid" >&2
        echo "$pid"
        return 0
      fi
      say "FAIL perfetto $name via $try: ${pid:0:200}" >&2
    done
    return 1
  }
  traced_start() {
    # $1 the trace's name, $2 the app component, $3 the seconds to trace after the start returns
    local name=$1 pid
    if pid=$(perfetto_start "$name"); then
      sleep 10
      cold "$name" "$2"
      sleep "$3"
      sh_ 60 "kill -TERM $pid" >/dev/null
      sleep 20
      sh_ 600 "gzip -1 -f /data/misc/perfetto-traces/$name.pftrace; ls -l /data/misc/perfetto-traces/$name.pftrace.gz" | tee -a "$result"
      timeout 900 "$adb" -s "$serial" pull "/data/misc/perfetto-traces/$name.pftrace.gz" "$out/$name.pftrace.gz" </dev/null >/dev/null || say "FAIL pull $name"
      sh_ 60 "rm -f /data/misc/perfetto-traces/$name.pftrace*"
    else
      cold "$name" "$2"
    fi
  }
  # Settings under each compile state in turn (`STARTS_TRACE_STATES`): its first start, then two later ones, each in a
  # trace of its own; then Messaging, a small app, after its first start.
  for state in ${STARTS_TRACE_STATES:-verify speed}; do
    set_filter $settings "$state" "trace-settings-$state"
    settle 40
    for n in first second third; do traced_start "settings-$state-$n" "$settings_main" 15; done
  done
  set_filter com.android.messaging reset trace-messaging
  settle 40
  msg=$(launcher com.android.messaging)
  case $msg in */*) traced_start messaging-first "$msg" 15 ;; *) say "SKIP messaging no-launcher-activity" ;; esac
fi

if has filters; then
  # One app under each compile filter: what it costs to compile, and what a cold start is after. `reset` puts the image's own
  # back. A filter may come twice in the list, to see the order's drift; `speed-profile` gets the app's own profile first.
  phase filters
  rounds=${STARTS_ROUNDS:-5}
  for pkg in $settings com.android.messaging; do
    component=$(launcher "$pkg")
    case $component in */*) ;; *) continue ;; esac
    label=${pkg##*.}
    idx=0
    for mode in ${STARTS_FILTERS:-reset verify speed-profile speed verify speed}; do
      idx=$((idx + 1))
      if [ "$mode" = speed-profile ]; then
        make_profile "$pkg" "$component" "$label-$idx"
      fi
      set_filter "$pkg" "$mode" "$label-$mode-$idx"
      settle 40
      for round in $(seq 1 "$rounds"); do cold "$label-$mode-$idx-$round" "$component"; done
    done
  done
fi

if has knobs; then
  # Zygote settings: each set is applied, the framework restarted, and Settings started cold `STARTS_KNOB_ROUNDS` times. The
  # default sets, `base|usap|usap|base`, are each order of the pair twice over, so that the guest's drift shows. The apps start
  # in the image's own compile state.
  phase knobs
  reset_apps knobs
  sets=${STARTS_KNOBS:-"base|usap|usap|base"}
  rounds=${STARTS_KNOB_ROUNDS:-12}
  declare -A knob=(
    [base]=""
    [usap]="dalvik.vm.usap_pool_enabled=true persist.device_config.runtime_native.usap_pool_enabled=true dalvik.vm.usap_pool_size_max=2 dalvik.vm.usap_pool_size_min=1 dalvik.vm.usap_refill_threshold=1"
    [jit_lo]="dalvik.vm.jitthreshold=200"
    [heap]="dalvik.vm.heapstartsize=32m dalvik.vm.heapminfree=2m dalvik.vm.heaptargetutilization=0.9"
    [jit_off]="dalvik.vm.usejit=false"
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
    say "GUEST knob-$n-$name load $(sh_ 60 "cat /proc/loadavg") usap-processes $(sh_ 60 "pidof usap64 usap32 | wc -w") memavailable-kb $(sh_ 60 "sed -n 's/^MemAvailable: *\([0-9]*\) kB/\1/p' /proc/meminfo")"
    # What a pooled process costs: its share of memory (Pss) and what only it holds (private pages), kB.
    keep "usap-mem-$n-$name" 120 "for p in \$(pidof usap64 usap32); do echo pid \$p; grep -E '^(Pss|Private_Dirty|Private_Clean):' /proc/\$p/smaps_rollup; done"
    for round in $(seq 1 "$rounds"); do USAP_CHECK=1 cold "knob-$n-$name-$round" "$settings_main"; done
    for kv in $props; do sh_ 60 "setprop ${kv%%=*} ''" >/dev/null; done
  done
fi

if has install; then
  # An app's own APK installed over itself (a same-signature update), through adb, with what the guest's install compiles
  # set by `pm.dexopt.install` (`default`: the image's own, `skip`: no `dex2oat`). Then five cold starts straight after the
  # install, as a developer's next step, and the compile state ART reports.
  phase install
  default_filter=$(sh_ 60 "getprop pm.dexopt.install")
  say "GUEST pm.dexopt.install-image ${default_filter:-unset}"
  for app in ${STARTS_INSTALL_APPS:-settings messaging}; do
    pkg=com.android.$app
    component=$(launcher "$pkg")
    case $component in */*) ;; *) continue ;; esac
    paths=$(sh_ 60 "pm path $pkg")
    if [ "$(echo "$paths" | wc -l)" != 1 ]; then
      say "SKIP install-$app apk-has-splits"
      continue
    fi
    apk=${paths#package:}
    timeout 300 "$adb" -s "$serial" pull "$apk" "$out/$app.apk" </dev/null >/dev/null || say "FAIL pull apk $app"
    say "GUEST apk-$app $apk bytes $(stat -c %s "$out/$app.apk")"
    i=0
    for arm in ${STARTS_INSTALLS:-default verify skip default verify skip}; do
      i=$((i + 1))
      if [ "$arm" = default ]; then
        sh_ 60 "setprop pm.dexopt.install '$default_filter'" >/dev/null
      else
        sh_ 60 "setprop pm.dexopt.install $arm" >/dev/null
      fi
      say "GUEST prop-$app-$i-$arm pm.dexopt.install=$(sh_ 60 "getprop pm.dexopt.install")"
      sh_ 120 "am force-stop $pkg; input keyevent HOME" >/dev/null
      settle 40
      from=$(now_ms)
      timeout 1800 "$adb" -s "$serial" install -r "$out/$app.apk" </dev/null >"$out/install-$app-$i.out" 2>&1
      say "MS install-$app-$i-$arm $(($(now_ms) - from))"
      say "GUEST install-$app-$i-$arm $(tr '\n' ' ' <"$out/install-$app-$i.out" | cut -c1-200)"
      dexopt_state "install-$app-$i-$arm" "$pkg"
      sh_ 120 "ls -l \$(dirname \$(pm path $pkg | head -1 | sed 's/^package://'))/oat/arm64 2>&1 | tr '\n' ' '" | sed "s/^/GUEST oat-$app-$i-$arm /" | tee -a "$result"
      sh_ 120 "logcat -d -v threadtime -t 400 -s dex2oat:I ArtService:I installd:I 2>&1 | tail -30" >"$out/install-logcat-$app-$i-$arm.txt"
      for round in 1 2 3 4 5; do cold "inst-$app-$i-$arm-$round" "$component"; done
    done
  done
  sh_ 60 "setprop pm.dexopt.install '$default_filter'" >/dev/null
fi

phase collect
timeout 600 "$adb" -s "$serial" logcat -d -b main,system,crash,events -v threadtime </dev/null >"$out/starts-logcat.txt" || say "FAIL logcat"
say "SEEN-COUNT fatal-exception $(grep -c 'FATAL EXCEPTION' "$out/starts-logcat.txt")"
say "SEEN-COUNT anr $(grep -cE ' am_anr |ANR in ' "$out/starts-logcat.txt")"
phase end
