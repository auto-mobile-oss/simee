#!/usr/bin/env bash
# Builds host ART (dalvikvm, libart and libcore's natives) from AOSP sources, without Soong.
#
#   scripts/host-art/build/build.sh <work dir>   # sources in <dir>/src, build in <dir>/out
#
# Needs git, python3, ninja and clang with libc++ (CC/CXX override the defaults in
# overrides.json: clang-19 on Linux, Xcode's clang on macOS). The result is <dir>/out/bin/dalvikvm
# and <dir>/out/lib/*. Run it with the boot jars of the same release (see README.md).
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
dir=${1:?usage: build.sh <work dir>}
mkdir -p "$dir"
dir=$(cd "$dir" && pwd)
case $(uname -s)-$(uname -m) in
  Linux-x86_64) os=linux_glibc arch=x86_64 ;;
  Linux-aarch64) os=linux_glibc arch=arm64 ;;
  Darwin-arm64) os=darwin arch=arm64 ;;
  *)
    echo "build.sh: $(uname -s) $(uname -m) isn't supported yet" >&2
    exit 1
    ;;
esac
tree=$("$here/fetch.sh" "$dir/src")
python3 -I "$here/gen.py" --tree "$tree" --out "$dir/out" --os "$os" --arch "$arch" \
  dalvikvm libjavacore libopenjdk libopenjdkjvm | grep -v '^skipping' || true
ninja -C "$dir/out"
