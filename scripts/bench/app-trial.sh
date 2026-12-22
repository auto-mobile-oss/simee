# shellcheck shell=bash
# Sourced by fork-renderer-trial.sh when APP_MODE is set; one-off, not for merging.
#   race: starts and force-stops Settings pages and every other launchable app at a planned list of
#         delays, on the guest's own clock, and keeps the service, process and crash events.
#   apps: opens every launchable app, scrolls it and leaves it, with no force-stop while it starts.
guest() { with_timeout "$BENCH_ADB" -s "$serial" shell "$@" </dev/null 2>/dev/null | tr -d '\r'; }

# Every launchable activity but Settings, as package/activity, and grants each app its permissions.
app_list() {
  local pkg perm
  guest cmd package query-activities --brief -a android.intent.action.MAIN -c android.intent.category.LAUNCHER |
    sed 's/^ *//' | grep / | grep -v '^com.android.settings/' | sort -u >"$BENCH_WORK/apps.txt"
  cut -d/ -f1 "$BENCH_WORK/apps.txt" | sort -u >"$BENCH_WORK/pkgs.txt"
  while read -r pkg; do
    guest dumpsys package "$pkg" | sed -n 's/^ *\(android\.permission\.[A-Z_]*\): granted=false.*/\1/p' | sort -u >"$BENCH_WORK/perms.txt"
    while read -r perm; do guest pm grant "$pkg" "$perm" >/dev/null; done <"$BENCH_WORK/perms.txt"
  done <"$BENCH_WORK/pkgs.txt"
  cp "$BENCH_WORK/apps.txt" "$evidence/apps.txt"
  guest settings put global hide_error_dialogs 1
}

events() { # FILE: this boot's service, process, resume, force-stop and crash events
  guest logcat -d -v epoch -b events,system,crash,main |
    grep -E 'SWEEP|permissioncontroller|am_(create|destroy)_service|am_crash|am_anr|am_proc_(start|bound|died)|wm_on_resume|Force stopping|FATAL EXCEPTION|Fatal signal|AndroidRuntime|DEBUG   :|ANR in' |
    gzip >"$1"
}

# The client behind the permission service, from system_server and from binder's own call stacks.
who_binds() {
  local t="$evidence/$BENCH_ROUND-$ARM-who"
  guest am force-stop com.android.settings
  # Frozen cached processes would time the dump out before it reaches Settings.
  guest settings put global cached_apps_freezer disabled
  guest am kill-all
  sleep 2
  guest am trace-ipc start >"$t.txt"
  guest am start -W -n com.android.settings/.Settings >/dev/null
  sleep 3
  guest dumpsys activity services com.android.permissioncontroller >>"$t.txt"
  guest am trace-ipc stop --dump-file /data/local/tmp/ipc.txt >>"$t.txt"
  sleep 5
  guest cat /data/local/tmp/ipc.txt | gzip >"$t-ipc.txt.gz"
  guest settings put global cached_apps_freezer enabled
  guest am force-stop com.android.settings
}

race_mode() {
  local t="$evidence/$BENCH_ROUND-$ARM" i
  app_list
  guest logcat -G 16M
  guest setprop debug.hwui.renderer skiavk
  [ "$BENCH_ROUND" = 1 ] && who_binds
  # The same plan for every arm of this round and replica.
  python3 -I - "$BENCH_ROUND" "${REPLICA:-1}" "$BENCH_WORK/apps.txt" "${RACE_SCALE:-1}" >"$evidence/$BENCH_ROUND-plan.txt" <<'PY'
import random, sys
r = random.Random(int(sys.argv[1]) * 1000 + int(sys.argv[2]))
apps, k = open(sys.argv[3]).read().split(), float(sys.argv[4])
delays = [round(.3 + .1 * i, 1) for i in range(13)]
plan = []
for page in ('home', 'appinfo', 'apps'):
    for d in delays:
        plan += [(page, d)] * round({'home': 8, 'appinfo': 8, 'apps': 3}[page] * k)
for a in apps:
    for d in (.4, .8, 1.2):
        plan += [(a, d)] * max(1, round(2 * k))
r.shuffle(plan)
for s, d in plan:
    print(s, d)
PY
  cat >"$BENCH_WORK/sweep.sh" <<'SH'
n=0
while read -r s d; do
  n=$((n + 1))
  p=com.android.settings
  log -t SWEEP "start $n $s $d"
  case $s in
    home) am start -n com.android.settings/.Settings ;;
    appinfo) am start -a android.settings.APPLICATION_DETAILS_SETTINGS -d package:com.android.contacts ;;
    apps) am start -a android.settings.APPLICATION_SETTINGS ;;
    *) p=${s%%/*}; am start -n "$s" ;;
  esac </dev/null >/dev/null 2>&1
  log -t SWEEP "started $n"
  sleep "$d"
  log -t SWEEP "stop $n"
  am force-stop "$p" </dev/null >/dev/null 2>&1
  sleep 0.3
done </data/local/tmp/plan.txt
sleep 3
log -t SWEEP "end $n"
echo "$n" >/data/local/tmp/sweep.done
SH
  with_timeout "$BENCH_ADB" -s "$serial" push "$BENCH_WORK/sweep.sh" /data/local/tmp/sweep.sh >/dev/null 2>&1
  with_timeout "$BENCH_ADB" -s "$serial" push "$evidence/$BENCH_ROUND-plan.txt" /data/local/tmp/plan.txt >/dev/null 2>&1
  guest 'nohup sh /data/local/tmp/sweep.sh >/dev/null 2>&1 &'
  for i in $(seq 1 360); do
    [ -n "$(guest cat /data/local/tmp/sweep.done)" ] && break
    kill -0 "$BOOT_PID" 2>/dev/null || break
    sleep 5
  done
  [ -n "$(guest cat /data/local/tmp/sweep.done)" ] || problem "the sweep did not finish"
  events "$t-events.txt.gz"
  bench_sample "$ARM" "permissioncontroller crashes" "$(zcat "$t-events.txt.gz" | grep -c 'am_crash.*permissioncontroller')"
  bench_sample "$ARM" "all crashes" "$(zcat "$t-events.txt.gz" | grep -c 'am_crash')"
}

# Something to draw: contacts, photos and a long page, then each app opened once, past its first run.
app_content() {
  local comp i
  cat >"$BENCH_WORK/content.sh" <<'SH'
for i in $(seq 1 40); do
  content insert --uri content://com.android.contacts/raw_contacts --bind account_type:n: --bind account_name:n:
  content insert --uri content://com.android.contacts/data --bind raw_contact_id:i:$i --bind mimetype:s:vnd.android.cursor.item/name --bind "data1:s:Person $i Example"
done
mkdir -p /sdcard/Pictures
for i in $(seq 1 12); do cp /data/local/tmp/photo.png /sdcard/Pictures/photo$i.png; done
content call --uri content://media --method scan_volume --arg external_primary
SH
  with_timeout "$BENCH_ADB" -s "$serial" push "$BENCH_WORK/content.sh" /data/local/tmp/content.sh >/dev/null 2>&1
  with_timeout "$BENCH_ADB" -s "$serial" push "$evidence/$BENCH_ROUND-$ARM-launcher.png" /data/local/tmp/photo.png >/dev/null 2>&1
  BENCH_CALL_TIMEOUT=240 guest sh /data/local/tmp/content.sh >"$evidence/$BENCH_ROUND-$ARM-content.txt" 2>&1
  while read -r comp <&4; do
    guest am start -W -n "$comp" >/dev/null
    sleep 5
    case $comp in
      com.android.camera2/*) guest input tap 360 1205 ;;
      com.android.messaging/*) guest input tap 580 838 ;;
    esac
    sleep 1
    guest input keyevent HOME
  done 4<"$BENCH_WORK/all.txt"
  sleep 5
}

# app_scroll NAME PACKAGE COMPONENT HWUI
app_scroll() {
  local name=$1 pkg=$2 comp=$3 hwui=$4 i stats frames total rt p t="$evidence/$BENCH_ROUND-$ARM-$1-$4"
  guest setprop debug.hwui.renderer "$hwui"
  guest log -t SWEEP "app $name $hwui"
  if [ "$name" = launcher3 ]; then
    guest am force-stop "$pkg"
    sleep 1
    guest input keyevent HOME
  else
    guest am force-stop "$pkg"
    if [ "$name" = webview_shell ]; then guest am start -W -n "$comp"  -d "'$page'" >/dev/null; else guest am start -W -n "$comp" >/dev/null; fi
  fi
  sleep 4
  [ "$name" = messaging ] && guest input tap 580 838 && sleep 1
  with_timeout "$BENCH_ADB" -s "$serial" exec-out screencap -p >"$t.png" 2>/dev/null
  guest dumpsys gfxinfo "$pkg" reset >/dev/null
  guest dumpsys SurfaceFlinger --timestats -clear -enable >/dev/null
  threads "$BENCH_WORK/a.json"
  for i in 1 2 3 4 5 6; do
    guest input swipe 360 1000 360 300 250
    sleep 0.6
    guest input swipe 360 300 360 1000 250
    sleep 0.6
  done
  threads "$BENCH_WORK/b.json"
  guest dumpsys SurfaceFlinger --timestats -dump | head -40 >"$t-sf.txt"
  stats=$(guest dumpsys gfxinfo "$pkg")
  bench_sample "$ARM" "$name $hwui: screen frames" "$(sed -n 's/^totalFrames = //p' "$t-sf.txt" | head -1)"
  read -r total rt < <(cpu_between "$BENCH_WORK/a.json" "$BENCH_WORK/b.json" "$BENCH_WORK/t.json")
  frames=$(printf '%s\n' "$stats" | sed -n 's/^Total frames rendered: //p' | awk '{ n += $1 } END { print n + 0 }')
  bench_sample "$ARM" "$name $hwui: emu CPU, s" "${total:-failed}"
  bench_sample "$ARM" "$name $hwui: frames" "$frames"
  if [ "$frames" -ge 100 ]; then
    bench_sample "$ARM" "$name $hwui: emu CPU per frame, ms" "$(awk -v c="$total" -v f="$frames" 'BEGIN { printf "%.3f", c * 1000 / f }')"
    for p in 50 90 99; do
      bench_sample "$ARM" "$name $hwui: frame time p$p, ms" "$(printf '%s\n' "$stats" | sed -n "s/^${p}th percentile: \([0-9]*\)ms.*/\1/p" | head -1)"
    done
  fi
  guest input keyevent HOME
  sleep 1
}

apps_mode() {
  local t="$evidence/$BENCH_ROUND-$ARM" comp pkg hwui page
  page="data:text/html;base64,$(python3 -I -c 'import base64
b = "".join(f"<h2 style=background:hsl({i*37%360},70%,80%)>Row {i}</h2><p>Some text to scroll past, line {i}." for i in range(200))
print(base64.b64encode(("<body>" + b).encode()).decode())' | tr -d '\n')"
  app_list
  guest logcat -G 16M
  guest settings put global window_animation_scale 1
  { echo com.android.launcher3/home; echo com.android.settings/.Settings; cat "$BENCH_WORK/apps.txt"; } >"$BENCH_WORK/all.txt"
  app_content
  while read -r comp <&3; do
    pkg=${comp%%/*}
    for hwui in skiagl skiavk; do
      app_scroll "${pkg##*.}" "$pkg" "$comp" "$hwui"
      kill -0 "$BOOT_PID" 2>/dev/null || { problem "emu died in $comp"; return; }
    done
  done 3<"$BENCH_WORK/all.txt"
  events "$t-events.txt.gz"
  bench_sample "$ARM" "all crashes" "$(zcat "$t-events.txt.gz" | grep -c 'am_crash')"
  bench_sample "$ARM" "ANRs" "$(zcat "$t-events.txt.gz" | grep -c 'am_anr')"
}
