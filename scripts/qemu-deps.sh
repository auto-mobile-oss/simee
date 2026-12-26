#!/usr/bin/env bash
# Check, in a second, that this host can build simee's QEMU from source (for EMU_X86_BOARD=qemu, #4388):
# the tools and development files scripts/qemu-build.sh and scripts/bench/soft-host.sh's
# --build-qemu need. Run it before anything slow; a missing one fails here, not twenty minutes in.
#
#   scripts/qemu-deps.sh [--for build|bench] [--apt]
#
#   --for build   (default) what scripts/qemu-build.sh needs, and the docs/install.md path with it
#   --for bench   what scripts/bench/soft-host.sh --build-qemu needs: its configure uses the system
#                 libfdt, and builds with flex and bison
#   --apt         print only the apt-get line for what is missing
#
# Exit codes: 0 all present, 1 something missing (names it and the Debian/Ubuntu packages), 2 usage.
set -uo pipefail

mode=check
profile=build
while [ $# -gt 0 ]; do
  case $1 in
    --apt)
      mode=apt
      shift
      ;;
    --for)
      profile=${2:-}
      case $profile in build | bench) ;; *)
        echo "qemu-deps: --for takes build or bench" >&2
        exit 2
        ;;
      esac
      shift 2
      ;;
    -h | --help)
      sed -n '2,/^set -/p' "$0" | sed '$d'
      exit 0
      ;;
    *)
      echo "qemu-deps: unknown argument $1 (see --help)" >&2
      exit 2
      ;;
  esac
done

missing=()
pkgs=()
need() { # what, package
  missing+=("$1")
  case " ${pkgs[*]-} " in *" $2 "*) ;; *) pkgs+=("$2") ;; esac
}
tool() { command -v "$1" >/dev/null 2>&1 || need "$1" "$2"; }

tool cc build-essential
tool make build-essential
tool patch patch
tool ninja ninja-build
tool pkg-config pkg-config
tool python3 python3
if [ "$profile" = bench ]; then
  tool flex flex
  tool bison bison
fi
tool curl curl
tool tar tar
tool xz xz-utils
if command -v pkg-config >/dev/null 2>&1; then
  pkg-config --exists glib-2.0 || need "pkg-config glib-2.0" libglib2.0-dev
  pkg-config --exists pixman-1 || need "pixman-1 (pkg-config)" libpixman-1-dev
  pkg-config --exists slirp || need "slirp (pkg-config)" libslirp-dev
  [ "$profile" = bench ] && { pkg-config --exists libfdt || need "libfdt (pkg-config)" libfdt-dev; }
fi
if command -v python3 >/dev/null 2>&1; then
  python3 -c 'import venv, ensurepip' 2>/dev/null || need "python3 venv" python3-venv
  # QEMU's configure reads TOML: Python 3.11 has it, older ones need tomli.
  python3 -c 'import tomllib' 2>/dev/null || python3 -c 'import tomli' 2>/dev/null || need "python3 tomli" python3-tomli
fi

[ ${#missing[@]} -eq 0 ] && exit 0
line="apt-get install -y ${pkgs[*]}"
if [ "$mode" = apt ]; then
  echo "$line"
else
  echo "qemu-deps: cannot build QEMU here, missing: ${missing[*]}" >&2
  echo "qemu-deps: Debian/Ubuntu: $line" >&2
fi
exit 1
