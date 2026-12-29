#!/usr/bin/env bash
# Builds libopengl.x86_64.so, the x86-64 Linux build of opengl.c, with the host's clang and no NDK (nothing is downloaded):
#   ./opengl-x86_64.sh [OUT]        (writes libopengl.x86_64.so in OUT, by default beside this script)
# It takes what opengl.c reads of the NDK's headers from opengl_declarations.h, and links no library: each name the file uses
# is left for the loader to answer, as with the NDK's build, whose libraries (libandroid, liblog, libEGL, libGLESv3, libdl, libc) it
# names as needed, by empty libraries of those sonames made here. The ELF differs from the NDK's in what a linker's own choices
# are (section order, a build id: none here); what the loader reads of it is the same.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=${1:-$here}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
echo 'int simee_stub;' >"$work/empty.c"
libs=(libandroid.so liblog.so libEGL.so libGLESv3.so libdl.so libc.so)
for lib in "${libs[@]}"; do
  clang --target=x86_64-linux-gnu -shared -nostdlib -Wl,-soname,"$lib" -o "$work/$lib" "$work/empty.c"
done
args=()
for lib in "${libs[@]}"; do args+=("-l:$lib"); done
clang --target=x86_64-linux-gnu -O1 -ffreestanding -fPIC -fno-stack-protector -fvisibility=hidden -shared -nostdlib -s \
  -Wl,--build-id=none -Wl,--no-as-needed -Wl,-z,now -Wl,--unresolved-symbols=ignore-all -L"$work" \
  -o "$out/libopengl.x86_64.so" "$here/opengl.c" "${args[@]}"
