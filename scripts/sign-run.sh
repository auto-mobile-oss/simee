#!/bin/sh
# cargo runner: ad-hoc sign the binary with the hypervisor entitlement, then exec it.
#
# Signing happens only when the binary is new to this script or changed since it last signed it
# (a stamp per binary path records the file's inode, size and mtime as signed), not on every run:
# `codesign --force` costs far more than the stat that tells it's already done, and cargo runs
# this for every test binary. Concurrent launches of one binary take a lock (mkdir is atomic) so
# one signs while the others wait, never exec a binary that's being rewritten, and then find the
# stamp fresh and skip signing.
#
# nextest runs this once per test, thousands of times a run, so the already-signed path starts
# one process (`stat`) and does the rest with the shell's built-ins: everything else here (the
# stamp directory, the entitlements' path, the lock) is the signing path's.
set -e
bin="$1"
shift
# macOS's sh is bash, which sets UID; a shell that doesn't asks `id`.
# shellcheck disable=SC3028
stamps="${SIGN_RUN_STAMPS:-${TMPDIR:-/tmp}/sign-run-stamps-${UID:-$(id -u)}}"
# The stamp is named for the binary's path, `/` written as `%`; a path too long for a file name
# is named by its checksum.
key=
rest="$bin"
while :; do
  case "$rest" in
    */*)
      key="$key${rest%%/*}%"
      rest="${rest#*/}"
      ;;
    *)
      key="$key$rest"
      break
      ;;
  esac
done
[ "${#key}" -le 200 ] || key="$(printf %s "$bin" | cksum | cut -d' ' -f1)"
stamp="$stamps/$key"
lock="$stamp.lock"

# What the binary looks like now; the stamp holds what it looked like when signed.
state() { stat -f '%i %z %Fm' "$bin" 2>/dev/null || echo missing; }
fresh() {
  signed=
  { IFS= read -r signed <"$stamp"; } 2>/dev/null || return 1
  now="$(stat -f '%i %z %Fm' "$bin" 2>/dev/null)" || now=missing
  [ "$signed" = "$now" ]
}

if ! fresh; then
  here="$(cd "$(dirname "$0")" && pwd)"
  ent="$here/hypervisor.entitlements"
  mkdir -p "$stamps"
  held=
  tries=0
  while :; do
    if mkdir "$lock" 2>/dev/null; then
      held=1
      trap 'rmdir "$lock" 2>/dev/null' EXIT INT TERM
      break
    fi
    fresh && break # another launch signed it while we waited
    tries=$((tries + 1))
    if [ "$tries" -gt 400 ]; then # ~20 s: a signer that died holding the lock
      rmdir "$lock" 2>/dev/null || true
      tries=0
    fi
    sleep 0.05
  done
  if [ -n "$held" ]; then
    status=0
    if ! fresh; then
      # Its stderr stays: a launch whose emu never starts has only this to say why.
      if [ ! -f "$bin" ]; then
        echo "sign-run.sh: $bin does not exist (set SIMEE_EMU to an emu binary, or build it: cargo build --release -p simee-emu)" >&2
        status=127
      else
        codesign --sign - --force --entitlements "$ent" "$bin" || status=$?
      fi
      if [ "$status" -eq 0 ]; then
        state >"$stamp.$$"
        mv -f "$stamp.$$" "$stamp"
      fi
    fi
    rmdir "$lock" 2>/dev/null || true
    trap - EXIT INT TERM
    [ "$status" -eq 0 ] || exit "$status"
  fi
fi
# An `emu` runs from `<dir>/emulator/emu`, a hard link made after signing (codesign replaces the
# file): a stock emulator run with -grpc keeps only the running-instance advertisements of
# processes whose executable path contains `emulator` (#984). A symlink wouldn't do: the kernel
# runs its target's path. Where the link can't be made, emu runs as is.
case "$bin" in
  *emulator*) ;;
  */emu)
    staged="${bin%/emu}/emulator/emu"
    # shellcheck disable=SC3013 # -ef: bash (macOS's sh) and dash both have it
    if [ ! "$staged" -ef "$bin" ]; then
      { mkdir -p "${bin%/emu}/emulator" && ln -f "$bin" "$staged.$$" && mv -f "$staged.$$" "$staged"; } 2>/dev/null || {
        rm -f "$staged.$$"
        staged=
      }
    fi
    [ -z "$staged" ] || bin="$staged"
    ;;
  *) ;;
esac
exec "$bin" "$@"
