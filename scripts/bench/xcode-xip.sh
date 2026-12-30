#!/usr/bin/env bash
# Expanding an Xcode .xip (#3662): simee's own reader, `xip --expand` and xcodes' unxip, on one file.
#
#   scripts/bench/xcode-xip.sh <path to .xip> [--arms "native stock xcodes"] [--work DIR]
#                              [--native BIN] [--xcodes BIN] [--xcode-version V] [--limit S]
#                              [--rounds N] [--quick] [--out DIR] [--no-quiet-gate]
#
# Each round runs every arm once, one at a time, and starts with the next arm. An arm gets an APFS
# clone of the .xip and an empty folder, both in this run's own folder; what it expanded is measured
# and deleted before the next one starts. The arms don't do the same work:
#   native  `pkgutil --check-signature`, then simee's reader (the example xip_expand of
#           simee-apple-tooling): the archive's checksums, then the expansion
#   stock   `/usr/bin/xip --expand`: the signature and the expansion, not to be told apart. It works
#           in a container of its own, wherever it is started, and moves the app here at its end
#   xcodes  `xcodes install V --path --directory --experimental-unxip --no-superuser --empty-trash`:
#           unxip, which checks neither signature nor checksums, a move on the same volume, then
#           deleting its clone of the .xip and checking the app with spctl and codesign
# Measures per arm:
#   signature and expansion, s   until a checked app is there: native and stock only, like for like
#   expansion alone, s           native: the reader without the checksums. xcodes: from its start until
#                                its app is in the folder (looked for every 0.1 s). None for stock
#   whole command, s             everything the arm runs, as listed above
#   app on disk, MB              allocated blocks (du), in 10^6 bytes: compressed files count as they lie
#   app entries                  files, folders and links; a warning when the arms differ
# Written data may still be in memory when a command ends; `sync` runs before each arm, untimed.
#
# Safety: the .xip named is only read (cloned). xcodes could ask for an Apple ID or a password, or
# trash the .xip, so it runs in a sandbox that writes to its folder alone, with no network and no
# Keychain, a home folder of its own, no terminal and an empty stdin: asking fails the arm, and
# the run goes on. No arm uses /Applications, xcode-select or sudo. The run's folder is deleted at
# the end, Ctrl-C included. A stopped `xip` would leave gigabytes in its container, so an
# interrupt waits for it to end (a minute or so).
#
# --work: where the run's folder is made, on the .xip's volume (default $TMPDIR). --native: a built
# xip_expand (default: built here, before the quiet gate). --xcodes: default the one on PATH, else
# Homebrew's; without one its arm is left out. --xcode-version: what xcodes calls the release
# (default: from the file's name). --limit: seconds an arm may take (1800). macOS on APFS only.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
xip=""
arms=""
workbase=${TMPDIR:-/tmp}
native=""
xcodes=""
version=""
limit=1800
# Stand-ins for Apple's two tools: scripts/bench/test-xcode-xip.sh.
stock_xip=${XCODE_XIP_STOCK:-/usr/bin/xip}
pkgutil=${XCODE_XIP_PKGUTIL:-/usr/sbin/pkgutil}
while [ $# -gt 0 ]; do
  case $1 in
    --arms | --work | --native | --xcodes | --xcode-version | --limit)
      [ $# -ge 2 ] || bench_die "$1 needs a value"
      case $1 in
        --arms) arms=$2 ;;
        --work) workbase=$2 ;;
        --native) native=$2 ;;
        --xcodes) xcodes=$2 ;;
        --xcode-version) version=$2 ;;
        *) limit=$2 ;;
      esac
      shift 2
      ;;
    -*)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
    *)
      [ -z "$xip" ] || bench_die "one .xip at a time, not also $1"
      xip=$1
      shift
      ;;
  esac
done
[ "$(uname -s)" = Darwin ] || bench_skip "xip and xcodes are macOS tools"
[ -n "$xip" ] || bench_die "which .xip? (--help)"
[ -f "$xip" ] || bench_die "$xip isn't a file"
[ "$(head -c 4 "$xip")" = 'xar!' ] || bench_die "$xip isn't a .xip"
xip=$(cd "$(dirname "$xip")" && pwd -P)/$(basename "$xip")
case $limit in '' | *[!0-9]*) bench_die "--limit $limit: whole seconds" ;; *) ;; esac
[ -d "$workbase" ] || bench_die "no folder $workbase"
workbase=$(cd "$workbase" && pwd -P)
case $workbase in *[\"\\]*) bench_die "--work $workbase: a quote or a backslash in the path" ;; *) ;; esac
[ "$(stat -f %d "$xip")" = "$(stat -f %d "$workbase")" ] ||
  bench_die "$workbase isn't on the .xip's volume, so the .xip can't be cloned there: --work names a folder that is"
xip_bytes=$(stat -f %z "$xip")
# Uncompressed, an Xcode takes about 5 times its .xip; twice that leaves the host room.
free_bytes=$(($(df -k "$workbase" | awk 'NR == 2 { print $4 }') * 1024))
[ "$free_bytes" -ge $((xip_bytes * 10)) ] || bench_die "$workbase has $((free_bytes / 1000000000)) GB free; this needs $((xip_bytes / 100000000))"

[ -n "$xcodes" ] || xcodes=$(command -v xcodes || echo /opt/homebrew/bin/xcodes)
if [ -z "$arms" ]; then
  arms="native stock xcodes"
  [ -x "$xcodes" ] || {
    arms="native stock"
    bench_log "no xcodes at $xcodes: its arm is left out"
  }
fi
read -ra order <<<"$arms"
[ ${#order[@]} -gt 0 ] || bench_die "--arms names none"
for arm in "${order[@]}"; do
  case $arm in
    native | stock) ;;
    xcodes)
      [ -x "$xcodes" ] || bench_die "no xcodes at $xcodes"
      [ -n "$version" ] || version=$(basename "$xip" | sed -nE 's/^Xcode[_-]([0-9]+(\.[0-9]+)*).*/\1/p')
      [ -n "$version" ] || bench_die "the file's name has no version: --xcode-version names what xcodes should call it"
      ;;
    *) bench_die "--arms names native, stock and xcodes, not '$arm'" ;;
  esac
done
if [ -z "$native" ] && [[ " $arms " = *" native "* ]]; then
  bench_log "building the xip_expand example"
  (cd "$BENCH_REPO" && cargo build -q --release -p simee-apple-tooling --example xip_expand) || bench_die "cargo build --example xip_expand failed"
  native="${CARGO_TARGET_DIR:-$BENCH_REPO/target}/release/examples/xip_expand"
fi
[ -z "$native" ] || [ -x "$native" ] || bench_die "no program at $native"

bench_start xcode-xip
trap 'exit 129' HUP
xip_run=$(mktemp -d "$workbase/simee-xcode-xip.XXXXXX") || bench_die "no folder in $workbase"
bench_on_exit remove_run
bench_on_exit arm_stop

# remove DIR: a folder this run made. An archive may have made folders in it read-only.
remove() {
  case $1 in "$xip_run" | "$xip_run"/*) ;; *) bench_die "not this run's folder: $1" ;; esac
  [ -d "$1" ] || return 0
  rm -rf "$1" 2>/dev/null
  [ -d "$1" ] || return 0
  find "$1" -type d ! -perm -700 -exec chmod u+rwx {} + 2>/dev/null
  rm -rf "$1" || echo "could not delete $1" >&2
}
remove_run() { remove "$xip_run"; }

ARM_PID=""
ARM_TOOL=""
arm_kill() { kill "-$1" -- "-$ARM_PID" 2>/dev/null || kill "-$1" "$ARM_PID" 2>/dev/null; }
# The arm's process group ends, but for `xip`, which is given the time to finish and clean up.
arm_stop() {
  local i
  [ -n "$ARM_PID" ] || return 0
  trap '' INT TERM HUP
  if [ "$ARM_TOOL" = stock ]; then
    bench_log "waiting for xip to end: stopped, it would leave its files in a container of its own"
    for ((i = 0; i < limit * 10; i++)); do
      kill -0 "$ARM_PID" 2>/dev/null || break
      sleep 0.1
    done
  fi
  arm_end
}
arm_end() {
  local i
  if kill -0 "$ARM_PID" 2>/dev/null; then
    [ "$ARM_TOOL" != stock ] ||
      echo "xip was stopped: what it had expanded is left in ~/Library/Group Containers/group.com.apple.xip.PKSignedContainer" >&2
    arm_kill TERM
    for ((i = 0; i < 100; i++)); do
      kill -0 "$ARM_PID" 2>/dev/null || break
      sleep 0.1
    done
  fi
  # Whatever of its group is left, after an ordinary end too.
  kill -KILL -- "-$ARM_PID" 2>/dev/null
  wait "$ARM_PID" 2>/dev/null
  ARM_PID=""
}

# arm_run TOOL LOG DIR CMD...: runs CMD in DIR with no terminal and an empty stdin, in a process group
# of its own, for at most --limit s. Sets ARM_S, and APP_S when `$app_glob` named something
# before the end. CMD's exit status, or 124 at the limit.
arm_run() {
  local log=$2 dir=$3 t0 rc
  ARM_TOOL=$1
  shift 3
  APP_S=""
  t0=$(now)
  # Signals back to normal: a shell's background job starts with SIGINT ignored.
  python3 -I -c 'import os, signal, sys
os.setsid()
for s in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
    signal.signal(s, signal.SIG_DFL)
os.chdir(sys.argv[1])
os.execv(sys.argv[2], sys.argv[2:])' "$dir" "$@" </dev/null >"$log" 2>&1 &
  ARM_PID=$!
  local end=$((SECONDS + limit))
  while kill -0 "$ARM_PID" 2>/dev/null; do
    if [ -z "$APP_S" ] && [ -n "$app_glob" ] && compgen -G "$app_glob" >/dev/null; then APP_S=$(since "$t0"); fi
    if [ "$SECONDS" -ge "$end" ]; then
      echo "stopped after $limit s" >>"$log"
      arm_end
      return 124
    fi
    sleep 0.1
  done
  wait "$ARM_PID"
  rc=$?
  ARM_S=$(since "$t0")
  if [ -z "$APP_S" ] && [ -n "$app_glob" ] && compgen -G "$app_glob" >/dev/null; then APP_S=$ARM_S; fi
  arm_end
  return $rc
}

checked="signature and expansion, s"
alone="expansion alone, s"
whole="whole command, s"
entries=""

# fail ARM LOG: the arm's measures of this round have no number.
fail() {
  bench_log "$1 failed in round $BENCH_ROUND; the end of what it printed:"
  tail -8 "$2" >&2
  bench_sample "$1" "$whole" failed
}

# measure ARM OUT: the size of the one app in OUT.
measure() {
  local apps=("$2"/*.app) n
  [ ${#apps[@]} = 1 ] && [ -d "${apps[0]}" ] || return 1
  bench_sample "$1" "app on disk, MB" "$(du -sk "${apps[0]}" | awk '{ printf "%.0f\n", $1 * 1024 / 1e6 }')"
  n=$(find "${apps[0]}" | wc -l | tr -d ' ')
  bench_sample "$1" "app entries" "$n"
  [ -n "$entries" ] || entries=$n
  [ "$entries" = "$n" ] || bench_log "WARNING: $1 expanded $n entries, the first arm $entries: not the same app"
}

# one ARM IN OUT LOG: runs the arm and samples its times.
one() {
  local arm=$1 in=$2 out=$3 log=$4 signed home
  app_glob=""
  case $arm in
    native)
      arm_run native "$log" "$in" "$pkgutil" --check-signature "$in/$name" || return 1
      signed=$ARM_S
      # The reader makes its folder itself.
      rmdir "$out" && arm_run native "$log" "$in" "$native" "$in/$name" "$out" || return 1
      ARM_S=$(awk -v a="$signed" -v b="$ARM_S" 'BEGIN { printf "%.2f\n", a + b }')
      bench_sample native "$checked" "$ARM_S"
      bench_sample native "$alone" "$(sed -n 's/.*expanded_s=\([0-9.]*\).*/\1/p' "$log")"
      ;;
    stock)
      arm_run stock "$log" "$out" "$stock_xip" --expand "$in/$name" || return 1
      bench_sample stock "$checked" "$ARM_S"
      ;;
    xcodes)
      home="$in/home"
      mkdir -p "$home/Library/Application Support" "$home/Library/Caches" "$in/tmp"
      cat >"$in/sandbox.sb" <<S
(version 1)
(allow default)
(deny network-outbound (remote ip))
(deny mach-lookup (global-name "com.apple.SecurityServer"))
(deny file-write*)
(allow file-write* (subpath "$xip_run") (subpath "/dev"))
S
      app_glob="$out/Xcode-*.app"
      arm_run xcodes "$log" "$in" /usr/bin/env -u XCODES_USERNAME -u XCODES_PASSWORD -u FASTLANE_SESSION -u FASTLANE_USER \
        HOME="$home" CFFIXED_USER_HOME="$home" TMPDIR="$in/tmp" /usr/bin/sandbox-exec -f "$in/sandbox.sb" \
        "$xcodes" install "$version" --path "$in/$name" --directory "$out" \
        --experimental-unxip --no-superuser --empty-trash --no-color || return 1
      [ -n "$APP_S" ] || return 1
      bench_sample xcodes "$alone" "$APP_S"
      ;;
    *) return 1 ;;
  esac
  bench_sample "$arm" "$whole" "$ARM_S"
}

name=$(basename "$xip")
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  for ((k = 0; k < ${#order[@]}; k++)); do
    arm=${order[$(((BENCH_ROUND - 1 + k) % ${#order[@]}))]}
    dir="$xip_run/$BENCH_ROUND-$arm"
    log="$BENCH_WORK/$BENCH_ROUND-$arm.log"
    mkdir -p "$dir/in" "$dir/out" || bench_die "could not make $dir"
    cp -c "$xip" "$dir/in/$name" || bench_die "could not clone $xip into $dir"
    sync
    if one "$arm" "$dir/in" "$dir/out" "$log"; then
      measure "$arm" "$dir/out" || fail "$arm" "$log"
    else
      fail "$arm" "$log"
    fi
    remove "$dir"
  done
done
labels=${order[*]}
bench_finish "${labels// /,}" "$name, $xip_bytes bytes, a clone per arm. native: pkgutil's signature check, the archive's checksums, the expansion. stock: xip checks the signature and expands, in its own container, then moves. xcodes: unxip with neither check, a move, then (whole command only) deleting the .xip and spctl and codesign on the app; in a sandbox. Compare \"$checked\" between native and stock and \"$alone\" between native and xcodes; \"$whole\" is different work in each."
