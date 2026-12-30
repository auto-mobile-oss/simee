#!/usr/bin/env bash
# Trial for #210: boots Redroid through simee's container launcher and, as a control, through Docker, on a host with
# binder. Usage: container-trial.sh ARM OUT, ARM one of simee, simee-cgroup
# (the same in a control group that belongs to the container), docker. Not a benchmark; nothing here is publishable.
set -uo pipefail
: "${RUNNER_TEMP:?}"
arm=$1 out=$2 port=5561 s=127.0.0.1:5561
mkdir -p "$out"
sh_() { timeout 30 adb -s "$s" shell "$@" 2>&1; }
note() { echo "$*" | tee -a "$out/summary.txt"; }
cat /proc/self/cgroup
if [ "$arm" = simee-cgroup ]; then
  # What a delegated systemd scope gives a user, by hand. 165536 is the container's root on these runners.
  sudo mkdir /sys/fs/cgroup/simee-trial && sudo chown -R 165536:165536 /sys/fs/cgroup/simee-trial
  echo $$ | sudo tee /sys/fs/cgroup/simee-trial/cgroup.procs >/dev/null
  arm=simee
fi
start=$(date +%s.%N)
since() { awk -v a="$start" -v b="$(date +%s.%N)" 'BEGIN{printf "%.1f", b-a}'; }
case $arm in
  simee)
    export BOOT_PREPARE=$PWD/scripts/bench/container-prepare.sh
    gcc -O2 -Wall -o target/release/container-supervisor scripts/bench/container-supervisor.c || exit 1
    export BOOT_SUPERVISOR=$PWD/target/release/container-supervisor
    ./target/release/examples/boot "$RUNNER_TEMP/container" "$port" 900 >"$out/launcher.txt" 2>&1 &
    pid=$!
    for _ in $(seq 600); do grep -q '^started' "$out/launcher.txt" && break; kill -0 "$pid" 2>/dev/null || break; sleep 0.5; done
    cat "$out/launcher.txt"
    ps -eo pid,ppid,uid,args >"$out/host-ps.txt"
    sleep 1; sudo cat "/proc/$(sed -n 's/^started pid //p' "$out/launcher.txt")/mountinfo" | tee "$out/mountinfo.txt" >/dev/null ;;
  docker)
    img=redroid/redroid:15.0.0_64only-250627@sha256:b51bde9cef80f7bd7581148192f2b2f4d41f23c6344cfe88eceeb8ddd67490ee
    docker pull -q "$img"
    docker run -d --name redroid --privileged -p 127.0.0.1:$port:5555 "$img" androidboot.redroid_width=720 androidboot.redroid_height=1280 \
      androidboot.redroid_dpi=320 androidboot.redroid_fps=60 androidboot.redroid_gpu_mode=guest androidboot.use_memfd=true || exit 1 ;;
  *) echo "ARM is simee or docker"; exit 2 ;;
esac
start=$(date +%s.%N)
adb_at='' boot_at='' live=''
alive() { if [ "$arm" = simee ]; then kill -0 "$pid" 2>/dev/null; else [ -n "$(docker ps -q -f name=redroid)" ]; fi; }
while awk -v s="$(since)" 'BEGIN{exit !(s < 180)}'; do
  alive || { note "$arm: the container ended after $(since) s"; break; }
  adb connect "$s" >/dev/null 2>&1
  if [ "$(timeout 5 adb -s "$s" get-state 2>/dev/null)" = device ]; then
    [ -n "$adb_at" ] || { adb_at=$(since); (while :; do adb -s "$s" logcat -b all -T 1; sleep 0.2; done >"$out/logcat-live.txt" 2>&1) & live=$!; }
    [ "$(timeout 5 adb -s "$s" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ] && { boot_at=$(since); break; }
  fi
  # What zygote has open: it aborts over a descriptor it doesn't know.
  for z in $([ "$arm" = simee ] && pgrep -x 'zygote64|main'); do sudo ls -l "/proc/$z/fd" 2>/dev/null | grep -E 'pipe|kmsg' | sed "s/^/$z /"; done >>"$out/zygote-pipes.txt"
  sleep 0.2
done
[ "$arm" = simee ] && sudo ls -l "/proc/$(pgrep -u 165536 -x init | head -1)/fd" >"$out/init-fds.txt" 2>&1
note "$arm: adb after ${adb_at:-never} s, boot completed after ${boot_at:-never} s"
if [ "$arm" = simee ]; then
  # Without adb: Android's own log, from inside.
  inside=$(pgrep -u 165536 -x init | head -1)
  in_() { sudo timeout 20 nsenter -t "$inside" -a -r -w /system/bin/env PATH=/system/bin "$@"; }
  in_ logcat -d -b all >"$out/logcat-inside.txt" 2>&1
  in_ getprop >"$out/props-inside.txt" 2>&1
  in_ ps -A -o USER,PID,PPID,S,NAME >"$out/ps-inside.txt" 2>&1
  in_ /system/bin/sh -c 'ls -la /data/tombstones; for t in /data/tombstones/tombstone_0[0-9]; do [ -f "$t" ] && grep -aE "^(Cmdline|Abort|signal|    fd )" "$t"; done' >"$out/tombstones.txt" 2>&1
fi
if [ -n "$adb_at" ]; then
  sh_ getprop >"$out/props.txt"
  sh_ logcat -d -b all >"$out/logcat.txt"
  sh_ ps -A -o USER,PID,PPID,RSS,NAME >"$out/ps.txt"
  sh_ mount >"$out/mount.txt"
  sh_ 'ls -la /vendor/lib64/hw /vendor/lib64/egl /system/lib64/*vulkan* /vendor/lib64/*vulkan* /vendor/lib64/*gallium*' >"$out/graphics-files.txt"
fi
if [ -n "$boot_at" ]; then
  sleep 30
  sh_ 'ip addr; ip route show table all; ping -c 2 -W 3 10.0.2.2; ping -c 2 -W 3 1.1.1.1; curl -sS -m 10 -o /dev/null -w "http %{http_code}\n" https://example.com' >"$out/net.txt"
  sh_ dumpsys connectivity >"$out/connectivity.txt"
  grep -m2 -E 'NetworkAgentInfo|Active default network' "$out/connectivity.txt" | cut -c1-250 | tee -a "$out/summary.txt"
  sh_ top -b -n 1 -m 12 >"$out/top.txt"
  sh_ dumpsys SurfaceFlinger >"$out/surfaceflinger.txt"
  grep -m3 -iE 'GLES:|Vulkan|RenderEngine' "$out/surfaceflinger.txt" | tee -a "$out/summary.txt"
  sh_ cmd gpu vkjson >"$out/vkjson.txt"
  timeout 60 adb -s "$s" exec-out screencap -p >"$out/home.png"
  sh_ am start -W -a android.settings.SETTINGS | tee "$out/settings.txt"
  sleep 5
  sh_ dumpsys gfxinfo com.android.settings reset >/dev/null
  for _ in $(seq 10); do sh_ input swipe 360 1000 360 300 300; sh_ input swipe 360 300 360 1000 300; done
  sh_ dumpsys gfxinfo com.android.settings >"$out/gfxinfo.txt"
  grep -E 'Total frames|Janky frames:|percentile' "$out/gfxinfo.txt" | head -8 | tee -a "$out/summary.txt"
  timeout 60 adb -s "$s" exec-out screencap -p >"$out/settings.png"
  file "$out"/*.png | tee -a "$out/summary.txt"
  sh_ 'ls /data/tombstones' >"$out/tombstones.txt"
fi
[ -z "${live:-}" ] || kill "$live"
[ "$arm" = docker ] && docker logs redroid >"$out/docker.log" 2>&1
[ "$arm" = simee ] && { cat "$RUNNER_TEMP/container/boot.log" >"$out/boot.log" 2>/dev/null; tail -40 "$out/boot.log"; kill "$pid" 2>/dev/null; }
sudo dmesg | tail -200 >"$out/dmesg.txt"
[ -n "$boot_at" ]
