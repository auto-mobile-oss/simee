#!/usr/bin/env bash
# Regenerates glibc.tsv (x86-64), bionic-x86_64.tsv and bionic-aarch64.tsv from probe.c and layouts.def.
#   probe.sh <ndk-sysroot> [api-level]
# <ndk-sysroot> is `<ndk>/toolchains/llvm/prebuilt/<host>/sysroot` (r27c wrote the committed files).
# glibc runs on this machine (gcc or clang, whichever `cc` is); bionic is only compiled to assembly.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
sysroot=${1:?usage: probe.sh <ndk-sysroot> [api-level]}
api=${2:-35}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cc -std=gnu11 -DPRINT -I"$here" -o "$work/probe" "$here/probe.c"
"$work/probe" >"$here/glibc.tsv"

for arch in x86_64 aarch64; do
  clang --target="$arch-linux-android$api" --sysroot="$sysroot" -std=gnu11 -I"$here" -S -o "$work/probe-$arch.s" "$here/probe.c"
  python3 -I - "$work/probe-$arch.s" "$here/glibc.tsv" >"$here/bionic-$arch.tsv" <<'PY'
import re, sys
asm, order = sys.argv[1], sys.argv[2]
val = {}
label = None
for line in open(asm):
    m = re.match(r"^(\w+):", line)
    if m:
        label = m.group(1)
        continue
    m = re.match(r"\s+\.(?:quad|xword|8byte)\s+(-?\d+)", line)
    if m and label:
        val[label] = int(m.group(1))
        label = None
# The rows come out in glibc.tsv's order, so the two files diff line by line.
for row in open(order):
    kind, name, *_ = row.split("\t")
    if kind == "const":
        g, n = name.split(".", 1)
        print(f"const\t{name}\t{val[f'kc_{g}__{n}']}\t0")
    elif kind == "size":
        print(f"size\t{name}\t{val['sz_' + name]}\t{val['al_' + name]}")
    else:
        i, f = name.split(".", 1)
        print(f"off\t{name}\t{val[f'of_{i}__{f}']}\t{val[f'fs_{i}__{f}']}")
PY
done
echo "wrote glibc.tsv, bionic-x86_64.tsv and bionic-aarch64.tsv ($(wc -l <"$here/glibc.tsv") rows each) for NDK $(sed -n 's/^Pkg.Revision = //p' "$sysroot/../../../../../source.properties" 2>/dev/null) api $api"
