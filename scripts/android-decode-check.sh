#!/usr/bin/env bash
# Video decode check for a booted Android device, with no app installed and no network: a 320x240
# H.264 clip of SMPTE color bars (made here with ffmpeg) is pushed and played by the image's own
# decoder (MediaCodec, through scripts/android-decode-check/DecodeCheck.java run by app_process)
# into a layer of its own at the display's top-left corner. While it plays, the screen is captured
# twice, from the host (what a stream or `simee screenshot` shows: the emulator's composited
# frame) and from the guest (`screencap`: SurfaceFlinger's own composition), and the seven bars
# are read back from each. Then logcat is searched for native crashes and aborts since the start.
#
#   scripts/android-decode-check.sh <serial> [out-dir]
#
# Prints one line per capture, `host=picture|green|black|wrong` and `guest=...`, the decoder and
# frames rendered, and any `Fatal signal` / `Abort message` lines; exits 0 only when both
# captures show the bars and nothing aborted. Works against emu (the host capture is `simee
# screenshot`) and the stock emulator (its console's `screenrecord screenshot`). Needs adb,
# ffmpeg, javac and an SDK with build-tools (d8) and a platform android.jar. `SIMEE` names the
# simee binary (default: target/release/simee, else simee on PATH). The captures stay in out-dir.
set -uo pipefail
serial=${1:?usage: scripts/android-decode-check.sh <serial> [out-dir]}
if [[ -n ${2:-} ]]; then
  mkdir -p "$2" || exit 2
  out=$(cd "$2" && pwd)
else
  out=$(mktemp -d "${TMPDIR:-/tmp}/decode-check.XXXXXX")
fi
[[ -n $out && $out != / ]] || {
  echo "decode-check: empty out-dir" >&2
  exit 2
}
cd "$(dirname "$0")/.." || exit 1
sdk=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/Library/Android/sdk}}
[[ -x $sdk/platform-tools/adb ]] || {
  echo "decode-check: needs adb at $sdk/platform-tools/adb" >&2
  exit 2
}
adb() { "$sdk/platform-tools/adb" -s "$serial" "$@"; }
trap 'adb shell rm -f /data/local/tmp/decode-check.mp4 /data/local/tmp/decode-check.dex >/dev/null 2>&1' EXIT
need() { command -v "$1" >/dev/null 2>&1 || {
  echo "decode-check: needs $1" >&2
  exit 2
}; }
need ffmpeg
need javac
d8=$(find "$sdk/build-tools" -maxdepth 2 -name d8 2>/dev/null | sort -V | tail -1)
jar=$(find "$sdk/platforms" -maxdepth 2 -name android.jar 2>/dev/null | sort -V | tail -1)
[[ -n $d8 && -n $jar ]] || {
  echo "decode-check: needs build-tools (d8) and a platform under $sdk" >&2
  exit 2
}
simee=${SIMEE:-target/release/simee}
[[ -x $simee ]] || simee=$(command -v simee || true)

# The clip and the player, built once into out-dir.
ffmpeg -hide_banner -loglevel error -y -f lavfi -i smptebars=size=320x240:rate=30 -t 30 \
  -c:v libx264 -profile:v baseline -pix_fmt yuv420p -movflags +faststart "$out/bars.mp4" || exit 2
mkdir -p "$out/classes"
javac -nowarn --release 8 -cp "$jar" -d "$out/classes" scripts/android-decode-check/DecodeCheck.java || exit 2
"$d8" --min-api 29 --lib "$jar" --output "$out" "$out/classes/DecodeCheck.class" || exit 2
adb push "$out/bars.mp4" /data/local/tmp/decode-check.mp4 >/dev/null || exit 2
adb push "$out/classes.dex" /data/local/tmp/decode-check.dex >/dev/null || exit 2

# The seven bars along row 80 of the clip (its top two thirds), at each bar's center.
bars() {
  ffmpeg -hide_banner -loglevel error -i "$1" -vf crop=320:1:0:80 -f rawvideo -pix_fmt rgb24 - 2>/dev/null |
    od -An -v -tu1 | tr -s ' \n' '\n' | grep -v '^$' |
    awk '{ v[NR - 1] = $1 } END {
      split("191 191 191  191 191 0  0 191 191  0 191 0  191 0 191  191 0 0  0 0 191", want, " ")
      ok = 0; green = 0; dark = 0; n = 0
      for (i = 0; i < 7; i++) {
        x = int(22 + i * 320 / 7); r = v[x * 3]; g = v[x * 3 + 1]; b = v[x * 3 + 2]
        if (r == "") { print "none"; exit }
        d = 0
        for (c = 0; c < 3; c++) { e = v[x * 3 + c] - want[i * 3 + c + 1]; d += e < 0 ? -e : e }
        if (d < 120) ok++
        if (r < 30 && g > 100 && g < 170 && b < 30) green++
        if (r + g + b < 45) dark++
        n++
        s = s sprintf("%s%d,%d,%d", i ? " " : "", r, g, b)
      }
      verdict = ok == 7 ? "picture" : green == 7 ? "green" : dark == 7 ? "black" : "wrong"
      print verdict " (" s ")"
    }'
}

host_shot() {
  if [[ -n $simee ]] && avd=$(adb emu avd name 2>/dev/null | head -1 | tr -d '\r') && [[ -n $avd ]] &&
    "$simee" screenshot "$avd" "$1" >/dev/null 2>&1; then
    return 0
  fi
  # The stock emulator: its console writes the host frame to a directory.
  local dir="$out/stock-shot"
  rm -rf "${dir:?}" && mkdir -p "$dir"
  adb emu screenrecord screenshot "$dir" >/dev/null 2>&1 && sleep 1 &&
    cp "$(find "$dir" -name '*.png' | head -1)" "$1" 2>/dev/null
}

since=$(adb shell "date '+%m-%d %H:%M:%S.000'" | tr -d '\r')
adb shell "CLASSPATH=/data/local/tmp/decode-check.dex app_process /system/bin DecodeCheck /data/local/tmp/decode-check.mp4 8" >"$out/player.txt" 2>&1 &
player=$!
sleep 4
host_shot "$out/host.png" || echo "decode-check: no host capture" >&2
# With several displays (Automotive) screencap writes a warning before the PNG.
adb exec-out screencap -p | LC_ALL=C perl -0777 -pe 's/\A.*?(?=\x89PNG)//s' >"$out/guest.png"
wait "$player"
player_status=$?
if ((player_status != 0)); then
  echo "decode-check: player exited $player_status; last lines of $out/player.txt:" >&2
  tail -n 30 "$out/player.txt" >&2
fi
host=$(bars "$out/host.png")
guest=$(bars "$out/guest.png")
aborts=$(adb logcat -d -b all -T "$since" 2>/dev/null | grep -E 'Fatal signal|Abort message' || true)
echo "host=$host"
echo "guest=$guest"
grep 'decode-check:' "$out/player.txt" | tr -d '\r'
[[ -n $aborts ]] && printf 'aborts:\n%s\n' "$aborts"
echo "captures: $out"
[[ $host == picture* && $guest == picture* && -z $aborts ]]
