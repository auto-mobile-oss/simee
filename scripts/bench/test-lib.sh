#!/usr/bin/env bash
# Tests for lib.sh's process identity, with no device and no emulator: a tracked PID is signaled
# only while it is still the process that was started (its start time and, where one was given,
# its command), so a PID macOS hands to another process is never signaled, and the scripts that
# track no identity behave as before.
#
#   scripts/bench/test-lib.sh
# needs: timeout
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-lib.XXXXXX")
pids=()
# shellcheck disable=SC2329 # run by the EXIT trap below
cleanup() {
  local p
  for p in ${pids[@]+"${pids[@]}"}; do kill "$p" 2>/dev/null; done
  rm -rf "$work"
}
trap cleanup EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
yes_if() { if "$@"; then echo ok; fi; }
no_if() { if ! "$@"; then echo ok; fi; }
# shellcheck disable=SC2329 # named as the command of yes_if and no_if
alive() { kill -0 "$1" 2>/dev/null; }
# shellcheck disable=SC1091 # the script under test
. "$here/lib.sh"
# shellcheck disable=SC2329 # lib.sh's calls it: silenced here
bench_log() { :; }
BENCH_KEEP_WORK=1
STALE="Thu Jan  1 00:00:00 1970"
sleep_bin=$(command -v sleep)
spawn() { # a stand-in that runs "sleep 60" by its full path, so its command is known; sets $spawned
  local i
  "$sleep_bin" 60 &
  spawned=$!
  pids+=("$spawned")
  # Until the exec, a signal can reach the forked shell before it acts on it: wait for the exec.
  for i in $(seq 1 50); do
    case $(bench_pid_cmd "$spawned") in "$sleep_bin"*) break ;; *) sleep 0.1 ;; esac
  done
}

# --- The identity of a process ---

spawn
live=$spawned
started=$(bench_pid_start "$live")
check "a live process has a start time" "$([ -n "$started" ] && echo ok)"
check "a PID with no process has none" "$([ -z "$(bench_pid_start 2147483000)" ] && echo ok)"
check "bench_pid_is: the start time alone" "$(yes_if bench_pid_is "$live" "$started|")"
check "bench_pid_is: the start time and its command" "$(yes_if bench_pid_is "$live" "$started|$sleep_bin 60")"
check "bench_pid_is: not when the start time differs (a reused PID)" "$(no_if bench_pid_is "$live" "$STALE|")"
check "bench_pid_is: not when the command differs" "$(no_if bench_pid_is "$live" "$started|/bin/other 60")"
check "bench_pid_is: not with no start time recorded" "$(no_if bench_pid_is "$live" "|")"
check "bench_pid_is: not with no identity" "$(no_if bench_pid_is "$live" "")"
check "bench_pid_is: not with no PID" "$(no_if bench_pid_is "" "$started|")"

# --- Tracking records the identity at launch ---

BENCH_PIDS=()
bench_track "$live"
check "bench_track records PID|start|, with no command when none is given" "$([ "${BENCH_PIDS[0]}" = "$live|$started|" ] && echo ok)"
check "bench_identity returns what it recorded" "$([ "$(bench_identity "$live")" = "$started|" ] && echo ok)"
check "bench_identity fails for a PID that isn't tracked" "$(no_if bench_identity 1)"
BENCH_PIDS=()
BENCH_TRACK_WAIT=10 # 1 s
bench_track "$live" "$sleep_bin"
check "bench_track with a command records the command line that starts with it" "$([ "$(bench_identity "$live")" = "$started|$sleep_bin 60" ] && echo ok)"
BENCH_PIDS=()
# A launch is a fork, then an exec: the command is the launching shell's until then.
# shellcheck disable=SC2016 # the inner shell's $0 expands when it runs
"$BASH" -c 'sleep 0.5; exec "$0" 60' "$sleep_bin" &
late=$!
pids+=("$late")
BENCH_TRACK_WAIT=30 # 3 s
bench_track "$late" "$sleep_bin"
check "bench_track waits for the exec: it records the command, not the launcher's" "$([ "$(bench_identity "$late")" = "$(bench_pid_start "$late")|$sleep_bin 60" ] && echo ok)"
# A slow start: emu takes longer than the wait to exec, so its command is never seen. The entry
# keeps the start time alone (not the launcher's command, which would fail every later check), and
# the process is still stopped by it once it has exec'd.
# shellcheck disable=SC2016 # the inner shell's $0 expands when it runs
"$BASH" -c 'sleep 2; exec "$0" 60' "$sleep_bin" &
slow=$!
pids+=("$slow")
slow_start=$(bench_pid_start "$slow")
BENCH_PIDS=()
BENCH_TRACK_WAIT=5 # 0.5 s, well before the exec
bench_track "$slow" "$sleep_bin"
check "slow start: no command is recorded when emu's was never seen" "$([ "$(bench_identity "$slow")" = "$slow_start|" ] && echo ok)"
launcher_cmd=$(bench_pid_cmd "$slow")
for _ in $(seq 1 50); do
  case $(bench_pid_cmd "$slow") in "$sleep_bin"*) break ;; *) sleep 0.1 ;; esac
done
check "slow start: the launcher's command would no longer match after the exec" "$(no_if bench_pid_is "$slow" "$slow_start|$launcher_cmd")"
check "slow start: after the exec the start-time-only identity still matches" "$(yes_if bench_pid_is "$slow" "$(bench_identity "$slow")")"
bench_stop_pid "$slow" 1
check "slow start: bench_stop_pid still stops the emulator" "$(no_if alive "$slow")"
BENCH_PIDS=()

# The PID is tracked before the poll for its command, so an interrupt during the poll still stops it.
# shellcheck disable=SC2016 # the inner shell's $0 expands when it runs
"$BASH" -c 'sleep 1; exec "$0" 60' "$sleep_bin" &
early=$!
pids+=("$early")
(
  # shellcheck disable=SC2329 # shadows the command, and bench_track calls it
  sleep() {
    printf '%s' "${BENCH_PIDS[*]}" >"$work/during"
    command sleep "$@"
  }
  BENCH_TRACK_WAIT=2
  bench_track "$early" /nonexistent
)
check "the PID is tracked, with its start time, while the command is still being polled for" "$([ "$(cat "$work/during")" = "$early|$(bench_pid_start "$early")|" ] && echo ok)"
kill "$early" 2>/dev/null
BENCH_PIDS=()
BENCH_PIDS=()
spawn
gone=$spawned
kill "$gone"
wait "$gone" 2>/dev/null
bench_track "$gone" "$sleep_bin"
check "a process already gone is recorded with no start time" "$([ "${BENCH_PIDS[0]}" = "$gone||" ] && echo ok)"
check "bench_untrack drops by PID and keeps the others" "$(
  BENCH_PIDS=("1|a|" "$gone||" "2|b|c")
  bench_untrack "$gone"
  [ "${BENCH_PIDS[*]}" = "1|a| 2|b|c" ] && echo ok
)"
BENCH_PIDS=()

# --- Stopping: a reused PID is never signaled ---

bench_stop_pid "$live" 1
check "bench_stop_pid: an untracked PID is signaled as before" "$(no_if alive "$live")"

spawn
reused=$spawned
BENCH_PIDS=("$reused|$STALE|")
bench_stop_pid "$reused" 1
check "bench_stop_pid: a tracked PID whose start time differs is left alone" "$(yes_if alive "$reused")"
check "and is dropped from the list" "$([ "${#BENCH_PIDS[@]}" = 0 ] && echo ok)"
BENCH_PIDS=("$reused|$(bench_pid_start "$reused")|/bin/other 60")
bench_stop_pid "$reused" 1
check "bench_stop_pid: a tracked PID whose command differs is left alone" "$(yes_if alive "$reused")"
BENCH_PIDS=("$reused||")
bench_stop_pid "$reused" 1
check "bench_stop_pid: a PID tracked with no start time is left alone" "$(yes_if alive "$reused")"
bench_stop_pid "$reused" 1 "$STALE|"
check "bench_stop_pid: an identity passed in that doesn't match leaves it alone" "$(yes_if alive "$reused")"
bench_stop_pid "$reused" 1 "$(bench_pid_start "$reused")|"
check "bench_stop_pid: one that matches stops it" "$(no_if alive "$reused")"

spawn
mine=$spawned
BENCH_PIDS=()
bench_track "$mine" "$sleep_bin"
bench_stop_pid "$mine" 1
check "bench_stop_pid stops a tracked process that is still the one started" "$(no_if alive "$mine")"
check "and untracks it" "$([ "${#BENCH_PIDS[@]}" = 0 ] && echo ok)"

# --- The exit cleanup ---

spawn
reused=$spawned
BENCH_PIDS=("$reused|$STALE|")
BENCH_CLEANUP=()
bench_on_exit "echo ran >'$work/cleanup.ran'"
(bench_cleanup) >/dev/null 2>&1
check "the exit cleanup leaves a tracked PID that was reused alone" "$(yes_if alive "$reused")"
check "and still runs the registered cleanups" "$([ -f "$work/cleanup.ran" ] && echo ok)"
kill "$reused"

# --- android_stop ---

fake_log="$work/adb.log"
BENCH_ADB="$work/adb"
# The fake adb's `emu kill` ends the emulator the way the real one does: the process exits.
# shellcheck disable=SC2016 # the fake's $@ and $(cat ...) expand when it runs
printf '#!/bin/sh\necho "$@" >> "%s"\n[ -f "%s" ] && kill "$(cat "%s")"\nexit 0\n' \
  "$fake_log" "$work/target.pid" "$work/target.pid" >"$BENCH_ADB"
chmod +x "$BENCH_ADB"
spawn
reused=$spawned
echo "$reused" >"$work/target.pid"
: >"$fake_log"
BENCH_PIDS=("$reused|$STALE|")
android_stop "$reused" 5700
check "android_stop: a tracked PID that was reused gets no console kill" "$([ ! -s "$fake_log" ] && echo ok)"
check "and no signal" "$(yes_if alive "$reused")"
check "and is untracked" "$([ "${#BENCH_PIDS[@]}" = 0 ] && echo ok)"
BENCH_PIDS=()
android_stop "$reused" 5700
check "android_stop: a PID that was never tracked gets the console kill for its own serial, as before" "$(grep -qx -- '-s emulator-5700 emu kill' "$fake_log" && echo ok)"
check "and the emulator it ended is gone" "$(no_if alive "$reused")"
spawn
mine=$spawned
echo "$mine" >"$work/target.pid"
: >"$fake_log"
BENCH_PIDS=()
bench_track "$mine" "$sleep_bin"
android_stop "$mine" 5700
check "android_stop: the process that was started gets the console kill" "$(grep -qx -- '-s emulator-5700 emu kill' "$fake_log" && echo ok)"
check "and is gone" "$(no_if alive "$mine")"

# A slow start, as above: the real emulator still gets the console kill.
# shellcheck disable=SC2016 # the inner shell's $0 expands when it runs
"$BASH" -c 'sleep 1; exec "$0" 60' "$sleep_bin" &
slow=$!
pids+=("$slow")
echo "$slow" >"$work/target.pid"
: >"$fake_log"
BENCH_PIDS=()
BENCH_TRACK_WAIT=2 # 0.2 s, before the exec
bench_track "$slow" "$sleep_bin"
for _ in $(seq 1 50); do
  case $(bench_pid_cmd "$slow") in "$sleep_bin"*) break ;; *) sleep 0.1 ;; esac
done
android_stop "$slow" 5700
check "android_stop: an emulator whose command was never seen still gets the console kill" "$(grep -qx -- '-s emulator-5700 emu kill' "$fake_log" && echo ok)"
check "and is gone" "$(no_if alive "$slow")"

# --- The renderer emu ran ---

ran="$work/renderer.log"
echo "emu: running Google's gfxstream renderer from /sdk/emulator/lib64 (r37.3.10), because simee's own didn't load: x" >"$ran"
check "emu_not_simees_renderer: Google's in place of simee's that failed" "$([ "$(emu_not_simees_renderer "$ran")" = "$(cat "$ran")" ] && echo ok)"
echo "emu: gfxstream renderer from /sdk/emulator/lib64 (r37.3.10; passed over: the gfxstream fork release is preferred but not installed (emu -provision-renderer))" >"$ran"
check "emu_not_simees_renderer: Google's because simee's isn't installed" "$(yes_if emu_not_simees_renderer "$ran" | tail -1)"
printf '%s\n' "emu: gfxstream renderer from /sdk/simee/renderer-fork/simee-1/lib64 (simee's gfxstream release simee-1)" \
  "emu: gfxstream renderer from /sdk/emulator/lib64 (r37.3.10)" "emu: boot completed in 9.1s" >"$ran"
check "emu_not_simees_renderer: not simee's own, nor Google's asked for by name" "$(no_if emu_not_simees_renderer "$ran")"

# A whole android_boot: a fake emu prints its line and waits; the fake adb says the device is booted
# once emu has, or a slow machine would read the log before the line is in it.
# shellcheck disable=SC2016 # the fake's variable expands when it runs
printf '#!/bin/sh\ncase "$*" in *get-state*) echo device ;; *getprop*) [ ! -e "%s" ] || echo 1 ;; esac\n' "$work/booted" >"$BENCH_ADB"
BENCH_EMU="$work/emu"
BENCH_SDK="$work"
# shellcheck disable=SC2016 # the fake's variable expands when it runs
printf '#!/bin/sh\necho "source=$SIMEE_RENDERER_SOURCE board=$EMU_X86_BOARD qemu=$EMU_QEMU"\ncat "%s"\n: >"%s"\nexec sleep 30\n' "$work/says" "$work/booted" >"$BENCH_EMU"
chmod +x "$BENCH_EMU"
BENCH_TRACK_WAIT=2
boot_once() ( # [arm]: its status, in a subshell: bench_die exits
  BENCH_PIDS=()
  rm -f "$work/booted"
  trap 'kill "$BOOT_PID" 2>/dev/null' EXIT
  SIMEE_RENDERER_SOURCE=fork BOOT_TIMEOUT=20 android_boot "${1:-emu}" avd 5700 "$work/boot.log" 2>"$work/boot.err"
)
echo "emu: boot completed in 9.1s" >"$work/says"
check "android_boot: a boot on simee's renderer counts" "$(yes_if boot_once)"
check "and emu gets SIMEE_RENDERER_SOURCE" "$(grep -q '^source=fork ' "$work/boot.log" && echo ok)"
EMU_X86_BOARD=qemu EMU_QEMU=/q boot_once
check "and EMU_X86_BOARD and EMU_QEMU" "$(grep -qx 'source=fork board=qemu qemu=/q' "$work/boot.log" && echo ok)"
EMU_X86_BOARD=qemu EMU_QEMU=/q boot_once emu:EMU_X86_BOARD=
check "but an arm's own settings win" "$(grep -qx 'source=fork board= qemu=/q' "$work/boot.log" && echo ok)"
echo '{"results":[{"command":"x","median":0.002,"times":[0.001,0.002,0.009]}]}' >"$work/hf1.json"
echo '{"schema_version":2,"results":[{"measurements":[{"time_wall_clock":{"value":0.004,"unit":"second"}},{"time_wall_clock":{"value":0.001,"unit":"second"}}]}]}' >"$work/hf2.json"
check "hyperfine_median_ms: hyperfine 1's times" "$([ "$(hyperfine_median_ms "$work/hf1.json" 2)" = 2.00 ] && echo ok)"
check "hyperfine_median_ms: hyperfine 2's measurements" "$([ "$(hyperfine_median_ms "$work/hf2.json" 1)" = 2.5 ] && echo ok)"
cpu_said() { # emu's line, what guest_cpu makes of it
  printf 'emu: booting\n%s\nemu: boot completed in 9.1s\n' "$1" >"$work/cpu.log"
  [ "$(guest_cpu "$work/cpu.log")" = "$2" ] && echo ok
}
check "guest_cpu: KVM" "$(cpu_said "emu: guest CPU on KVM, on simee's own x86 board" "guest CPU on KVM, on simee's own x86 board")"
check "guest_cpu: simee's own CPU" "$(
  cpu_said "emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board" "guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board"
)"
check "guest_cpu: QEMU (v0.6.0's emu)" "$(cpu_said "emu: software mode: QEMU 11.1 at /a, b/q, guest CPU on TCG (-accel off)" "guest CPU on TCG (-accel off)")"
check "guest_cpu: a Mac's log says none" "$(cpu_said "emu: hello" "")"
echo "emu: running Google's gfxstream renderer from /g (r1), because simee's own didn't load: x" >"$work/says"
boot_once
check "android_boot: one on Google's in its place ends the run" "$([ $? = 2 ] && grep -q "didn't run simee's renderer" "$work/boot.err" && echo ok)"

# A device that adb lists and that never answers a call: each call is ended, so the boot's own limit still counts.
echo "emu: hello from a device that hangs" >"$work/says"
# shellcheck disable=SC2016 # the fake's variables expand when it runs
printf '#!/bin/sh\ncase "$*" in *get-state*) echo device ;; *getprop*) echo $$ >>"%s"; exec sleep 60 ;; *) echo "asked: $*, server $ANDROID_ADB_SERVER_PORT" ;; esac\n' "$work/hung" >"$BENCH_ADB"
hung_boot() (
  bench_log() { echo "$*" >&2; }
  BENCH_PIDS=()
  trap 'kill "$BOOT_PID" 2>/dev/null' EXIT
  BENCH_NAME=t BENCH_OUT="$work/out" BOOT_CALL_TIMEOUT=1 BOOT_TIMEOUT=3 android_boot emu avd 5700 "$work/boot.log" 2>"$work/boot.err"
)
t0=$SECONDS
hung_boot
status=$?
took=$((SECONDS - t0))
check "android_boot: a device that never answers adb is a failed boot" "$([ "$status" = 1 ] && grep -q 'no sys.boot_completed in 3 s' "$work/boot.err" && echo ok)"
check "and it ends at the boot's limit, not at the call's ($took s)" "$([ "$took" -lt 20 ] && echo ok)"
check "and it asked again after a call that got no answer" "$([ "$(wc -l <"$work/hung")" -ge 2 ] && echo ok)"
left=0
while read -r pid; do if alive "$pid"; then left=$((left + 1)); fi; done <"$work/hung"
check "and leaves none of its calls running" "$([ "$left" = 0 ] && echo ok)"
check "and shows the end of the emulator's log" "$(grep -q 'hello from a device that hangs' "$work/boot.err" && echo ok)"
kept=$(echo "$work"/out/failed-boots/t-*-emu)
check "and keeps its log" "$(grep -q 'hello from a device that hangs' "$kept/emulator.log" && echo ok)"
check "and what adb and its console still answer" "$(grep -q 'asked: devices -l, server $' "$kept/adb.txt" && grep -q 'asked: -s emulator-5700 emu avd status, server $' "$kept/adb.txt" && echo ok)"
check "and ends only an adb server of its own" "$(grep -q 'asked: kill-server, server 25700$' "$kept/new-connection.txt" && ! grep -q kill-server "$kept/adb.txt" && echo ok)"
t0=$SECONDS
printf '#!/bin/sh\nexec sleep 60\n' >"$BENCH_ADB"
"$sleep_bin" 3 &
ending=$!
BENCH_PIDS=()
bench_track "$ending" "$sleep_bin"
BOOT_CALL_TIMEOUT=1 android_stop "$ending" 5700
check "android_stop: a console kill that never answers is ended too" "$([ $((SECONDS - t0)) -lt 20 ] && no_if alive "$ending")"

if [ "$fails" = 0 ]; then echo "all passed"; else echo "$fails failed"; fi
exit "$([ "$fails" = 0 ] && echo 0 || echo 1)"
