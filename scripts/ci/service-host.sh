#!/usr/bin/env bash
# A Linux host run by `simee service install` and one config file (#4280): docs/farm.md "A host service".
#
#   scripts/ci/service-host.sh <simee> <output dir>
#
# Linux with KVM and systemd, root through sudo, `emu` beside simee and Android's SDK set up in $ANDROID_HOME. It installs
# simee, a unit and /etc/simee/host.toml on the machine: run it on one that is thrown away. What must hold:
#   - the service has no environment of its own, and with its pool warm `ready` is true;
#   - /readyz is 503 and says why while a golden is missing, and while the ceiling is full;
#   - after SIGKILL the unit is back, the session and its lease are what they were, and the device never stopped.
set -euo pipefail
simee=$(realpath "${1:?simee}") out=${2:?output dir}
mkdir -p "$out"
out=$(realpath "$out")
sdk=${ANDROID_HOME:?} unit=simee-serve state=/var/lib/simee socket=/run/simee/simee.sock ready=http://127.0.0.1:8377/readyz
fail() {
  echo "::error::$1"
  exit 1
}
# shellcheck disable=SC2329 # the trap calls it
finish() {
  sudo journalctl -u "$unit" --no-pager | cat >"$out/journal.txt" || true
  cp "$state/avd/svc-1.avd/simee/emu.log" "$out/" || true
  tail -40 "$out/journal.txt"
}
trap finish EXIT

sudo install -m 755 "$simee" "$(dirname "$simee")/emu" /usr/local/bin/
sudo install -d -o "$USER" "$state" "$state/avd"
# The device the pool names, made as the service's user in the service's directories.
prepare() { env PATH="/usr/local/bin:$PATH" SIMEE_IN_PROCESS=1 SIMEE_STATE_DIR="$state" ANDROID_AVD_HOME="$state/avd" "$@"; }
# emu's own command, which keeps the image's golden; `simee create` makes none.
prepare emu -create-avd svc-1 -sysdir "$(dirname "$(find "$sdk/system-images/android-36" -name system.img | head -1)")"

# config GOLDENS: the whole host in one file.
config() {
  sudo install -d /etc/simee
  sudo tee /etc/simee/host.toml >/dev/null <<TOML
state_dir = "$state"
avd_dir = "$state/avd"
android_sdk_dir = "$sdk"
socket = "$socket"
goldens = [$1]

[ceilings]
total = 1

[[pools]]
name = "ci"
platform = "android"
candidates = ["svc-1"]
warm_min = 1
max = 1

[mcp]
http = "127.0.0.1:8377"
TOML
  simee config check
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
call() { env SIMEE_SOCKET="$socket" SIMEE_STATE_DIR="$state" SIMEE_REQUIRE_SERVER=1 simee call "$@"; }
main_pid() { systemctl show -P MainPID "$unit"; }
emulator() { pgrep -f -- "/emu -avd svc-1 " | sort | head -1; }
pick() { python3 -I -c 'import json, sys; v = json.load(sys.stdin); print(eval(sys.argv[1]))' "$1"; }

config '"android-36", "android-29"'
# With nothing of this shell's environment: what sudo and the unit give is all there is.
sudo env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin /usr/local/bin/simee service install --systemd --user "$USER" --command serve -- --mcp-http
systemctl cat "$unit" | tee "$out/unit.txt"
[ -z "$(systemctl show -P Environment "$unit")" ] || fail "the unit sets an environment"

echo "== a golden is missing"
until_readyz 60 '^503 .*android-29'
config '"android-36"'
sudo systemctl reload "$unit"

echo "== the pool warms and the host is ready"
until_readyz 900 '^200 .*"ready": ?true'
[ -n "$(emulator)" ] || fail "no emulator runs"

echo "== the ceiling is full"
# One device may run, and a session holds it. A one-shot session needs no heartbeat.
call session_open '{"requirements": {"platform": "android"}, "one_shot": true, "idle_s": 1800, "timeout_s": 600}' >"$out/session.json"
session=$(pick 'v["session"]' <"$out/session.json") owner=$(pick 'v["lease"]["owner"]' <"$out/session.json")
device=$(pick 'v["device"] if isinstance(v["device"], str) else v["device"].get("name") or v["device"]["udid"]' <"$out/session.json")
until_readyz 60 '^503 .*"free": ?0'

echo "== SIGKILL"
before=$(main_pid) emu=$(emulator)
sudo kill -KILL "$before"
end=$((SECONDS + 60))
until [ "$(main_pid)" != "$before" ] && [ "$(main_pid)" != 0 ] && [[ $(readyz) != 000* ]]; do
  [ "$SECONDS" -lt "$end" ] || fail "the unit wasn't back 60 s after SIGKILL"
  sleep 1
done
echo "main process $before, then $(main_pid)" | tee -a "$out/answers.txt"
[ "$(emulator)" = "$emu" ] || fail "the emulator was $emu and is $(emulator)"
call session_status "{\"session\": \"$session\"}" | tee "$out/session-after.json"
# The lease holds: the session's owner may act, another may not.
call tap "{\"device\": \"$device\", \"x\": 300, \"y\": 600, \"owner\": \"$owner\"}"
if call tap "{\"device\": \"$device\", \"x\": 300, \"y\": 600, \"owner\": \"someone-else\"}" 2>"$out/refused.txt"; then
  fail "another owner could use the session's device"
fi
cat "$out/refused.txt"

echo "== closed, the host is ready again"
call session_close "{\"session\": \"$session\"}"
until_readyz 600 '^200 .*"ready": ?true'

echo "== uninstall"
sudo /usr/local/bin/simee service uninstall --systemd --command serve
[ ! -e "/etc/systemd/system/$unit.service" ] || fail "the unit's file is still there"
[ -n "$(emulator)" ] || fail "uninstalling the service stopped the device"
prepare simee shutdown svc-1
