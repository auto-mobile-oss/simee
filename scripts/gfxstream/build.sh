#!/usr/bin/env bash
# Build gfxstream's host renderer (libgfxstream_backend.so) from source at a pinned upstream
# commit, on Linux x86_64 or arm64, and check it exports what crates/emu-gfxstream loads.
#
#   scripts/gfxstream/build.sh [--work DIR] [--out DIR] [--jobs N] [all|fetch|build|verify]
#
#   all      fetch, build, then verify (the default)
#   fetch    clone the pinned revision into DIR/src and the pinned Meson into DIR/meson
#   build    configure and compile in DIR/build, install DIR/out/lib64 (OUT, below)
#   verify   check OUT's library: the symbols emu-gfxstream's loader looks up, the SONAME, and
#            that it needs no library the host lacks beyond libstdc++, libm, libgcc_s and libc
#
# DIR defaults to ~/.cache/simee/gfxstream/<revision>; OUT to DIR/out. N defaults to 2: the
# Vulkan decoders' generated sources want about 1 GiB per compiler. SOURCE_DATE_EPOCH and
# -ffile-prefix-map keep the object files free of the build directory, so two builds of the same
# pin with the same compiler give the same bytes (docs/research/gfxstream-source-build.md).
#
# Build host needs: git, python3, curl, a C++17 compiler, ninja, pkg-config and the
# development packages for libdrm, libxcb and libx11 (docs lists the Ubuntu names). Nothing else
# is downloaded: the Vulkan loader, ANGLE and the ICDs are opened at run time, not linked.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
# shellcheck source=scripts/gfxstream/pins.env
. "$here/pins.env"

work=${GFXSTREAM_WORK:-${XDG_CACHE_HOME:-$HOME/.cache}/simee/gfxstream/$GFXSTREAM_REV}
out=
jobs=2
stage=all
while [[ $# -gt 0 ]]; do
  case $1 in
    --work) work=${2:?--work needs a directory} && shift 2 ;;
    --out) out=${2:?--out needs a directory} && shift 2 ;;
    --jobs) jobs=${2:?--jobs needs a number} && shift 2 ;;
    all | fetch | build | verify) stage=$1 && shift ;;
    -h | --help)
      sed -n '2,/^set -/p' "$0" | sed '$d;s/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "usage: scripts/gfxstream/build.sh [--work DIR] [--out DIR] [--jobs N] [all|fetch|build|verify]" >&2
      exit 2
      ;;
  esac
done
mkdir -p "$work"
work=$(cd "$work" && pwd)
out=${out:-$work/out}
lib=$out/lib64/libgfxstream_backend.so

say() { echo "gfxstream: $*" >&2; }
die() {
  echo "gfxstream: $*" >&2
  exit 1
}

sha256_of() {
  if command -v sha256sum >/dev/null; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

case "$(uname -s)" in
  Linux) ;;
  *) die "Linux only here: macOS and Windows build the renderer by other means (#2102)" ;;
esac

fetch() {
  local src=$work/src
  if [[ ! -d $src/.git ]]; then
    git init --quiet "$src"
    git -C "$src" remote add origin "$GFXSTREAM_REPO"
  fi
  if [[ $(git -C "$src" rev-parse -q --verify "$GFXSTREAM_REV^{commit}" 2>/dev/null || true) != "$GFXSTREAM_REV" ]]; then
    say "fetching $GFXSTREAM_REV"
    git -C "$src" fetch --quiet --depth 1 origin "$GFXSTREAM_REV"
  fi
  git -C "$src" checkout --quiet --force --detach "$GFXSTREAM_REV"
  [[ $(git -C "$src" rev-parse HEAD) == "$GFXSTREAM_REV" ]] || die "checked out the wrong commit"
  [[ $(git -C "$src" rev-parse 'HEAD^{tree}') == "$GFXSTREAM_TREE" ]] || die "tree of $GFXSTREAM_REV is not $GFXSTREAM_TREE"
  git -C "$src" clean --quiet -fdx

  if [[ ! -f $work/meson/mesonbuild/mesonmain.py ]]; then
    local wheel=$work/meson-$MESON_VERSION-py3-none-any.whl
    curl --fail --silent --show-error --location --retry 3 --output "$wheel" "$MESON_WHEEL_URL"
    [[ $(sha256_of "$wheel") == "$MESON_WHEEL_SHA256" ]] || die "meson wheel does not match its pinned SHA-256"
    rm -rf "$work/meson"
    python3 -I -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' "$wheel" "$work/meson"
  fi
  say "source and Meson $MESON_VERSION ready in $work"
}

build() {
  local src=$work/src
  [[ -d $src/.git && -f $work/meson/mesonbuild/mesonmain.py ]] || die "run the fetch stage first"
  # Meson re-runs itself from ninja, so the module path is exported, not just passed once.
  export PYTHONPATH=$work/meson
  meson() { python3 -m mesonbuild.mesonmain "$@"; }
  command -v ninja >/dev/null || die "ninja is not installed"
  command -v pkg-config >/dev/null || die "pkg-config is not installed"
  for mod in libdrm xcb x11; do
    pkg-config --exists "$mod" || die "pkg-config can't find $mod: install its development package"
  done

  export SOURCE_DATE_EPOCH
  SOURCE_DATE_EPOCH=$(git -C "$src" log -1 --format=%ct)
  # The decoders: `auto` is GLES, Vulkan and the composer. `vulkan` alone does not compile
  # upstream at this revision (frame_buffer.h includes the GLES compat header).
  local setup=(setup "$work/build" "$src"
    -Dbuildtype=release -Db_ndebug=true -Ddefault_library=shared
    -Dgfxstream-build=host -Ddecoders=auto -Dlog-level=error
    "-Dcpp_args=-ffile-prefix-map=$src=. -ffile-prefix-map=$work=."
    "-Dc_args=-ffile-prefix-map=$src=. -ffile-prefix-map=$work=."
    "-Dcpp_link_args=-Wl,--build-id=sha1")
  [[ -f $work/build/build.ninja ]] && setup+=(--wipe)
  (cd "$src" && meson "${setup[@]}")
  meson compile -C "$work/build" -j "$jobs"

  rm -rf "$out"
  mkdir -p "$out/lib64"
  # A regular file under the name emu-sdk's BACKEND names; its SONAME stays libgfxstream_backend.so.0.
  cp "$work/build/host/libgfxstream_backend.so.0.1.2" "$lib"
  cp "$src/LICENSE" "$out/LICENSE"
  {
    echo "gfxstream_repo=$GFXSTREAM_REPO"
    echo "gfxstream_rev=$GFXSTREAM_REV"
    echo "meson=$MESON_VERSION"
    echo "compiler=$(c++ --version | head -n 1)"
    echo "machine=$(uname -m)"
    echo "decoders=auto log-level=error buildtype=release"
  } >"$out/BUILD-INFO"
  (cd "$out" && for f in lib64/libgfxstream_backend.so LICENSE BUILD-INFO; do echo "$(sha256_of "$f")  $f"; done >SHA256SUMS)
  say "built $lib ($(wc -c <"$lib") bytes, sha256 $(sha256_of "$lib"))"
}

# The `stream_renderer_*` names the loader looks up are read from emu-gfxstream's source, so the
# check can't drift from what the crate asks for.
verify() {
  [[ -f $lib ]] || die "no $lib: run the build stage first"
  command -v nm >/dev/null || die "nm (binutils) is not installed"
  local defined missing=0 s
  defined=$(nm -D --defined-only "$lib")
  local public private
  public=$(grep -ho '"stream_renderer_[a-z_]*"' "$repo/crates/emu-gfxstream/src/lib.rs" | tr -d '"' | sort -u)
  [[ $(wc -l <<<"$public") -ge 24 ]] || die "found fewer than 24 stream_renderer_* names in crates/emu-gfxstream/src/lib.rs"
  # The C++ symbols the Linux loader needs: the frame buffer's post callback and its accessor.
  private=$(grep -v '^#' "$here/symbols.txt")
  for s in $public $private; do
    if ! grep -qE " [TW] $s\$" <<<"$defined"; then
      echo "gfxstream: missing export $s" >&2
      missing=1
    fi
  done
  ((missing == 0)) || die "$lib lacks exports emu-gfxstream loads"
  say "exports: $(wc -w <<<"$public") stream_renderer_* and $(wc -w <<<"$private") frame-buffer symbols present"

  if command -v readelf >/dev/null; then
    local dynamic needed
    dynamic=$(readelf -d "$lib")
    grep -q 'SONAME.*\[libgfxstream_backend\.so\.0\]' <<<"$dynamic" || die "unexpected SONAME"
    needed=$(readelf -d "$lib" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | grep -Ev '^(libstdc\+\+\.so\.6|libm\.so\.6|libgcc_s\.so\.1|libc\.so\.6|ld-linux-.*\.so\.[0-9]+|libpthread\.so\.0|libdl\.so\.2|librt\.so\.1)$' || true)
    [[ -z $needed ]] || die "links against libraries the SDK layout doesn't carry: $needed"
  fi
  (cd "$out" && if command -v sha256sum >/dev/null; then sha256sum --check --quiet SHA256SUMS; else shasum -a 256 -c --quiet SHA256SUMS; fi)
  say "verified $lib"
}

case $stage in
  fetch) fetch ;;
  build) build ;;
  verify) verify ;;
  all)
    fetch
    build
    verify
    ;;
  *) die "unknown stage $stage" ;;
esac
