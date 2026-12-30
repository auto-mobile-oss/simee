#!/usr/bin/env bash
# Proves a release binary of the desktop has none of the DevTools host (#3862).
#
#   scripts/check-devtools-absent.sh BINARY...   # scan binaries you built
#   scripts/check-devtools-absent.sh --build     # build the release desktop (no features), then scan it
#   scripts/check-devtools-absent.sh --present BINARY   # the other way round: a `--features devtools`
#                                                       # build must have it (proves the scan can find it)
#
# The host (desktop/src/devtools.rs and sim-core's devtools) is built only with the `devtools`
# Cargo feature, which release builds leave off. Its strings are the proof: the name of the
# publisher thread, the Console's command help, the host's tab and button labels. (The `devtools`
# API method and its error are in every build: the desktop links `sim-api`.) A binary that
# carries any of them has the host in it. Exit 0: none found. Exit 1: found, each named.
set -euo pipefail

# What only the host has. Keep one string from the desktop's module and one from sim-core's, so a
# host that links in without its marker still shows.
needles=(
  "simee-devtools-host-present-marker"
  "hide what is shown now (the ring keeps it)"
  "Make DevTools smaller"
)

mode=absent
bins=()
build=0
for a in "$@"; do
  case $a in
    --build) build=1 ;;
    --present) mode=present ;;
    -h | --help)
      sed -n '2,13p' "$0"
      exit 0
      ;;
    *) bins+=("$a") ;;
  esac
done

if [[ $build == 1 ]]; then
  root=$(cd "$(dirname "$0")/.." && pwd)
  (cd "$root/desktop" && cargo build --release --locked)
  bins+=("${CARGO_TARGET_DIR:-$root/desktop/target}/release/simee-desktop")
fi

if [[ ${#bins[@]} -eq 0 ]]; then
  echo "usage: scripts/check-devtools-absent.sh [--present] BINARY... | --build" >&2
  exit 2
fi

status=0
for bin in "${bins[@]}"; do
  [[ -f $bin ]] || {
    echo "check-devtools-absent: $bin: no such file" >&2
    exit 2
  }
  found=()
  for needle in "${needles[@]}"; do
    # grep -a reads the binary as text; -F takes the string as it is. LC_ALL=C: in a UTF-8 locale
    # macOS's grep misses a string that follows a byte of 0x80 or more (#4027).
    if LC_ALL=C grep -aqF -- "$needle" "$bin"; then
      found+=("$needle")
    fi
  done
  if [[ $mode == absent ]]; then
    if [[ ${#found[@]} -gt 0 ]]; then
      echo "check-devtools-absent: $bin contains the DevTools host (found: ${found[*]})." >&2
      echo "  Release builds leave the \`devtools\` feature off: build without --features devtools," >&2
      echo "  and keep the host's code behind \`cfg(feature = \"devtools\")\` (desktop/src/devtools.rs)." >&2
      status=1
    else
      echo "check-devtools-absent: $bin has none of the DevTools host"
    fi
  elif [[ ${#found[@]} -eq 0 ]]; then
    echo "check-devtools-absent: $bin was built with the host but none of its strings were found: the scan can't tell" >&2
    status=1
  else
    echo "check-devtools-absent: $bin has the DevTools host (${#found[@]} of ${#needles[@]} strings)"
  fi
done
exit "$status"
