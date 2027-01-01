#!/usr/bin/env bash
# Boots Android 15 in simee's container on this host (#210) and checks that it works: adb, the network, a drawn
# home screen and Settings. Usage: container-boot.sh OUT (logs and screenshots go there). Needs binder, adb and an
# unprivileged user, and emu built in target/release. It downloads the pinned image (about 0.7 GB). Not a benchmark: the times it prints are a shared runner's.
set -euo pipefail
out=${1:?usage: container-boot.sh OUT}
port=5560 s=emulator-5560 budget=${CONTAINER_BOOT_BUDGET:-180}
mkdir -p "$out"
work=$(mktemp -d) # only this user may enter it, as a home directory
ash() { timeout 30 adb -s "$s" shell "$@" 2>&1 | tr -d '\r'; }
finish() {
  local status=$?
  if [ "$status" -ne 0 ]; then
    timeout 30 adb -s "$s" logcat -d -b all >"$out/logcat.txt" 2>&1 || true
    ash 'getprop; ps -A' >"$out/state.txt" || true
    tail -60 "$log" 2>/dev/null || true
  fi
  cp "$log" "$out/" 2>/dev/null || true
  [ -z "${pid:-}" ] || kill -INT "$pid" 2>/dev/null || true
  exit "$status"
}
trap finish EXIT

# An AVD made for a container: the SDK has no system image at all.
export ANDROID_HOME=$work/sdk ANDROID_AVD_HOME=$work/avd
unset ANDROID_SDK_ROOT
mkdir -p "$ANDROID_HOME" "$ANDROID_AVD_HOME"
avd=$work/avd/box.avd log=$work/avd/box.avd/simee/container.log
emu=target/release/emu
"$emu" -create-avd box -backend container -lcd 720x1280@320
"$emu" -backend container -accel-check
# Without leave to download, it says what it would and stops.
if "$emu" -avd box -backend container -port "$port" >"$out/refused.txt" 2>&1; then
  echo "::error::emu started without its image" && exit 1
fi
grep -q -- '-container-pull' "$out/refused.txt" || { cat "$out/refused.txt" && echo "::error::no word of -container-pull" && exit 1; }

# A dry run says the same and leaves nothing behind.
if "$emu" -avd box -backend container -dry-run >"$out/plan.txt" 2>&1; then
  echo "::error::the dry run says a boot without its image would work" && exit 1
fi
cat "$out/plan.txt"
"$emu" -avd box -backend container -dry-run -container-pull >/dev/null
[ -z "$(find "$ANDROID_HOME" -type f)" ] || { echo "::error::the dry run wrote into the SDK" && exit 1; }

adb start-server >/dev/null 2>&1
# -prop names init can't take as arguments are set by a script of simee's: the value must arrive as given.
# shellcheck disable=SC2016 # the dollar signs are the point
spaced='two  words, "quoted", a\b, a # not a comment, ${ro.build.type} kept, $dollar'
multiline=$'line one\nline two\ttabbed'
"$emu" -avd box -backend container -container-pull -memory 3072 -cores 4 -port "$port" -verbose \
  -prop "debug.simee.spaced=$spaced" -prop "debug.simee.multiline=$multiline" -prop debug.simee.flag=0 -prop debug.simee.empty= -prop debug.simee.twice=first \
  -prop debug.simee.twice=second -prop ro.simee.twice=first -prop ro.simee.twice=second >"$out/launcher.txt" 2>&1 &
pid=$!
for _ in $(seq 1200); do
  grep -q 'on emulator-' "$out/launcher.txt" && break
  kill -0 "$pid" 2>/dev/null || break
  sleep 0.5
done
cat "$out/launcher.txt"
grep -q 'on emulator-' "$out/launcher.txt" || { echo "::error::the container didn't start" && exit 1; }

start=$SECONDS booted=''
while [ $((SECONDS - start)) -lt "$budget" ]; do
  kill -0 "$pid" 2>/dev/null || { cat "$out/launcher.txt" && echo "::error::the container ended while booting" && exit 1; }
  [ "$(timeout 5 adb -s "$s" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ] && booted=1 && break
  sleep 0.5
done
[ -n "$booted" ] || { echo "::error::Android didn't finish booting in $budget s" && exit 1; }
echo "booted in $((SECONDS - start)) s: Android $(ash getprop ro.build.version.release), $(ash getprop ro.product.cpu.abi)"

# The properties -prop asked for, exactly, and the last of a name asked for twice.
prop_is() { # NAME VALUE
  local got
  got=$(ash getprop "$1")
  [ "$got" = "$2" ] || { echo "::error::$1 is '$got', not '$2'" && return 1; }
}
prop_is debug.simee.spaced "$spaced"
prop_is debug.simee.multiline "$multiline"
prop_is debug.simee.flag 0
prop_is debug.simee.empty ''
prop_is debug.simee.twice second
prop_is ro.simee.twice second
echo "-prop values arrive as given"
ash id >"$out/id.txt" || true
grep -q '^uid=' "$out/id.txt" || { echo "::error::adb shell doesn't work" && exit 1; }
# Without an address of its own the guest has no network at all.
ash ip -4 addr show eth0 >"$out/net.txt" || true
grep -q 'inet ' "$out/net.txt" || { echo "::error::no address on eth0" && exit 1; }

# What -memory and -cores set, from outside the container.
# (Not into the group: Android's own come and go in there, and aren't this user's to read.)
group=$(find /sys/fs/cgroup -type d -name "simee-container-$pid-*.scope" -print -prune | head -1)
limits="$(cat "$group/memory.max") $(cat "$group/cpu.max")"
[ "$limits" = '3221225472 400000 100000' ] || { echo "::error::the container's limits are '$limits'" && exit 1; }
echo "limits: $limits; in use after booting: $(($(cat "$group/memory.current") / 1048576)) MB, of it files $(($(sed -n 's/^file //p' "$group/memory.stat") / 1048576)) MB"

# A screen that was drawn holds more than one color, so its PNG isn't tiny.
shot() {
  for _ in $(seq 20); do
    timeout 60 adb -s "$s" exec-out screencap -p >"$out/$1.png"
    [ "$(stat -c %s "$out/$1.png")" -gt 15000 ] && echo "$1: $(stat -c %s "$out/$1.png") bytes" && return
    sleep 1
  done
  echo "::error::$1 looks blank" && return 1
}
# Settings' own stand-in shows "Phone is starting" until the launcher takes over.
home=''
for _ in $(seq 60); do
  ash dumpsys activity activities >"$out/activities.txt" || true
  home=$(grep -m1 ResumedActivity "$out/activities.txt" || true)
  [[ -n $home && $home != *FallbackHome* ]] && break
  sleep 1
done
echo "home: $home"
[[ $home == *[Ll]auncher* ]] || { echo "::error::the launcher isn't in front" && exit 1; }
sleep 2
shot home
ash am start -W -a android.settings.SETTINGS | tee "$out/settings.txt"
grep -q '^Status: ok' "$out/settings.txt" || { echo "::error::Settings didn't start" && exit 1; }
sleep 3
shot settings
python3 -I scripts/ci/container-display.py "$s" "$avd/simee/display.sock"
python3 -I scripts/ci/container-net.py "$s"
# Android's own recorder, whose encoder takes its buffers from the supervisor's heap.
ash screenrecord --time-limit 4 /data/local/tmp/r.mp4 >"$out/record.txt" &
recorder=$!
sleep 1
ash input keyevent HOME
sleep 1
ash am start -a android.settings.SETTINGS >/dev/null
wait "$recorder" || true
timeout 30 adb -s "$s" pull /data/local/tmp/r.mp4 "$out/r.mp4" >/dev/null 2>&1 || true
python3 -I scripts/ci/container-record.py "$out/r.mp4" || { cat "$out/record.txt" && exit 1; }
crashed=$(timeout 30 adb -s "$s" logcat -d -b crash | grep -E 'FATAL EXCEPTION|Fatal signal' || true)
[ -z "$crashed" ] || echo "::warning::crashes in the log: $(echo "$crashed" | head -3 | tr '\n' ' ')"

# A place, which apps get a new fix of every second.
[ "$(timeout 10 adb -s "$s" emu geo fix -122.084 37.422 12 | tr -d '\r' | tail -1)" = OK ] || { echo "::error::geo fix failed" && exit 1; }
fixes=''
for _ in 1 2; do
  sleep 1.5
  ash dumpsys location >"$out/location.txt" || true
  fixes+=$(grep -m1 -oE 'last location=Location\[gps 37\.4220*,-122\.0840* .*' "$out/location.txt" || true)$'\n'
done
echo "$fixes" | cut -c1-200
[ "$(echo "$fixes" | grep -c 'Location\[gps')" = 2 ] || { echo "::error::Android doesn't have the place" && exit 1; }
[ "$(echo "$fixes" | grep . | sort -u | wc -l)" = 2 ] || { echo "::error::the second fix is the first again" && exit 1; }

# Sensors: Android lists a virtual machine's, and turns its screen when gravity turns.
ash dumpsys sensorservice >"$out/sensors.txt" || true
listed=$(grep -cE '^0x[0-9a-f]+\) Goldfish ' "$out/sensors.txt" || true)
echo "$listed sensors"
[ "$listed" -ge 12 ] || { head -40 "$out/sensors.txt" && echo "::error::Android doesn't have its sensors" && exit 1; }
turned() {
  for _ in $(seq 40); do
    ash dumpsys window displays >"$out/displays.txt" || true
    grep -qE "mCurrentRotation=ROTATION_$1( |$)" "$out/displays.txt" && return
    sleep 0.5
  done
  grep -i rotation "$out/displays.txt" | sed 20q
  ash dumpsys sensorservice | tail -60
  echo "::error::the screen isn't at $1 degrees" && return 1
}
ash settings put system accelerometer_rotation 1
ash am start -a android.settings.SETTINGS >/dev/null
turned 0
timeout 10 adb -s "$s" emu rotate >/dev/null
turned 270
timeout 10 adb -s "$s" emu sensor set acceleration 0:9.81:0 >/dev/null
turned 0
echo "the screen turns with gravity"

# The sound: emu hears what an app plays, and an app that records hears what emu gives the microphone.
# Before the calls: when one starts or ends, Android switches its audio mode and every track that plays is interrupted.
emu() { timeout 10 adb -s "$s" emu "$@" | tr -d '\r'; }
sound() { ash CLASSPATH=/vendor/etc/simee/audio.dex app_process /system/bin SimeeAudio "$@"; }
for _ in $(seq 40); do
  [ "$(emu audio mic tone hz=660 gain=0.5 | tail -1)" = OK ] && break
  sleep 0.5
done
sound record 2000 | tee "$out/recorded.txt"
emu audio mic status | tee -a "$out/recorded.txt"
emu audio mic off >/dev/null
sound record 1000 | tee "$out/silence.txt"
# An app that records already when the microphone starts to be fed hears it too: the second half of its recording counts.
sound record 6000 >"$out/switched.txt" &
recorder=$!
sleep 2
emu audio mic tone hz=660 gain=0.5 >/dev/null
wait "$recorder" || true
cat "$out/switched.txt"
emu audio mic off >/dev/null
# What plays is captured at full volume, whatever the device's (which starts at a third).
emu audio capture start "$(realpath "$out")/played.raw" raw
sleep 1
sound play 440 2000
sleep 1
emu audio capture stop | tee "$out/played.txt"
{ ! grep '^emu: audio: ' "$out/launcher.txt" && python3 -I scripts/ci/container-sound.py "$out"; } || {
  ash dumpsys media.audio_policy >"$out/audio-policy.txt"
  timeout 30 adb -s "$s" logcat -d | grep -iE 'audio|simee|AndroidRuntime' | tail -60
  exit 1
}

# The framework starts again, as it does after a crash, and what follows works with it.
was=$(ash pidof system_server)
ash su 0 setprop ctl.restart zygote
again=''
for _ in $(seq 120); do
  sleep 0.5
  now=$(ash pidof system_server || true)
  [ -n "$now" ] && [ "$now" != "$was" ] || continue
  ash dumpsys window >"$out/window.txt" || true
  grep -q 'mCurrentFocus=.*launcher' "$out/window.txt" && again=1 && break
done
[ -n "$again" ] && [ "$(ash pidof system_server)" = "$now" ] || { timeout 30 adb -s "$s" logcat -d -b crash | tail -40 && echo "::error::Android's framework doesn't start a second time" && exit 1; }
echo "the framework starts a second time"

# The radio: in service, a call from outside and one from here, and a message.
radio() { # WHAT COMMAND... prints a line that says it
  local what=$1
  shift
  for _ in $(seq 40); do
    "$@" >"$out/radio.txt" 2>&1 || true
    grep -qE "$what" "$out/radio.txt" && return
    sleep 0.5
  done
  head -60 "$out/radio.txt"
  timeout 30 adb -s "$s" logcat -d -b radio -b main -b crash >"$out/radio-log.txt" || true
  grep -iE 'simee-radio|RILJ|telephony|AndroidRuntime' "$out/radio-log.txt" | tail -60
  echo "::error::the radio: no $what" && return 1
}
radio 'mServiceState=\{mVoiceRegState=0' ash dumpsys telephony.registry
emu gsm call 5551234
radio 'mCallState=1' ash dumpsys telephony.registry
emu gsm cancel 5551234
radio 'mCallState=0' ash dumpsys telephony.registry
ash am start -a android.intent.action.CALL -d tel:5550100 >/dev/null
radio 'outbound to +5550100' emu gsm list
emu gsm cancel 5550100
radio 'mCallState=0' ash dumpsys telephony.registry
# A message in two parts, which Android stores and joins before apps hear of it. The image has no app that keeps it.
timeout 30 adb -s "$s" logcat -b radio -c || true
emu sms send 5551234 "$(printf 'word%.0s ' $(seq 40))"
radio 'Ordered broadcast completed for android.provider.Telephony.SMS_RECEIVED' timeout 30 adb -s "$s" logcat -d -b radio -s GsmInboundSmsHandler
[ "$(grep -c 'processing EVENT_NEW_SMS' "$out/radio.txt")" -ge 2 ] || { echo "::error::the message wasn't in parts" && exit 1; }
# ISms.sendTextForSubscriber of the pinned Android 15: the shell has no command for it.
ash service call isms 5 i32 1 s16 com.android.shell i32 -1 s16 5550100 i32 -1 s16 hello i32 0 i32 0 i32 0 i64 0
radio 'to \+?5550100: hello' emu sms list
echo "calls and messages go both ways"

# The fingerprint reader: Android has emu's, and a finger reaches it. container-fingerprint.sh enrolls one.
ash dumpsys fingerprint >"$out/fingerprint.txt" || true
grep -q FingerprintProvider "$out/fingerprint.txt" || { cat "$out/fingerprint.txt" && timeout 30 adb -s "$s" logcat -d | grep -i fingerprint | tail -60 && echo "::error::Android has no fingerprint reader" && exit 1; }
[ "$(emu finger touch 1)" = OK ] || { echo "::error::the fingerprint reader doesn't listen" && exit 1; }
echo "the fingerprint reader listens"

# The console, with adb's own client: the device's name, and no false OK for hardware that isn't there.
[ "$(timeout 10 adb -s "$s" emu avd name | tr -d '\r' | head -1)" = box ] || { echo "::error::the console doesn't name the AVD" && exit 1; }
[[ $(timeout 10 adb -s "$s" emu power ac off 2>&1 || true) == *'in a container'* ]] || { echo "::error::the console doesn't say there is no battery" && exit 1; }
timeout 10 adb -s "$s" emu kill >/dev/null
for _ in $(seq 100); do
  kill -0 "$pid" 2>/dev/null || break
  sleep 0.1
done
kill -0 "$pid" 2>/dev/null && echo "::error::emu is still there 10 s after kill" && exit 1
wait "$pid" || { echo "::error::emu ended with an error after kill" && exit 1; }
# The container's ids are the user's subordinate range. emu waits for its processes, so none is left running.
first=$(sed -n "s/^$USER:\([0-9]*\):.*/\1/p" /etc/subuid | head -1)
left=$(ps -eo uid=,pid=,ppid=,stat=,args= | awk -v a="$first" '$1 >= a && $1 < a + 65536 && $4 !~ /^Z/')
[ -z "$left" ] || { echo "$left" && echo "::error::processes of the container are left" && exit 1; }
pid=''
scripts/ci/container-gpu.sh "$out"
echo "ANDROID WORKS IN THE CONTAINER"
