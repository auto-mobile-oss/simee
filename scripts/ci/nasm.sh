#!/usr/bin/env bash
# The one nasm that CI and release builds assemble OpenH264's x86_64 code with (#5776): this
# version on Linux and Windows, checked against its SHA-256 before anything of it runs. Without
# nasm `openh264-sys2` skips the assembly silently (#2024).
#
#   scripts/ci/nasm.sh
#
# Linux builds it from nasm.us's source and installs it in /usr/local/bin. Windows (Git Bash)
# unpacks nasm.us's binary and puts it on PATH for the job's later steps.
set -euo pipefail

version=3.02
source_sha256=87336eba53b4acfe917424ab5d500d2b0054d9f5148d35c2273ccf2cfb712f0d
win64_sha256=161d0bfaff53c2f9e9f3e69fd0672323ebabafd1268976a5cec11be92a19aee7

here=$(cd "$(dirname "$0")" && pwd)
releases=https://www.nasm.us/pub/nasm/releasebuilds/$version
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/simee-nasm.XXXXXX")

case "$(uname -s)" in
  Linux)
    trap 'rm -rf "$work"' EXIT
    "$here/fetch-verified.sh" "$releases/nasm-$version.tar.xz" "$source_sha256" "$work/nasm.tar.xz"
    tar -xJf "$work/nasm.tar.xz" -C "$work"
    (
      cd "$work/nasm-$version"
      ./configure >/dev/null
      make -j"$(nproc)" nasm >/dev/null
    )
    sudo install -m 755 "$work/nasm-$version/nasm" /usr/local/bin/nasm
    nasm -v
    ;;
  MINGW* | MSYS*)
    "$here/fetch-verified.sh" "$releases/win64/nasm-$version-win64.zip" "$win64_sha256" "$work/nasm.zip"
    # Windows' own tar reads a zip; Git Bash on the runners has no unzip.
    "$(cygpath -u "${SYSTEMROOT:?run it on Windows}")/System32/tar.exe" -xf "$(cygpath -w "$work/nasm.zip")" -C "$(cygpath -w "$work")"
    "$work/nasm-$version/nasm.exe" -v
    cygpath -w "$work/nasm-$version" >>"${GITHUB_PATH:?run it in a GitHub Actions job}"
    ;;
  *)
    echo "nasm.sh: no pinned nasm for $(uname -s)" >&2
    exit 1
    ;;
esac
