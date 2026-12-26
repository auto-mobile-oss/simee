#!/usr/bin/env bash
# Build simee's patched QEMU, which `emu` runs a guest in with EMU_X86_BOARD=qemu (x86_64 Linux): the pinned upstream release,
# checked against its SHA-256, plus the patches in scripts/qemu/patches/, as qemu-system-x86_64
# with -O3 and LTO (docs/research/tcg-performance.md has what each is worth).
#
#   export EMU_QEMU=$(scripts/qemu-build.sh)              # cached under ~/.cache/simee/qemu
#   export EMU_QEMU=$(scripts/qemu-build.sh --dest "$dir") # a directory of your choice
#   scripts/qemu-build.sh --no-patches                     # the stock release, same flags (the baseline)
#   scripts/qemu-build.sh --only 0001                      # only the patches whose names start with 0001
#   scripts/qemu-build.sh --also 0002                      # the default patches and an optional one
#                                                          # (scripts/qemu/optional/: measured, no gain);
#                                                          # after --only, a default one too; repeatable
#   scripts/qemu-build.sh --configure --disable-lto        # one more configure flag (repeatable)
#
# Prints the path of the built `qemu-system-x86_64` on stdout (everything else goes to stderr). The
# only download is the pinned tarball, from QEMU's own release server; it is verified against the
# pin below on every run, cached or not, and only the verified bytes are unpacked. A finished build
# is reused: its directory is named by the version and a hash of the applied patches and the
# configure flags, so a changed patch builds again beside the old one.
#
# Needs: a C compiler, make, ninja, python3 with venv, pkg-config, and the development files of
# glib-2.0, pixman and libslirp (Debian/Ubuntu: ninja-build python3-venv python3-tomli pkg-config
# libglib2.0-dev libpixman-1-dev libslirp-dev). It checks for them first and says which is missing.
#
# To bump QEMU: change VERSION and SHA256 (compute it from the tarball and check it against the
# signature next to it on https://download.qemu.org/), rebase every patch, and nothing else.
# QEMU_BASE_URL replaces the download location (the tests of this script use it).
set -euo pipefail

VERSION=11.1.3
SHA256=5a8289c7940dc77d3873c81a6c29ba3afe1446fc9d36e77fa1658cdbecb84b22
TARGET=x86_64-softmmu
CONFIGURE_FLAGS=(
  "--target-list=$TARGET" --enable-slirp --disable-docs --disable-gtk --disable-sdl --disable-opengl
  --disable-tools --disable-guest-agent --disable-werror --extra-cflags=-O3 --enable-lto
)

here=$(cd "$(dirname "$0")" && pwd)
patch_dir=$here/qemu/patches
optional_dir=$here/qemu/optional
base=${QEMU_BASE_URL:-https://download.qemu.org}
tarball=qemu-$VERSION.tar.xz

dest_root=${XDG_CACHE_HOME:-${HOME:-/tmp}/.cache}/simee/qemu
use_patches=1
only=
also=()
jobs=$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 2)

die() {
  echo "qemu-build: $*" >&2
  exit 1
}

while [ $# -gt 0 ]; do
  case $1 in
    --dest)
      dest_root=${2:?--dest needs a directory}
      shift 2
      ;;
    --no-patches)
      use_patches=0
      shift
      ;;
    --only)
      only=${2:?--only needs a patch name prefix}
      shift 2
      ;;
    --also)
      also+=("${2:?--also needs an optional patch name prefix}")
      shift 2
      ;;
    --configure)
      CONFIGURE_FLAGS+=("${2:?--configure needs a flag}")
      shift 2
      ;;
    -j)
      jobs=${2:?-j needs a count}
      shift 2
      ;;
    -h | --help)
      sed -n '2,/^set -/p' "$0" | sed '$d'
      exit 0
      ;;
    *) die "unknown argument $1 (see --help)" ;;
  esac
done

sha256_of() {
  if command -v sha256sum >/dev/null; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

# The patches this build applies, in order.
patches=()
if [ "$use_patches" = 1 ]; then
  for p in "$patch_dir"/*.patch; do
    [ -e "$p" ] || continue
    case $(basename "$p") in "$only"*) patches+=("$p") ;; *) ;; esac
  done
  [ -z "$only" ] || [ ${#patches[@]} -gt 0 ] || die "--only $only matches no patch in $patch_dir"
  for want in ${also[@]+"${also[@]}"}; do
    n=${#patches[@]}
    for p in "$optional_dir"/*.patch "$patch_dir"/*.patch; do
      [ -e "$p" ] || continue
      # Without --only the default patches are in already.
      [ -n "$only" ] || [ "${p%/*}" = "$optional_dir" ] || continue
      case $(basename "$p") in "$want"*) patches+=("$p") ;; *) ;; esac
    done
    [ ${#patches[@]} -gt "$n" ] || die "--also $want matches no patch in $optional_dir${only:+ or $patch_dir}"
  done
fi

# A build's name: the version and a hash of what makes it differ from another build.
key=$(
  {
    echo "$VERSION $SHA256"
    printf '%s\n' "${CONFIGURE_FLAGS[@]}"
    for p in ${patches[@]+"${patches[@]}"}; do
      basename "$p"
      cat "$p"
    done
  } | { sha256sum 2>/dev/null || shasum -a 256; } | cut -c1-12
)
# stock, or the numbers of the patches applied: 0001, 0001+0002
label=stock
for p in ${patches[@]+"${patches[@]}"}; do
  n=$(basename "$p")
  n=${n%%-*}
  if [ "$label" = stock ]; then label=$n; else label=$label+$n; fi
done
out=$dest_root/$VERSION-$label-$key
bin=$out/bin/qemu-system-x86_64

if [ -x "$bin" ]; then
  echo "qemu-build: reusing $out" >&2
  echo "$bin"
  exit 0
fi

# Dependencies first: a missing one fails here, not twenty minutes into the build.
missing=()
for tool in cc make ninja python3 pkg-config patch tar xz; do
  command -v "$tool" >/dev/null || missing+=("$tool")
done
if command -v pkg-config >/dev/null; then
  for lib in glib-2.0 pixman-1 slirp; do
    pkg-config --exists "$lib" || missing+=("lib:$lib")
  done
fi
python3 -c 'import venv, ensurepip' 2>/dev/null || missing+=("python3-venv")
# QEMU's configure reads TOML: Python 3.11 has it, older ones need tomli.
python3 -c 'import tomllib' 2>/dev/null || python3 -c 'import tomli' 2>/dev/null || missing+=("python3-tomli")
[ ${#missing[@]} -eq 0 ] ||
  die "missing: ${missing[*]} (Debian/Ubuntu: apt-get install build-essential ninja-build python3-venv python3-tomli pkg-config libglib2.0-dev libpixman-1-dev libslirp-dev xz-utils)"

mkdir -p "$dest_root"
work=$(mktemp -d "$dest_root/build.XXXXXX")
trap 'rm -rf "$work"' EXIT

archive=$dest_root/$tarball
if [ ! -f "$archive" ] || [ "$(sha256_of "$archive")" != "$SHA256" ]; then
  rm -f "$archive" "$archive.part"
  echo "qemu-build: downloading $base/$tarball" >&2
  curl -fsSL --retry 3 -o "$archive.part" "$base/$tarball"
  mv "$archive.part" "$archive"
  got=$(sha256_of "$archive")
  if [ "$got" != "$SHA256" ]; then
    rm -f "$archive"
    die "$tarball does not match the pinned SHA-256 $SHA256 (got $got)"
  fi
fi

echo "qemu-build: unpacking $tarball" >&2
tar -xJf "$archive" -C "$work"
src=$work/qemu-$VERSION
[ -d "$src" ] || die "$tarball has no qemu-$VERSION directory"

for p in ${patches[@]+"${patches[@]}"}; do
  echo "qemu-build: applying $(basename "$p")" >&2
  patch -d "$src" -p1 --no-backup-if-mismatch -s <"$p" >&2 || die "$(basename "$p") does not apply to QEMU $VERSION"
done

mkdir -p "$work/build"
(cd "$work/build" && "$src/configure" --prefix="$out" "${CONFIGURE_FLAGS[@]}" >&2)
(cd "$work/build" && make -j"$jobs" >&2 && make install >&2)
[ -x "$bin" ] || die "the build finished but $bin is missing"
echo "qemu-build: built $out" >&2
echo "$bin"
