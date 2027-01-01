#!/usr/bin/env bash
# needs: a booted arm64 guest on adb, adb, and the host's run of app-work
# What apps do on a guest of simee's own arm64 CPU after `boot completed` (#6235): built-in apps' cold starts, checked
# CPU work, binder and shell loops, a transfer, UI scrolls, a dex2oat, and what crashed or stopped answering meanwhile.
# Meant for a throwaway guest: it restarts adbd as root and changes settings.
#
#   scripts/soft-arm-apps.sh <serial> <app-work> <out-dir>
#
# Writes <out-dir>/apps.txt, one `key value...` a line: `MS` (a time), `CHECK` (a result and whether it is right),
# `FAIL` (a step that timed out or failed), `SEEN` (a line of the log that says something crashed or hung).
# Fails only when the guest never answers on adb.
set -uo pipefail

serial=${1:?usage: soft-arm-apps.sh <serial> <app-work> <out-dir>}
work=${2:?usage: soft-arm-apps.sh <serial> <app-work> <out-dir>}
out=${3:?usage: soft-arm-apps.sh <serial> <app-work> <out-dir>}
adb=${ADB:-adb}
mkdir -p "$out"
result=$out/apps.txt
: >"$result"
start=$SECONDS

say() { echo "$*" | tee -a "$result"; }
phase() {
  say "PHASE $1 at $((SECONDS - start)) s"
  [ -z "${EMU_LOG:-}" ] || say "PHASE-LINE $1 $(wc -l <"$EMU_LOG")"
}
# A command in the guest, at most the first argument's seconds.
sh_() {
  local t=$1
  shift
  timeout "$t" "$adb" -s "$serial" shell "$@" </dev/null | tr -d '\r'
}
now_ms() { date +%s%3N; }
# Times a guest command from the host: adb's own round trip is in it (the `adb-true` row is that alone).
timed() {
  local name=$1 t=$2 from status
  shift 2
  from=$(now_ms)
  sh_ "$t" "$@" >"$out/$name.out" 2>&1
  status=$?
  if [ "$status" = 0 ]; then say "MS $name $(($(now_ms) - from))"; else say "FAIL $name status $status"; fi
}

phase wait
if ! timeout 900 "$adb" -s "$serial" wait-for-device; then
  "$adb" devices -l | tee -a "$result"
  say "FAIL adb never-answered"
  exit 1
fi
say "MS adb-device $(((SECONDS - start) * 1000))"
timeout 120 "$adb" -s "$serial" root </dev/null >>"$result" 2>&1
sleep 5
timeout 600 "$adb" -s "$serial" wait-for-device
sh_ 60 "id; getprop ro.build.fingerprint; nproc; uname -r" | sed 's/^/GUEST /' | tee -a "$result"
sh_ 60 "logcat -G 16M; settings put system screen_off_timeout 2147483647; svc power stayon true; wm dismiss-keyguard; input keyevent 82"
# The boot's own tail: broadcasts to BOOT_COMPLETED receivers and what they start.
from=$(now_ms)
sh_ 900 "am wait-for-broadcast-idle" >"$out/broadcast-idle.out" 2>&1 || say "FAIL broadcast-idle"
say "MS boot-broadcasts-idle $(($(now_ms) - from))"
sleep 60
sh_ 60 "cat /proc/loadavg" | sed 's/^/GUEST loadavg-settled /' | tee -a "$result"
phase settled

for _ in 1 2 3 4 5; do timed adb-true 120 true; done

# Cold starts. Round 1 is each app's first start ever.
phase starts
apps=
# Not Contacts: it starts into a permission dialog of its own, which a later start only brings back.
for p in com.android.settings com.android.deskclock com.android.calendar com.android.dialer \
  com.android.messaging com.android.documentsui com.android.gallery3d com.android.camera2 org.chromium.webview_shell; do
  component=$(sh_ 120 "cmd package resolve-activity --brief -a android.intent.action.MAIN -c android.intent.category.LAUNCHER $p" | tail -1)
  case $component in */*) apps="$apps $component" ;; *) say "SKIP $p no-launcher-activity" ;; esac
done
for round in 1 2 3 4; do
  for component in $apps; do
    p=${component%%/*}
    sh_ 120 "am force-stop $p; input keyevent HOME" >/dev/null
    sleep 3
    text=$(sh_ 300 "am start -W -n $component")
    status=$(echo "$text" | sed -n 's/^Status: //p')
    total=$(echo "$text" | sed -n 's/^TotalTime: //p')
    wait_=$(echo "$text" | sed -n 's/^WaitTime: //p')
    state=$(echo "$text" | sed -n 's/^LaunchState: //p')
    if [ "$status" = ok ] && [ -n "$wait_" ]; then
      say "START $p round $round total ${total:-none} wait $wait_ state ${state:-none}"
    else
      say "FAIL start $p round $round: $(echo "$text" | tr '\n' ' ' | cut -c1-200)"
    fi
    sleep 5
    [ -n "$(sh_ 60 "pidof $p")" ] || say "FAIL gone $p round $round: no process 5 s after its start"
  done
done

# Checked CPU work: the same static binary as the host's, so every result has one right value.
phase work
timeout 300 "$adb" -s "$serial" push "$work" /data/local/tmp/app-work </dev/null >/dev/null || say "FAIL push app-work"
sh_ 60 "chmod 755 /data/local/tmp/app-work"
for round in 1 2 3; do
  for w in int fp simd mem atomics smc faults syscalls; do
    phase "work-$w-$round"
    got=$(sh_ 900 "/data/local/tmp/app-work $w 2>&1")
    status=$?
    want=$("$work" "$w" | grep '^CHECK')
    check=$(echo "$got" | grep '^CHECK')
    took=$(echo "$got" | sed -n "s/^TIME $w //p")
    if [ "$status" = 0 ] && [ "$check" = "$want" ]; then
      say "CHECK $w round $round right seconds $took"
    else
      say "CHECK $w round $round WRONG status $status: want '$want' got '$(echo "$got" | tr '\n' ' ' | cut -c1-300)' seconds $took"
    fi
  done
done

# A file both ways and through the guest's own tools.
phase files
python3 -I -c 'import random,sys; r=random.Random(1); sys.stdout.buffer.write(bytes(r.getrandbits(8) for _ in range(1<<20))*16)' >"$out/data.bin"
want=$(sha256sum "$out/data.bin" | cut -d' ' -f1)
from=$(now_ms)
timeout 600 "$adb" -s "$serial" push "$out/data.bin" /data/local/tmp/data.bin </dev/null >/dev/null || say "FAIL push data"
say "MS push-16MiB $(($(now_ms) - from))"
for round in 1 2 3; do
  timed "sha256-16MiB" 600 "sha256sum /data/local/tmp/data.bin"
  got=$(cut -d' ' -f1 "$out/sha256-16MiB.out")
  if [ "$got" = "$want" ]; then say "CHECK sha256 round $round right"; else say "CHECK sha256 round $round WRONG $got"; fi
  timed "gzip-round-trip-16MiB" 900 "gzip -c /data/local/tmp/data.bin | gunzip -c | sha256sum"
  got=$(cut -d' ' -f1 "$out/gzip-round-trip-16MiB.out")
  if [ "$got" = "$want" ]; then say "CHECK gzip round $round right"; else say "CHECK gzip round $round WRONG $got"; fi
done
timeout 600 "$adb" -s "$serial" pull /data/local/tmp/data.bin "$out/back.bin" </dev/null >/dev/null || say "FAIL pull data"
if cmp -s "$out/data.bin" "$out/back.bin"; then say "CHECK pull right"; else say "CHECK pull WRONG"; fi
rm -f "$out/data.bin" "$out/back.bin"

# Shell, processes and binder. toybox sh: each `service check` is a process and a binder call. The single-quoted
# scripts are the guest shell's to expand.
phase binder
# shellcheck disable=SC2016
for round in 1 2 3; do
  timed shell-loop-100k 600 'i=0; s=0; while [ $i -lt 100000 ]; do i=$((i+1)); s=$((s+i%7)); done; echo $s'
  got=$(cat "$out/shell-loop-100k.out")
  if [ "$got" = 300000 ]; then say "CHECK shell-arithmetic round $round right"; else say "CHECK shell-arithmetic round $round WRONG $got"; fi
  timed service-check-50 900 'i=0; while [ $i -lt 50 ]; do i=$((i+1)); service check activity; done | grep -c found'
  got=$(cat "$out/service-check-50.out")
  if [ "$got" = 50 ]; then say "CHECK service-check round $round right"; else say "CHECK service-check round $round WRONG $got"; fi
  timed settings-put-get-10 900 'i=0; while [ $i -lt 10 ]; do i=$((i+1)); settings put global simee_probe v$i; settings get global simee_probe; done | tr "\n" " "'
  got=$(cat "$out/settings-put-get-10.out")
  if [ "$got" = "v1 v2 v3 v4 v5 v6 v7 v8 v9 v10 " ]; then say "CHECK settings round $round right"; else say "CHECK settings round $round WRONG $got"; fi
  timed package-list 600 "cmd package list packages"
  say "CHECK packages round $round $(grep -c ^package: "$out/package-list.out")"
  timed dumpsys-activity 600 "dumpsys activity activities"
done

# Scrolls in Settings, with the framework's own frame times.
phase ui
sh_ 300 "am force-stop com.android.settings; am start -W -a android.settings.SETTINGS" >/dev/null
sleep 20
sh_ 120 "dumpsys gfxinfo com.android.settings reset" >/dev/null
from=$(now_ms)
# Swipes are placed by the display's size (on 1080x2400: x 500, y 1500 and 500), so that a smaller screen is swiped too.
size=$(sh_ 60 "wm size" | sed -n 's/^Physical size: //p' | tail -1)
width=${size%x*} height=${size#*x}
case $width$height in *[!0-9]* | '') width=1080 height=2400 ;; *) ;; esac
x=$((width * 46 / 100)) low=$((height * 625 / 1000)) high=$((height * 208 / 1000))
for _ in 1 2 3 4 5 6 7 8 9 10; do
  sh_ 120 "input swipe $x $low $x $high 300"
  sh_ 120 "input swipe $x $high $x $low 300"
done
say "MS swipes-20 $(($(now_ms) - from))"
sleep 10
sh_ 300 "dumpsys gfxinfo com.android.settings" >"$out/gfxinfo.txt"
grep -E '^(Total frames rendered|Janky frames|50th|90th|95th|99th|Number )' "$out/gfxinfo.txt" | head -14 | sed 's/^/GFX /' | tee -a "$result"
timed screencap 300 "screencap -p /data/local/tmp/screen.png && stat -c %s /data/local/tmp/screen.png"
say "CHECK screencap-bytes $(cat "$out/screencap.out")"
timeout 300 "$adb" -s "$serial" pull /data/local/tmp/screen.png "$out/screen.png" </dev/null >/dev/null || say "FAIL pull screen"
timed uiautomator-dump 600 "uiautomator dump /data/local/tmp/ui.xml && grep -c package=.com.android.settings /data/local/tmp/ui.xml"

# The guest's compiler on one app: minutes of user code.
phase dex2oat
timed dex2oat-settings 1800 "cmd package compile -m speed -f com.android.settings"
say "CHECK dex2oat $(tr '\n' ' ' <"$out/dex2oat-settings.out")"
text=$(sh_ 300 "am force-stop com.android.settings; input keyevent HOME; sleep 3; am start -W -n com.android.settings/.Settings")
say "START com.android.settings compiled total $(echo "$text" | sed -n 's/^TotalTime: //p') wait $(echo "$text" | sed -n 's/^WaitTime: //p')"
sleep 20

phase collect
timeout 600 "$adb" -s "$serial" logcat -d -b main,system,crash,events -v threadtime </dev/null >"$out/apps-logcat.txt" || say "FAIL logcat"
sh_ 120 "dmesg" >"$out/dmesg.txt"
sh_ 300 "dumpsys dropbox" >"$out/dropbox.txt"
sh_ 600 "dumpsys dropbox --print" >"$out/dropbox-print.txt"
sh_ 120 "ls -l /data/tombstones /data/anr" >"$out/tombstones.txt" 2>&1
sh_ 60 "cat /proc/uptime /proc/loadavg /proc/meminfo /proc/stat" >"$out/proc.txt"
say "SEEN-COUNT fatal-exception $(grep -c 'FATAL EXCEPTION' "$out/apps-logcat.txt")"
say "SEEN-COUNT fatal-signal $(grep -c 'Fatal signal' "$out/apps-logcat.txt")"
say "SEEN-COUNT anr $(grep -cE ' am_anr |ANR in ' "$out/apps-logcat.txt")"
say "SEEN-COUNT watchdog $(grep -c 'WATCHDOG KILLING' "$out/apps-logcat.txt")"
say "SEEN-COUNT kernel $(grep -cE 'Oops|BUG: |Call trace|rcu.*stall|soft lockup|hung_task|blocked for more than' "$out/dmesg.txt")"
grep -E 'FATAL EXCEPTION|Fatal signal|ANR in | am_anr | am_crash |WATCHDOG KILLING|pid: [0-9]+, tid: .* >>> .* <<<' "$out/apps-logcat.txt" | cut -c1-300 | head -60 | sed 's/^/SEEN /' >>"$result"
# Strict mode reports, storage trims and the boot's own entry are every boot's.
grep -aE '^[0-9]{4}-[0-9]{2}-[0-9]{2} ' "$out/dropbox.txt" | grep -vE '_strictmode |storage_trim |SYSTEM_BOOT ' | cut -c1-200 | sed 's/^/SEEN dropbox /' >>"$result"
phase end
