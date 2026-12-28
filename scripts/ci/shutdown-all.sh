#!/usr/bin/env bash
# How long `simee shutdown --all` takes for a number of Android devices, and whether the units in
# packaging/systemd shut devices down on an EC2 spot notice (#5618):
#
#   scripts/ci/shutdown-all.sh <simee> <output dir> times <devices> <rounds>
#   scripts/ci/shutdown-all.sh <simee> <output dir> units
#
# Linux with KVM and systemd, root through sudo. `units` puts simee, emu and the units on the machine, and a
# stand-in for the instance metadata service on a local port: run it on a machine that is thrown away.
set -euo pipefail
simee=$(realpath "${1:?simee}") out=${2:?output dir} what=${3:?times or units}
mkdir -p "$out"
out=$(realpath "$out")
adb_bin=${ANDROID_HOME:?}/platform-tools/adb
work=$(mktemp -d "${RUNNER_TEMP:-/tmp}/all.XXXXXX")
export SIMEE_STATE_DIR=$work/state ANDROID_AVD_HOME=$work/avd
mkdir "$ANDROID_AVD_HOME"

now() { date +%s%3N; }
running() { pgrep -c -f -- "/emu -avd all-" || true; }
# make N: devices all-1 to all-N, the others cloned from the first once it has been set up.
make() {
  local i
  "$simee" create all-1 --platform android --system-image 36 --ram-mb 1536
  "$simee" boot all-1 --timeout 300
  sleep 15
  "$simee" shutdown all-1
  for ((i = 2; i <= $1; i++)); do "$simee" clone all-1 "all-$i"; done
}
names() { seq -f 'all-%g' 1 "$1"; }
fail() {
  echo "::error::$1"
  exit 1
}

if [ "$what" = times ]; then
  devices=${4:?devices} rounds=${5:?rounds}
  make "$devices"
  for ((r = 1; r <= rounds; r++)); do
    # shellcheck disable=SC2046 # one word per device
    "$simee" boot-many $(names "$devices") -j 2 --timeout 900 --json >"$out/boot-$devices-$r.json" ||
      echo "::notice::round $r: a slow host left a device with a dialog on its screen, or worse"
    # A device whose System UI hangs behind its dialog runs, and has to be shut down like the others.
    [ "$(running)" = "$devices" ] || fail "$(running) of $devices devices run"
    sleep 10
    free -m >"$out/memory-$devices-$r.txt"
    "$adb_bin" -s "$("$adb_bin" devices | sed -n 's/^\(emulator-[0-9]*\).*/\1/p' | head -1)" shell "echo $r >/data/local/tmp/last"
    start=$(now)
    "$simee" shutdown --all --json >"$out/down-$devices-$r.json" || fail "round $r: not every device was down in time"
    printf '%s\t%s\t%s\n' "$devices" "$r" "$(($(now) - start))" | tee -a "$out/rows-$devices.tsv"
    [ "$(running)" = 0 ] || fail "$(running) devices still run after it said they were down"
  done
  python3 -I - "$out" "$devices" <<'PY' | tee "$out/table-$devices.md"
import json, pathlib, sys
out, n = pathlib.Path(sys.argv[1]), sys.argv[2]
ms = sorted(int(l.split("\t")[2]) for l in (out / f"rows-{n}.tsv").read_text().splitlines())
rows = [d for f in out.glob(f"down-{n}-*.json") for d in json.loads(f.read_text())["devices"]]
unsynced = sum(d.get("synced") is False for d in rows)
boots = [d for f in out.glob(f"boot-{n}-*.json") for d in json.loads(f.read_text())["devices"]]
hung = sum("error" in d for d in boots)
print("| Devices | Rounds | Shutdown, seconds | Sync took over 5 s or failed | Had a dialog up |\n|---|---|---|---|---|")
print(f"| {n} | {len(ms)} | {', '.join(f'{m / 1000:.1f}' for m in ms)} | {unsynced} of {len(rows)} | {hung} of {len(boots)} |")
PY
  exit 0
fi

make 2
sudo install -m 755 "$simee" "$(dirname "$simee")/emu" packaging/systemd/simee-spot-watch /usr/local/bin/
sudo install -m 644 packaging/systemd/simee-devices.service packaging/systemd/simee-spot.service /etc/systemd/system/
drop_in() {
  sudo mkdir -p "/etc/systemd/system/$1.d"
  sudo tee "/etc/systemd/system/$1.d/test.conf" >/dev/null
}
drop_in simee-devices.service <<EOF
[Service]
User=$(id -un)
Environment=SIMEE_STATE_DIR=$SIMEE_STATE_DIR ANDROID_AVD_HOME=$ANDROID_AVD_HOME ANDROID_HOME=$ANDROID_HOME
EOF
drop_in simee-spot.service <<'EOF'
[Service]
Environment=SIMEE_SPOT_METADATA=http://127.0.0.1:8169 SIMEE_SPOT_EVERY=1
EOF
cat >"$work/metadata.py" <<'PY'
import http.server, pathlib, sys
notice = pathlib.Path(sys.argv[1])
class Metadata(http.server.BaseHTTPRequestHandler):
    def answer(self, code, text=""):
        self.send_response(code)
        self.end_headers()
        self.wfile.write(text.encode())
    def do_PUT(self):
        self.answer(200, "a-token") if self.path == "/latest/api/token" else self.answer(404)
    def do_GET(self):
        if self.headers.get("X-aws-ec2-metadata-token") != "a-token":
            return self.answer(401)
        if self.path == "/latest/meta-data/spot/instance-action" and notice.exists():
            return self.answer(200, notice.read_text())
        self.answer(404)
http.server.HTTPServer(("127.0.0.1", 8169), Metadata).serve_forever()
PY
python3 -I "$work/metadata.py" "$work/notice" 2>"$out/metadata.log" &
metadata=$!
trap 'kill "$metadata"' EXIT
sudo systemctl daemon-reload
"$simee" boot-many all-1 all-2 -j 2 --timeout 300
# One is somebody's: the unit's --force stops it too.
"$simee" serve >"$out/serve.log" 2>&1 &
server=$!
for _ in $(seq 50); do
  [ ! -S "$SIMEE_STATE_DIR/simee.sock" ] || break
  sleep 0.1
done
"$simee" call device_lease '{"device": "all-2", "action": "acquire", "owner": "test", "ttl_s": 3600, "persist": true}'
kill -TERM "$server"
wait "$server" || true
sudo systemctl start simee-devices.service simee-spot.service
sleep 5
[ "$(running)" = 2 ] || fail "a device stopped with no notice"
systemctl is-active simee-spot.service simee-devices.service
start=$(now)
echo '{"action": "terminate", "time": "2026-01-01T00:02:00Z"}' >"$work/notice"
# "deactivating" is a unit still at it, which `is-active -q` takes for one that has stopped.
until [[ $(systemctl is-active simee-devices.service) =~ ^(inactive|failed)$ ]]; do
  [ $(($(now) - start)) -lt 120000 ] || fail "the devices' unit didn't stop within the two minutes"
  sleep 0.2
done
took=$(($(now) - start))
sudo journalctl -u simee-devices.service -u simee-spot.service --no-pager | tee "$out/journal.txt"
[ "$(running)" = 0 ] || fail "$(running) devices run after the unit stopped"
[ "$(systemctl show -P Result simee-devices.service)" = success ] || fail "the devices' unit failed"
echo "Two devices were down $((took / 1000)) s after the notice." | tee "$out/table-units.md"
