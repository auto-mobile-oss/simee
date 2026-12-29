#!/usr/bin/env bash
# A short smoke test of AutoMobile's fixture app for one form factor on emu's x86 board on KVM (#4108):
#
#   scripts/ci/x86-fixture-smoke.sh <simee> <watch|auto|vision> <directory with the fixture APKs> <output dir>
#
# `emu` is the one beside <simee>. The device is made and booted with `simee create` and `simee boot`, and
# simee drives it. A row per step goes to <output dir>/steps.tsv; a failed step keeps what the screen
# held, and the steps after it still run. Fails if a step failed. It accepts no license:
# SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 in the environment does (docs/cli.md).
# shellcheck disable=SC2329 # the steps are functions that `step` calls
set -uo pipefail
usage="usage: x86-fixture-smoke.sh <simee> <watch|auto|vision> <APK dir> <output dir>"
simee=$(realpath "${1:?$usage}") ff=${2:?$usage} apks=$(realpath "${3:?$usage}") out=${4:?$usage}
emu=$(dirname "$simee")/emu
here=$(cd "$(dirname "$0")" && pwd)
adb_bin=${ANDROID_HOME:?}/platform-tools/adb
package=dev.jasonpearson.automobile
case $ff in
  watch) api=36 tag=android-wear-signed apk=wear-fixture app=$package.wearfixture first="AutoMobile Wear" ;;
  auto) api=36.1 tag=android-automotive apk=automotive-fixture app=$package.automotivefixture first="Nothing selected" ;;
  vision) api=34 tag=google-xr apk=glasses-fixture app=$package.glassesfixture first="focus: Item 1" ;;
  *) echo "$usage" >&2 && exit 2 ;;
esac
device=smoke-$ff serial='' pid='' bad=0
mkdir -p "$out"
export EMU_X86_BOARD=native RUST_BACKTRACE=0 # a step's note is the last line it printed
printf 'form factor\tstep\tresult\tseconds\tnote\n' >"$out/steps.tsv"
trap '[ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true' EXIT

s() { timeout "${limit:-60}" "$simee" "$@" </dev/null; }
adb() { timeout 30 "$adb_bin" -s "$serial" "$@" </dev/null; }

# step <name> <command>...: runs it, writes its row, and on a failure keeps the screen as it is.
step() {
  local name=$1 start rc=0 log
  shift
  log=$out/${name//[^a-z0-9]/-}
  start=$(date +%s%3N)
  "$@" >"$log.txt" 2>&1 || rc=$?
  local took=$(($(date +%s%3N) - start)) note=''
  if [ "$rc" != 0 ]; then
    bad=1
    note="exit $rc: $(grep -av '^$' "$log.txt" | tail -1 | tr '\t' ' ' | cut -c1-200)"
    echo "::error::$ff: $name: $note"
    s observe "$device" --screenshot "$log.png" >"$log.observe.json" 2>/dev/null || true
  fi
  printf '%s\t%s\t%s\t%s.%03d\t%s\n' "$ff" "$name" "$([ "$rc" = 0 ] && echo pass || echo FAIL)" \
    $((took / 1000)) $((took % 1000)) "$note" | tee -a "$out/steps.tsv"
  return "$rc"
}
shows() { s wait-for "$device" "$1" --timeout-ms 30000; }
gone() { s wait-for "$device" "$1" --for disappear --timeout-ms 30000; }
# tap_shows <element> <text>: a tap, then the text it brings.
tap_shows() { s tap "$device" --on "$1" --search-ms 10000 && shows "$2"; }
find_down() { s swipe "$device" --direction up --look-for "$1" --max-time-ms 45000; }
find_up() { s swipe "$device" --direction down --look-for "$1" --max-time-ms 45000; }
# until_true <seconds> <command>...
until_true() {
  local end=$(($(date +%s) + $1))
  shift
  until "$@"; do
    [ "$(date +%s)" -lt "$end" ] || return 1
    sleep 1
  done
}

boot() {
  local rc=0 name
  timeout 400 "$simee" boot "$device" </dev/null || rc=$?
  pid=$(pgrep -o -f -- "/emu -avd $device " || true)
  [ "$rc" = 0 ] || return "$rc"
  [ -n "$pid" ] || { echo "simee boot succeeded, and no emu runs $device" && return 1; }
  serial=$(sed -n "s/^emu: $device on \(emulator-[0-9]*\) .*/\1/p" "${ANDROID_AVD_HOME:?}/$device.avd/simee/emu.log" | head -1)
  # The device under test is the one this script made: a wrong AVD home once went unnoticed for days.
  name=$(adb emu avd name | head -1 | tr -d '\r')
  [ "$name" = "$device" ] || { echo "the device on ${serial:-no port} is '$name', not $device" && return 1; }
}
picture() {
  for _ in 1 2 3; do
    s screenshot "$device" "$out/$1.png" && python3 -I "$here/png-drawn.py" "$out/$1.png" 5000 && return
    sleep 3
  done
  echo "the screenshot shows nothing" && return 1
}
# A new watch shows "Ready to go!" on its charger once it is up, over any app: Home puts it away.
launch() {
  if [ "$ff" = watch ] && s wait-for "$device" "Ready to go!" --timeout-ms 40000; then
    s button "$device" home && gone "Ready to go!" || return 1
  fi
  s launch "$device" "$app" && shows "$first"
}
home() { s button "$device" home && s wait-for-app-state "$device" "$app" background --timeout-ms 20000; }

level() { s observe "$device" | grep -oE 'Level [0-9]+' | head -1; }
crown() {
  local was
  was=$(level)
  [ -n "$was" ] || { echo "the picker shows no level" && return 1; }
  s rotary "$device" 3 # forward, down a list (#5972)
  turned() { [ -n "$(level)" ] && [ "$(level)" != "$was" ]; }
  until_true 15 turned || { echo "the picker stayed at $was" && return 1; }
}
awake() { [[ $(adb shell dumpsys power) == *"mWakefulness=$1"* ]]; }
ambient() { s wear "$device" --ambient "$1" && { until_true 20 awake "$2" || { adb shell dumpsys power | grep mWakefulness= && return 1; }; }; }
tile() { s wear "$device" --surface tile --id "$app/.tile.FixtureTileService" && shows "Open Item 07"; }
drive() { s vehicle "$device" gear drive && s vehicle "$device" speed 12.5 && gone "This screen is not distraction-optimized."; }
park() { s vehicle "$device" speed 0 && s vehicle "$device" gear park; }

echo "::group::$ff: android-$api $tag"
"$emu" -provision "$api" -tag "$tag" -abi x86_64 >"$out/provision.txt" 2>&1 || { tail -3 "$out/provision.txt" && exit 1; }
"$adb_bin" start-server >/dev/null 2>&1
step create s create "$device" --platform android --system-image "system-images;android-$api;$tag;x86_64" --form-factor "$ff" || exit 1
step boot boot || exit 1
echo "::endgroup::"
limit=180 step install s install "$device" "$apks/$apk-debug.apk"
if step launch launch; then
  step picture picture app
  case $ff in
    watch)
      step "scroll to an item" find_down "Item 07"
      step "open it" tap_shows "Item 07" "Detail for Item 07"
      step back s button "$device" back
      step "scroll back" find_up "Rotary picker"
      step "open the picker" tap_shows "Rotary picker" "Turn the crown"
      step "turn the crown" crown
      step home home
      step tile tile
      step "ambient on" ambient on Dozing
      step "ambient off" ambient off Awake
      ;;
    auto)
      step "select a row" tap_shows "Row 02" "Selected Row 02"
      step "scroll to the last row" find_down "Row 20"
      step "scroll back" find_up "Open parked-only screen"
      step "open the parked-only screen" tap_shows "Open parked-only screen" "This screen is not distraction-optimized."
      step "driving blocks it" drive
      step "parked shows it again" park
      step "it shows" shows "This screen is not distraction-optimized."
      step back s button "$device" back
      step "the first screen" shows "Selected Row 02"
      step home home
      ;;
    *) step home home ;; # a headset
  esac
fi
step "shut down" s shutdown "$device"
cp "$ANDROID_AVD_HOME/$device.avd/simee/emu.log" "$out/" 2>/dev/null
exit "$bad"
