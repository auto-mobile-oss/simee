#!/usr/bin/env bash
# Checks device pools on real devices (#2466): a pool of N devices per platform is created, warmed,
# loses members, serves a session, is reaped, drained and deleted.
#
#   scripts/pool-check.sh [android|ios]...     # both by default, one after the other
#
# Knobs: N (devices per platform, default 4), TIMEOUT (s for each state to be reached, default 900),
# SIMEE (the binary, default target/release/simee), BOOTS (devices of a platform booting at once, default no limit but
# the host's verdict: four new simulators at once took a 16-core Mac's load average past 900).
#
# The devices are new ones the pool makes (tagged `pool`), under a state directory of the run's own,
# so no pool, lease or ceiling of the host's is read or changed. An EXIT trap drains and deletes the
# pools; nothing else on the host is touched. The host's verdict still counts: on a busy host the
# pool holds, and the check waits, saying why, until TIMEOUT.
set -euo pipefail
cd "$(dirname "$0")/.."

simee=${SIMEE:-$PWD/target/release/simee}
n=${N:-4}
boots=${BOOTS:-0}
timeout=${TIMEOUT:-900}
die() {
  echo "pool-check: $1" >&2
  exit 2
}
[ "$n" -ge 2 ] || die "N must be at least 2"
platforms=("$@")
[ $# -gt 0 ] || platforms=(android ios)
for p in "${platforms[@]}"; do
  [ "$p" = android ] || [ "$p" = ios ] || die "usage: scripts/pool-check.sh [android|ios]..."
done
[ -x "$simee" ] || die "no $simee: build it (cargo build --release -p simee) or set SIMEE"

state=$(mktemp -d "${TMPDIR:-/tmp}/simee-pool-check.XXXXXX")
export SIMEE_STATE_DIR=$state SIMEE_IN_PROCESS=1
pool="" kept=0

call() { "$simee" call "$1" "$2"; }
# One value of the JSON on stdin: a Python expression over `v`; a list prints one item per line.
pick() {
  python3 -I -c '
import json, sys
v = json.load(sys.stdin)
r = eval(sys.argv[1])
print("\n".join(map(str, r)) if isinstance(r, list) else r)' "$1"
}
# The ids of the pool's members in state $1.
members() { call pools "{\"name\":\"$pool\"}" | pick "[m['id'] for m in v['pools'][0]['members'] if m['state'] == '$1']"; }
count() { members "$1" | grep -c . || true; }

finish() {
  if [ -n "$pool" ]; then
    call pool_drain "{\"name\":\"$pool\",\"confirm\":true}" >/dev/null || kept=1
    call pool_delete "{\"name\":\"$pool\",\"confirm\":true}" >/dev/null || kept=1
  fi
  if [ "$kept" = 0 ]; then rm -rf "$state"; else
    echo "pool-check: devices may be left; the pool's files are in $state" >&2
  fi
}
trap finish EXIT

# Runs passes until the pool has $1 idle members, printing what each pass did.
until_idle() {
  local want=$1 deadline=$((SECONDS + timeout)) pass
  while :; do
    pass=$(call pool_run "{\"name\":\"$pool\"}")
    pick '{k: x for k, x in v["passes"][0].items() if x and k not in ("pool", "actions")}' <<<"$pass"
    [ "$(count idle)" = "$want" ] && return 0
    if [ "$SECONDS" -ge "$deadline" ]; then
      echo "FAIL $pool: $(count idle) idle members after $timeout s, wanted $want" >&2
      return 1
    fi
    sleep 5
  done
}
# In the run's own state directory, so the host's ceiling stays as it is.
[ "$boots" = 0 ] || call farm_ceiling "{\"android_boots\":$boots,\"ios_boots\":$boots}" >/dev/null
step() { echo "== $pool: $1 ($SECONDS s)"; }
# Fails the check unless $2 is 0.
expect() { # description, result
  if [ "$2" = 0 ]; then echo "ok   $1"; else
    echo "FAIL $1" >&2
    exit 1
  fi
}
has() { grep -qxF "$1" <<<"$2" && echo 0 || echo 1; }
lacks() { grep -qxF "$1" <<<"$2" && echo 1 || echo 0; }

check() {
  local platform=$1 common ids gone off used
  pool=check-$platform
  common="\"name\":\"$pool\",\"requirements\":{\"platform\":\"$platform\",\"form_factor\":\"phone\"},\"max\":$n"

  step "warming $n devices"
  call pool_set "{$common,\"warm_min\":$n}" >/dev/null
  until_idle "$n"
  ids=$(members idle)

  step "one deleted and one shut down behind its back"
  gone=$(sed -n 1p <<<"$ids")
  off=$(sed -n 2p <<<"$ids")
  call shutdown "{\"device\":\"$gone\"}" >/dev/null
  call delete "{\"device\":\"$gone\"}" >/dev/null
  call shutdown "{\"device\":\"$off\"}" >/dev/null
  until_idle "$n"
  ids=$(members idle)
  expect "the deleted device is replaced" "$(lacks "$gone" "$ids")"
  expect "the stopped device is up again" "$(has "$off" "$ids")"

  step "a session's lease on one"
  used=$off
  call device_lease "{\"device\":\"$used\",\"action\":\"acquire\",\"owner\":\"session:check\",\"persist\":true,\"ttl_s\":3600}" >/dev/null
  until_idle $((n - 1))
  expect "it is assigned" "$(has "$used" "$(members assigned)")"
  call device_lease "{\"device\":\"$used\",\"action\":\"release\",\"owner\":\"session:check\"}" >/dev/null
  until_idle "$n"
  expect "it was erased and is warm again" "$(has "$used" "$(members idle)")"

  step "reaping to one"
  call pool_set "{$common,\"warm_min\":1,\"idle_ttl_s\":1}" >/dev/null
  sleep 2
  until_idle 1

  step "draining"
  call pool_drain "{\"name\":\"$pool\",\"confirm\":true}" | pick '{k: x for k, x in v.items() if x}'
  expect "no member is left" "$([ -z "$(call pools "{\"name\":\"$pool\"}" | pick "[m['id'] for m in v['pools'][0]['members']]")" ] && echo 0 || echo 1)"
  ids=$(call devices "{\"platform\":\"$platform\",\"brief\":true}" | pick "[d['name'] for d in v if d['name'].startswith('pool-$pool-')]")
  expect "no device of the pool is left on the host" "$([ -z "$ids" ] && echo 0 || echo 1)"
  call pool_delete "{\"name\":\"$pool\",\"confirm\":true}" >/dev/null
  pool=""
}

for p in "${platforms[@]}"; do check "$p"; done
echo "pool-check: ${platforms[*]} passed with $n devices each"
