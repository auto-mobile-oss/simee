#!/usr/bin/env bash
# android-test-check.sh SIMEE APP_APK TEST_APK DEVICE...: `simee android-test` on real devices (#5475).
# Runs ondevice/android/android-test-fixture's suite on the first device and then on all of them, and
# fails unless both reports are the same and say what each of the suite's tests is there to show.
# Prints the wall time of each run. BACKEND (auto) is `--backend`. The devices have to be running;
# the two APKs are uninstalled at the end.
set -euo pipefail

simee=$1 app=$2 suite=$3
shift 3
work=$(mktemp -d "${TMPDIR:-/tmp}/android-test.XXXXXX")
id=dev.jasonpearson.automobile.androidtestfixture
devices=("$@")
# shellcheck disable=SC2329 # called by the trap
clean() {
  for d in "${devices[@]}"; do
    "$simee" uninstall "$d" "$id.test" >/dev/null 2>&1 || true
    "$simee" uninstall "$d" "$id" >/dev/null 2>&1 || true
  done
  rm -rf "$work"
}
trap clean EXIT

run() { # NAME DEVICE...
  local out=$work/$1.json rc=0
  shift
  "$simee" android-test "$@" --app "$app" --test "$suite" --test-timeout-s 10 --backend "${BACKEND:-auto}" --json >"$out" 2>"$work/err" || rc=$?
  [ "$rc" = 1 ] || {
    cat "$work/err"
    echo "a suite with failures ended with $rc, not 1"
    exit 1
  }
}
run one "${devices[0]}"
run all "${devices[@]}"

python3 -I - "$work/one.json" "$work/all.json" <<'PY'
import json, sys

one, every = (json.load(open(f)) for f in sys.argv[1:])
want = {
    "CrashTest": {"one": "ok", "crashes": "error", "three": "ok"},
    "HangTest": {"one": "ok", "hangs": "error", "three": "ok"},
    "EndingsTest": {"passes": "ok", "runsInTheApp": "ok", "fails": "failure", "throws": "error", "ignored": "ignored", "assumes": "assumption_failure"},
} | {f"Slow{i}Test": {"takesThreeSeconds": "ok"} for i in range(1, 9)}


def results(run):
    found = {}
    for t in run["results"]:
        found.setdefault(t["class"].rsplit(".", 1)[1], {})[t["test"]] = t["status"]
    return found


for name, run in (("1 device", one), (f"{len(every['devices'])} devices", every)):
    assert results(run) == want, (name, results(run))
    stacks = {t["test"]: t.get("stack", "") for t in run["results"]}
    assert "the app crashes here" in stacks["crashes"], stacks["crashes"]
    assert "still running after 10 s" in stacks["hangs"], stacks["hangs"]
    assert not any("lost" in d for d in run["devices"]), run["devices"]
    print(f"{name} ({run['backend_used']}): {run['duration_ms']} ms for {run['tests']} tests, listed in {run['list_ms']} ms, installed in {run['install_ms']} ms;",
          ", ".join(f"{d['device']} {d['tests']} in {d['runs']}" for d in run["devices"]))
print("the same results")
PY
