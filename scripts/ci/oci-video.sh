#!/usr/bin/env bash
# Checks that the simee in a running container encodes H.264 (#3657): scripts/ci/oci-image.sh calls it on the
# container whose device has booted.
#
#   scripts/ci/oci-video.sh <container> <device> <output dir>
#
# `doctor` names the encoder, a recording made through the API decodes as H.264 with frames, and `stream_start`
# publishes over WHIP to MediaMTX, which hands the same video on. MediaMTX and ffmpeg are the pinned builds CI
# tests with, copied in: the server listens on the container's own loopback.
set -euo pipefail
box=${1:?container} device=${2:?device} out=${3:?output dir}
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
serial=emulator-5554
tools=$(mktemp -d)
trap 'rm -rf "$tools"' EXIT
fail() {
  echo "::error::$1"
  docker exec "$box" cat /tmp/mediamtx.log 2>/dev/null | tail -40 || true
  exit 1
}
inside() { timeout "$1" docker exec "$box" "${@:2}"; }
call() { inside 60 simee call "$1" "$2"; }
# move: something on the screen changes, so that there is more than one frame to encode.
move() {
  for _ in 1 2 3 4; do
    inside 20 adb -s "$serial" shell 'input swipe 270 700 270 200 300; input swipe 270 200 270 700 300'
  done
}
# decoded <what> <ffmpeg input arguments>...: how many frames of H.264 the container's ffmpeg decodes; at least 10.
decoded() {
  local what=$1 log=$out/$1-ffmpeg.txt frames
  shift
  inside 60 /tmp/ffmpeg -hide_banner -nostdin "$@" -map 0:v:0 -f null - >"$log" 2>&1 || {
    tail -30 "$log"
    fail "ffmpeg can't decode the $what"
  }
  grep -q 'Video: h264' "$log" || fail "the $what isn't H.264"
  frames=$(tr '\r' '\n' <"$log" | sed -n 's/^frame= *\([0-9]*\).*/\1/p' | tail -1)
  [ "${frames:-0}" -ge 10 ] || fail "the $what has ${frames:-no} frames"
  echo "$what: $frames H.264 frames, $(sed -n 's/.*Video: h264.*, \([0-9]*x[0-9]*\).*/\1/p' "$log" | head -1)" | tee -a "$out/video.txt"
}

: >"$out/video.txt"
mediamtx=$("$here/../mediamtx-fetch.sh" "$tools/mediamtx")
ffmpeg=$("$here/ffmpeg-fetch.sh" "$tools/ffmpeg")
docker cp -q "$mediamtx" "$box:/tmp/mediamtx"
docker cp -q "$ffmpeg" "$box:/tmp/ffmpeg"
docker cp -q "$here/../../tests/mediamtx/mediamtx.yml" "$box:/tmp/mediamtx.yml"

encoder=$(call doctor '{}' | jq -c .encoder)
echo "doctor: $encoder" | tee -a "$out/video.txt"
[ "$(jq -r .h264 <<<"$encoder")" = true ] || fail "doctor says this simee has no H.264 encoder: $encoder"

started=$(call record_start "{\"device\":\"$device\",\"max_duration_s\":60}")
id=$(jq -r .id <<<"$started")
move
call record_stop "{\"id\":\"$id\"}" >"$out/recording.json"
dir=$(inside 10 find /data -type d -path "*/recordings/*/$id")
[ -n "$dir" ] || fail "no folder of recording $id under /data"
inside 10 sh -c "cat '$dir/video/init.mp4' \$(ls '$dir'/video/seg-*.m4s | sort -V) >/tmp/recording.mp4"
decoded recording -i /tmp/recording.mp4

docker exec -d -e MTX_RTSP=yes -e MTX_RTSPADDRESS=127.0.0.1:8554 -e 'MTX_RTSPTRANSPORTS=tcp' "$box" \
  sh -c 'exec /tmp/mediamtx /tmp/mediamtx.yml >/tmp/mediamtx.log 2>&1'
for _ in $(seq 1 40); do
  if inside 5 curl -fsS -o /dev/null http://127.0.0.1:9997/v3/paths/list 2>/dev/null; then break; fi
  sleep 0.5
done
stream=$(call stream_start "{\"device\":\"$device\",\"whip_url\":\"http://127.0.0.1:8889/ci/whip\"}" | jq -r .stream_id)
move &
mover=$!
decoded stream -rtsp_transport tcp -t 4 -i rtsp://127.0.0.1:8554/ci
wait "$mover"
call stream_status "{\"stream_id\":\"$stream\"}" >"$out/stream.json"
jq -e '.state == "running"' "$out/stream.json" >/dev/null || fail "the stream isn't running: $(cat "$out/stream.json")"
call stream_stop "{\"stream_id\":\"$stream\"}" >/dev/null
inside 10 pkill -x mediamtx
