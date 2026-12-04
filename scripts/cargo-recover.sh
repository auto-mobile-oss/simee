#!/usr/bin/env bash
# Narrow recovery from a corrupted cargo target dir (#1770). Runs a command; if it fails with a
# known corruption signature, removes only what that signature names and retries once.
#
#   scripts/cargo-recover.sh [options] -- cargo build -p foo     # run, recover, retry once
#   scripts/cargo-recover.sh [options] --from-log build.log      # recover from a saved log, no run
#   scripts/cargo-recover.sh --classify build.log                # print what the log matches
#
# Options:
#   --target-dir DIR   the target dir (default: $CARGO_TARGET_DIR, else ./target)
#   --dry-run          print the `recovered:` lines but delete nothing
#   --clean-all        also remove the whole target dir when a corruption signature matched
#                      (never done without this flag)
#
# Signatures and actions (docs/development.md "Recovering a corrupted target dir"):
#   E0460, E0786, "invalid metadata"  -> delete the named crate's deps/ and .fingerprint/ files
#   E0463 for a crate in Cargo.lock   -> the same (a crate not in the lock file is a real error)
#   incremental ICE                   -> delete incremental/<crate>-* (all incremental/ if unnamed)
#   rustdoc "invalid template"        -> delete the doc/ dirs
#   "No space left on device"         -> delete every incremental/ dir
# Anything else (an ordinary compile error, a lock wait) is not recovered and not retried.
# Each action prints `recovered: <signature> -> <action>`. The command is retried at most once;
# if the retry fails too, the exit status is the first run's.
# shellcheck disable=SC2016 # the backticks in the sed patterns match rustc's quoting; nothing to expand
set -uo pipefail

target=${CARGO_TARGET_DIR:-target}
dry=0
clean_all=0
mode=run
log=

while [[ $# -gt 0 ]]; do
  case $1 in
    --target-dir)
      [[ $# -ge 2 ]] || {
        echo "cargo-recover: --target-dir needs a value" >&2
        exit 2
      }
      target=$2
      shift 2
      ;;
    --dry-run)
      dry=1
      shift
      ;;
    --clean-all)
      clean_all=1
      shift
      ;;
    --from-log | --classify)
      [[ $# -ge 2 ]] || {
        echo "cargo-recover: $1 needs a log file" >&2
        exit 2
      }
      mode=${1#--}
      log=$2
      shift 2
      ;;
    --)
      shift
      break
      ;;
    *)
      echo "usage: scripts/cargo-recover.sh [--target-dir DIR] [--dry-run] [--clean-all] (-- <command>... | --from-log FILE | --classify FILE)" >&2
      exit 2
      ;;
  esac
done

if [[ $mode == run && $# -eq 0 ]]; then
  echo "cargo-recover: no command given (after --)" >&2
  exit 2
fi
case $target in
  '' | / | . | ..)
    echo "cargo-recover: refusing target dir '$target'" >&2
    exit 2
    ;;
  *) ;;
esac

# classify FILE: one line per match, `signature|kind|crate` (crate empty when the log names none).
# kind: crate (a crate's artifacts), incremental, doc, disk.
classify() {
  local f=$1 c
  # E0460 names the crate that changed and the one that depends on it: both are stale.
  while read -r c; do
    [[ -n $c ]] && echo "E0460|crate|$c"
  done < <(sed -nE 's/.*found possibly newer version of crate `([A-Za-z0-9_-]+)`( which `([A-Za-z0-9_-]+)` depends on)?.*/\1\n\3/p' "$f" | sort -u)
  while read -r c; do
    [[ -n $c ]] && echo "E0786|crate|$c"
  done < <(sed -nE 's/.*found invalid metadata files for crate `([A-Za-z0-9_-]+)`.*/\1/p' "$f" | sort -u)
  while read -r c; do
    [[ -n $c ]] && grep -qE "^name = \"${c//_/[-_]}\"\$" Cargo.lock 2>/dev/null && echo "E0463|crate|$c"
  done < <(sed -nE 's/.*E0463.*can.t find crate for `([A-Za-z0-9_-]+)`.*/\1/p' "$f" | sort -u)
  if grep -qE 'rustc_incremental|decoding dep graph|failed to write bytecode|failed to (load|read) dep.?graph' "$f"; then
    local named
    named=$(sed -nE 's/.*could not compile `([A-Za-z0-9_-]+)`.*/\1/p' "$f" | sort -u)
    if [[ -n $named ]]; then
      while read -r c; do echo "incremental ICE|incremental|$c"; done <<<"$named"
    else
      echo "incremental ICE|incremental|"
    fi
  fi
  grep -qE 'invalid template' "$f" && echo "rustdoc invalid template|doc|"
  grep -qE 'No space left on device' "$f" && echo "no space left on device|disk|"
  return 0
}

# crate_files NAME: paths under the target dir that belong to one crate (hyphen and underscore spellings).
crate_files() {
  local n=$1 alt
  alt=${n//-/_}
  local u
  for u in "$n" "$alt"; do
    compgen -G "$target/*/deps/lib$u-*" || true
    compgen -G "$target/*/*/deps/lib$u-*" || true
    compgen -G "$target/*/deps/$u-*" || true
    compgen -G "$target/*/*/deps/$u-*" || true
    compgen -G "$target/*/.fingerprint/$u-*" || true
    compgen -G "$target/*/*/.fingerprint/$u-*" || true
  done | sort -u
}

remove() { # path...: delete under the target dir only
  local p
  for p in "$@"; do
    case $p in
      "$target"/*) [[ $dry == 1 ]] || rm -rf -- "$p" ;;
      *) echo "cargo-recover: refusing to remove outside the target dir: $p" >&2 ;;
    esac
  done
}

# collect: read lines from stdin into `paths` (bash 3.2 on macOS has no mapfile).
collect() {
  local p
  paths=()
  while IFS= read -r p; do
    [[ -n $p ]] && paths+=("$p")
  done
  return 0
}

# recover FILE: apply the actions for what the log matches; returns 0 when something was recovered.
recover() {
  local f=$1 did=1 sig kind crate paths action
  while IFS='|' read -r sig kind crate; do
    [[ -n $sig ]] || continue
    case $kind in
      crate)
        collect < <(crate_files "$crate")
        remove ${paths[@]+"${paths[@]}"}
        action="delete $crate's artifacts in $target (${#paths[@]} paths)"
        ;;
      incremental)
        if [[ -n $crate ]]; then
          collect < <({
            compgen -G "$target/*/incremental/${crate//-/_}-*" || true
            compgen -G "$target/*/*/incremental/${crate//-/_}-*" || true
          } | sort -u)
          action="delete incremental/$crate-* (${#paths[@]} dirs)"
        else
          collect < <({
            compgen -G "$target/*/incremental" || true
            compgen -G "$target/*/*/incremental" || true
          } | sort -u)
          action="delete every incremental/ dir (${#paths[@]} dirs)"
        fi
        remove ${paths[@]+"${paths[@]}"}
        ;;
      doc)
        collect < <({
          compgen -G "$target/doc" || true
          compgen -G "$target/*/doc" || true
        } | sort -u)
        remove ${paths[@]+"${paths[@]}"}
        action="delete the doc/ dirs (${#paths[@]} dirs)"
        ;;
      disk)
        collect < <({
          compgen -G "$target/*/incremental" || true
          compgen -G "$target/*/*/incremental" || true
        } | sort -u)
        remove ${paths[@]+"${paths[@]}"}
        action="delete every incremental/ dir (${#paths[@]} dirs); free more disk if it fails again"
        ;;
      *) continue ;;
    esac
    echo "recovered: $sig -> $action"
    did=0
  done < <(classify "$f")
  if [[ $clean_all == 1 ]] && grep -qE 'E0460|E0786|E0463|rustc_incremental|invalid template' "$f"; then
    [[ $dry == 1 ]] || rm -rf -- "$target"
    echo "recovered: corruption -> delete $target (--clean-all)"
    did=0
  fi
  return $did
}

case $mode in
  classify)
    classify "$log"
    exit 0
    ;;
  from-log)
    recover "$log"
    exit $?
    ;;
  *) ;;
esac

tmp=$(mktemp "${TMPDIR:-/tmp}/cargo-recover.XXXXXX")
trap 'rm -f "$tmp"' EXIT
# stdout passes through; stderr is shown and kept for matching.
rcf=$tmp.rc
trap 'rm -f "$tmp" "$rcf"' EXIT
{
  "$@" 2>&1 1>&3 3>&- | tee "$tmp" >&2
  echo "${PIPESTATUS[0]}" >"$rcf"
} 3>&1
rc=$(cat "$rcf")
[[ $rc == 0 ]] && exit 0
recover "$tmp" >&2 || exit "$rc"
"$@"
retry=$?
[[ $retry == 0 ]] && exit 0
echo "cargo-recover: the retry failed too (exit $retry); exiting with the first run's status $rc" >&2
exit "$rc"
