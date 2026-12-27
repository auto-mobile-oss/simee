#!/usr/bin/env bash
# The container image's entrypoint (#4245, docs/install.md "Linux: a container image"):
#
#   entrypoint.sh serve|mcp [args]   installs what the SDK volume lacks, then runs `simee serve|mcp [args]`
#   entrypoint.sh <command> [args]   runs that command
#
# It starts with what runs the guests (`emu -accel-check`): KVM, or simee's own CPU. Where neither can, it stops
# with emu's reasons, before `emu -provision` would fetch a QEMU instead: this image goes without one.
#
# SIMEE_PROVISION_API (36) and SIMEE_PROVISION_TAG (google_apis) name the system image `emu -provision`
# installs with platform-tools and the renderer; what is there already isn't downloaded again.
# SIMEE_PROVISION_API=none installs nothing. SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 accepts Google's license,
# without which the first start stops and names it. How a client connects, and with what token, is simee's
# own rule: nothing here adds a flag.
#
# On SIGTERM the server stops first, then the devices, each in order: `docker stop` waits 10 s by default,
# so give it longer.
set -euo pipefail

case $1 in
  serve | mcp) ;;
  *) exec "$@" ;;
esac

if ! { [ -r /dev/kvm ] && [ -w /dev/kvm ]; }; then
  # shellcheck disable=SC2016 # the reader's shell expands it
  echo 'simee: /dev/kvm is missing or not open to this user, so devices run on simee'"'"'s own CPU, which is much slower. Run the container with: --device /dev/kvm --group-add $(stat -c %g /dev/kvm)' >&2
fi

# No device runs yet in this container. A record that a killed one left on the volume names a PID, which another
# process can have here, and its device would count as running.
rm -f /data/Library/Caches/TemporaryItems/avd/running/pid_*.ini

# To stderr, as all of this: stdout is the protocol in `simee mcp`.
if ! emu -accel-check >&2; then
  echo 'simee: nothing in this container can run an Android guest, for the reasons above. The image has no QEMU and does not fetch one: give the container /dev/kvm, or lift what stops simee'"'"'s own CPU.' >&2
  exit 1
fi

if [ "${SIMEE_PROVISION_API:=36}" != none ]; then
  emu -provision "$SIMEE_PROVISION_API" -tag "${SIMEE_PROVISION_TAG:-google_apis}" -abi x86_64 >&2
fi

# `<&0`: a shell gives a background command no stdin otherwise, and `simee mcp` reads it.
simee "$@" <&0 &
server=$!
trap 'kill -TERM "$server" 2>/dev/null || true' TERM INT
while :; do
  rc=0
  wait "$server" || rc=$?
  # A signal ends the wait early: go on until the server has ended.
  kill -0 "$server" 2>/dev/null || break
done

# The devices outlive the server. By name is safe here: this process namespace is the container's own.
if pkill -TERM -x emu; then
  for _ in $(seq 1 250); do
    pgrep -x emu >/dev/null || break
    sleep 0.2
  done
fi
exit "$rc"
