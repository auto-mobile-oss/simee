#!/usr/bin/env bash
# A Mac run by `simee service install --launchd` and one config file (#4280): service-host.sh's checks, with one iOS
# simulator in place of its emulator.
#
#   scripts/ci/service-host-mac.sh <simee> <output dir>
#
# macOS with Xcode, an iOS runtime and root through sudo. It installs simee, a LaunchDaemon and /etc/simee/host.toml on
# the machine: run it on one that is thrown away. What must hold:
#   - the daemon is given no environment but HOME, and with its pool warm `ready` is true;
#   - /readyz is 503 and says why while a golden is missing, and while the ceiling is full;
#   - after SIGKILL the daemon is back, the session and its lease are what they were, and the simulator never stopped.
set -euo pipefail
simee=${1:?simee} out=${2:?output dir}
mkdir -p "$out"
out=$(cd "$out" && pwd)
unit=dev.simee.serve plist=/Library/LaunchDaemons/dev.simee.serve.plist
state=/usr/local/var/simee socket=/usr/local/var/simee/serve.sock ready=http://127.0.0.1:8377/readyz
fail() {
  echo "::error::$1"
  exit 1
}
# shellcheck disable=SC2329 # the trap calls it
finish() {
  sudo cat /var/log/simee-serve.log | cat >"$out/serve.log" || true
  sudo launchctl print "system/$unit" 2>&1 | cat >"$out/launchctl.txt" || true
  xcrun simctl list devices booted >"$out/booted.txt" || true
  tail -60 "$out/serve.log"
}
trap finish EXIT

sudo mkdir -p /usr/local/bin "$state"
sudo install -m 755 "$simee" /usr/local/bin/simee
sudo chown "$USER" "$state"
# The device the pool names, in the default set of the service's user.
udid=$(xcrun simctl create svc-1 "iPhone 17")
echo "simulator $udid"

# config GOLDENS: the whole host in one file.
config() {
  sudo mkdir -p /etc/simee
  sudo tee /etc/simee/host.toml >/dev/null <<TOML
state_dir = "$state"
socket = "$socket"
goldens = [$1]

[ceilings]
total = 1

[[pools]]
name = "ci"
platform = "ios"
candidates = ["$udid"]
warm_min = 1
max = 1

[mcp]
http = "127.0.0.1:8377"
TOML
  /usr/local/bin/simee config check
}
# The status and body /readyz answers, as `503 {...}`; `000` when nothing answers.
readyz() {
  local code
  code=$(curl -s -m 10 -o "$out/readyz.json" -w '%{http_code}' "$ready") || true
  echo "$code $(cat "$out/readyz.json" 2>/dev/null)"
}
# until_readyz SECONDS PATTERN: waits for an answer that matches, and prints it.
until_readyz() {
  local end=$((SECONDS + $1)) got=""
  while [ "$SECONDS" -lt "$end" ]; do
    got=$(readyz)
    if [[ $got =~ $2 ]]; then
      echo "$got" | tee -a "$out/answers.txt"
      return 0
    fi
    sleep 2
  done
  fail "/readyz never matched '$2' in $1 s; last: $got"
}
# A socket call to the service, never served in this process.
call() { env SIMEE_SOCKET="$socket" SIMEE_STATE_DIR="$state" SIMEE_REQUIRE_SERVER=1 /usr/local/bin/simee call "$@"; }
main_pid() { sudo launchctl print "system/$unit" 2>/dev/null | awk '$1 == "pid" {print $3; exit}'; }
# The simulator's own launchd, whose life is the simulator's.
simulator() { pgrep -f "launchd_sim .*$udid" | sort | head -1; }
pick() { python3 -I -c 'import json, sys; v = json.load(sys.stdin); print(eval(sys.argv[1]))' "$1"; }

config '"no-such-golden"'
# With nothing of this shell's environment: what sudo and the daemon's file give is all there is.
sudo env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin /usr/local/bin/simee service install --launchd --user "$USER" --command serve -- --mcp-http
tee "$out/unit.plist" <"$plist"
[ "$(plutil -extract EnvironmentVariables json -o - "$plist")" = "{\"HOME\":\"${HOME//\//\\/}\"}" ] ||
  fail "the daemon's environment is $(plutil -extract EnvironmentVariables json -o - "$plist"), not HOME alone"

echo "== a golden is missing"
until_readyz 90 '^503 .*no-such-golden'
config ''
sudo launchctl kill SIGHUP "system/$unit"

echo "== the pool warms and the host is ready"
# A new simulator's first boot took 17 minutes on a hosted Mac (2026-12-28).
until_readyz 2100 '^200 .*"ready": ?true'
[ -n "$(simulator)" ] || fail "no simulator runs"

echo "== the ceiling is full"
# One device may run, and a session holds it. A one-shot session needs no heartbeat.
call session_open '{"requirements": {"platform": "ios"}, "one_shot": true, "idle_s": 1800, "timeout_s": 600}' >"$out/session.json"
session=$(pick 'v["session"]' <"$out/session.json") owner=$(pick 'v["lease"]["owner"]' <"$out/session.json")
until_readyz 60 '^503 .*"free": ?0'

echo "== SIGKILL"
before=$(main_pid) sim=$(simulator)
sudo kill -KILL "$before"
end=$((SECONDS + 90))
until [ -n "$(main_pid)" ] && [ "$(main_pid)" != "$before" ] && [[ $(readyz) != 000* ]]; do
  [ "$SECONDS" -lt "$end" ] || fail "the daemon wasn't back 90 s after SIGKILL"
  sleep 1
done
echo "main process $before, then $(main_pid)" | tee -a "$out/answers.txt"
[ "$(simulator)" = "$sim" ] || fail "the simulator's launchd was $sim and is $(simulator)"
call session_status "{\"session\": \"$session\"}" | tee "$out/session-after.json"
# The lease holds: the session's owner may act, another may not.
call tap "{\"device\": \"$udid\", \"x\": 200, \"y\": 400, \"owner\": \"$owner\"}"
if call tap "{\"device\": \"$udid\", \"x\": 200, \"y\": 400, \"owner\": \"someone-else\"}" 2>"$out/refused.txt"; then
  fail "another owner could use the session's device"
fi
cat "$out/refused.txt"

echo "== closed, the host is ready again"
call session_close "{\"session\": \"$session\"}"
until_readyz 1200 '^200 .*"ready": ?true'

echo "== uninstall"
sudo /usr/local/bin/simee service uninstall --launchd --command serve
[ ! -e "$plist" ] || fail "the daemon's file is still there"
[ -n "$(simulator)" ] || fail "uninstalling the service stopped the simulator"
xcrun simctl shutdown "$udid"
echo "a Mac host from one file: all checks passed"
