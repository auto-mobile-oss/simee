#!/usr/bin/env bash
# Tests the container image (packaging/oci, #4245) on an x86_64 host with Docker and /dev/kvm, with the
# flags docs/install.md "Linux: a container image" gives:
#
#   scripts/ci/oci-image.sh <image> <output dir>
#
# The image runs as a user that isn't root and has no QEMU and no Google package. Without the license it
# stops and names it. With it, an API 36 device boots on KVM to `sys.boot_completed` in a container with no
# capabilities, `adb devices` there lists it, and `docker stop` ends both in order; the same volume boots it
# again with no download. The device's screen is recorded and streamed as H.264 (oci-video.sh). Where neither KVM nor
# simee's own CPU can run a guest, a start and a boot fail at once and say why. `simee mcp --http` refuses to listen beyond loopback without TLS or without a
# token, and with TLS answers only the token. Every wait is bounded.
#
# SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 in the environment accepts the license, as elsewhere in CI.
set -euo pipefail
image=${1:?image} out=${2:?output dir}
: "${SIMEE_ACCEPT_ANDROID_SDK_LICENSE:?accepts the Android SDK License for the download}"
mkdir -p "$out"
box=simee-oci-$$
volume=$box-data
avd=/data/avd/ci.avd
# logs: what the containers there are, and the device's emu, have printed.
logs() {
  local c
  for c in "$box" "$box-mcp"; do
    docker container inspect "$c" >/dev/null 2>&1 || continue
    echo "--- docker logs $c"
    docker logs "$c" 2>&1 | tail -100 || true
  done
  if docker cp "$box:$avd/simee/emu.log" "$out/emu.log" >/dev/null 2>&1; then
    echo "--- emu.log"
    tail -100 "$out/emu.log"
  fi
}
fail() {
  echo "::error::$1"
  logs
  exit 1
}
cleanup() {
  docker logs "$box" >"$out/container.log" 2>&1 || true
  local log
  for log in emu.log console.log; do
    docker cp "$box:$avd/simee/$log" "$out/$log" >/dev/null 2>&1 || true
  done
  docker rm -f "$box" "$box-mcp" >/dev/null 2>&1 || true
  docker volume rm "$volume" >/dev/null 2>&1 || true
}
trap cleanup EXIT
inside() { timeout "$1" docker exec "$box" "${@:2}"; }
# refuses <wanted text> <docker run arguments>...: the container ends by itself, failing, and says that.
refuses() {
  local want=$1 rc=0 said
  shift
  said=$(timeout 120 docker run --rm "$@" 2>&1 </dev/null) || rc=$?
  echo "$said"
  { [ "$rc" != 0 ] && [ "$rc" != 124 ]; } || fail "it should have refused, and exited $rc (124: still running after 120 s): $*"
  grep -qiF -- "$want" <<<"$said" || fail "the refusal doesn't say '$want'"
}

echo "::group::What is in the image"
docker image ls "$image"
[ "$(docker run --rm "$image" id -u)" = 1000 ] || fail "the image doesn't run as uid 1000"
docker run --rm "$image" sh -c 'simee --version; emu -version'
found=$(docker run --rm --user 0 "$image" find / -xdev \( -name 'qemu-system*' -o -name adb -o -name system.img \))
[ -z "$found" ] || fail "the image holds $found"
echo "::endgroup::"

echo "::group::No license, no download"
# Each package names its own license, and platform-tools comes first: its stable version is under this one.
refuses "needs your acceptance of the Android Software Development Kit License Agreement" -v "$volume:/data" "$image" serve
found=$(docker run --rm -v "$volume:/data" "$image" \
  find /data \( -name '*.zip*' -o -name '*.tar.gz*' -o -name platform-tools -o -name system-images -o -name licenses \))
[ -z "$found" ] || fail "without the license the start left $found"
echo "::endgroup::"

# wait_up <seconds>: until the server in the box answers.
wait_up() {
  local end=$((SECONDS + $1))
  until inside 10 simee call identity >/dev/null 2>&1; do
    [ "$(docker inspect -f '{{.State.Running}}' "$box")" = true ] || fail "the container ended before its server answered"
    [ "$SECONDS" -lt "$end" ] || fail "no answer from simee serve in $1 s"
    sleep 1
  done
}
# boot <log>: boots the AVD, and checks it from inside the container.
boot() {
  local start booted='' pid
  start=$(date +%s%3N)
  inside 400 simee boot ci || fail "simee boot failed"
  for _ in $(seq 1 60); do
    booted=$(inside 10 adb -s emulator-5554 shell getprop sys.boot_completed 2>/dev/null | tr -d '\r') || true
    [ "$booted" != 1 ] || break
    sleep 1
  done
  [ "$booted" = 1 ] || fail "adb never read sys.boot_completed=1 in the container"
  echo "$(($(date +%s%3N) - start)) ms from simee boot to sys.boot_completed" | tee "$out/$1"
  inside 10 adb devices | tee "$out/adb-devices.txt"
  grep -qE '^emulator-5554[[:space:]]+device$' "$out/adb-devices.txt" || fail "adb devices doesn't list emulator-5554"
  pid=$(inside 10 pgrep -o -x emu) || fail "no emu runs in the container"
  grep -q '^anon_inode:kvm-vcpu' <<<"$(inside 10 find "/proc/$pid/fd" -type l -printf '%l\n')" || fail "emu holds no KVM vCPU"
  if inside 10 grep -F "running SwiftShader" "$avd/simee/emu.log"; then fail "lavapipe lacks a library in the image"; fi
}
# stop: `docker stop`, which has to end the server and the device without the SIGKILL.
stop() {
  local code
  docker stop -t 60 "$box" >/dev/null
  code=$(docker inspect -f '{{.State.ExitCode}}' "$box")
  [ "$code" = 143 ] || fail "docker stop ended the container with $code, not 143 (137: killed after 60 s)"
}

echo "::group::First start: download, create, boot"
docker run -d --name "$box" --device /dev/kvm --group-add "$(stat -c %g /dev/kvm)" \
  --cap-drop ALL --security-opt no-new-privileges \
  -v "$volume:/data" -e SIMEE_ACCEPT_ANDROID_SDK_LICENSE "$image"
wait_up 900
docker logs "$box" 2>&1 | tail -20
inside 60 simee create ci --platform android --system-image 36
boot first-boot.txt
echo "::endgroup::"

echo "::group::Video: a recording and a stream (#3657)"
"$(dirname "$0")/oci-video.sh" "$box" ci "$out" || fail "the device's screen can't be recorded or streamed"
stop
echo "::endgroup::"

echo "::group::Second start, on the same volume"
# With the record a killed container leaves of its device, naming a PID that is alive in the next one (1 always is).
docker run --rm -v "$volume:/data" "$image" sh -c 'cd /data/Library/Caches/TemporaryItems/avd/running &&
  printf "%s\n" port.serial=5554 port.adb=5555 avd.name=ci avd.dir=/data/avd/ci.avd emulator=simee >pid_1.ini'
since=$(date -u +%Y-%m-%dT%H:%M:%SZ)
docker start "$box" >/dev/null
wait_up 60
if docker logs --since "$since" "$box" 2>&1 | grep '^installing'; then fail "the second start downloaded again"; fi
boot second-boot.txt
stop
echo "::endgroup::"

# A container policy under which simee's own CPU can't make code, and no KVM. The volume has the AVD.
echo "::group::Nothing to run a guest"
echo '{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["memfd_create"],"action":"SCMP_ACT_ERRNO","errnoRet":1}]}' >"$out/no-code.json"
for command in serve "simee boot ci"; do
  # shellcheck disable=SC2086 # the command's words
  refuses "run code from a memory file" --security-opt "seccomp=$out/no-code.json" -v "$volume:/data" "$image" $command
done
echo "::endgroup::"

echo "::group::MCP over HTTP"
refuses "is not a loopback address" -e SIMEE_PROVISION_API=none "$image" mcp --http 0.0.0.0:8377
refuses "--no-auth" -e SIMEE_PROVISION_API=none "$image" mcp --http 0.0.0.0:8377 --insecure-remote --no-auth
docker run -d --name "$box-mcp" -p 127.0.0.1:8377:8377 -e SIMEE_PROVISION_API=none \
  "$image" mcp --http 0.0.0.0:8377 --tls-self-signed >/dev/null
for _ in $(seq 1 60); do
  if grep -q 'listening on' <<<"$(docker logs "$box-mcp" 2>&1)"; then break; fi
  sleep 0.5
done
docker logs "$box-mcp"
docker exec "$box-mcp" cat /data/state/mcp-tls-cert.pem >"$out/mcp-tls-cert.pem"
# status [curl arguments]: the HTTP status of an `initialize`.
status() {
  curl -sS -m 20 -o /dev/null -w '%{http_code}' --cacert "$out/mcp-tls-cert.pem" "$@" \
    -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
    -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"ci","version":"0"}}}' \
    https://localhost:8377/mcp
}
code=$(status) || fail "curl could not ask the server"
[ "$code" = 401 ] || fail "a client with no token got $code, not 401"
code=$(status -H "Authorization: Bearer $(docker exec "$box-mcp" cat /data/state/mcp-token)") || fail "curl could not ask the server"
[ "$code" = 200 ] || fail "a client with the token got $code, not 200"
echo "::endgroup::"
echo "the image boots API 36 on KVM: $(cat "$out/first-boot.txt"); again: $(cat "$out/second-boot.txt")"
