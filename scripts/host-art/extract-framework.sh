#!/usr/bin/env bash
# Copies an Android system image's boot classpath out of it: /system/framework, /system/build.prop
# and each APEX's
# javalib/ and etc/classpaths/ (APEX payloads, compressed ones included), into <out>.
# Then writes <out>/bootclasspath.txt: the image's BOOTCLASSPATH in order, as device paths,
# read from every classpaths/bootclasspath.pb (ART's fragment first, as on a device).
#
#   scripts/host-art/extract-framework.sh <system.img> <out>
#
# Uses crates/emu-avd/examples/system_files.rs (ext4 and EROFS, GPT and super). Needs unzip.
set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "usage: $0 <system.img> <out>" >&2
  exit 2
fi
img=$(realpath "$1")
out=$(realpath -m "$2")
root=$(cd "$(dirname "$0")/../.." && pwd)

(cd "$root" && cargo build -q -p simee-emu-avd --example system_files)
files="$root/target/debug/examples/system_files"

mkdir -p "$out"
"$files" "$img" "$out" /system/framework /system/apex /system/etc/classpaths /system/build.prop 2>/dev/null

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
for apex in "$out"/system/apex/*.apex "$out"/system/apex/*.capex; do
  [[ -e $apex ]] || continue
  rm -rf "${work:?}"/*
  # A compressed APEX wraps the real one as original_apex, whatever its extension (the Google APIs
  # images ship com.google.android.*.apex that way).
  if unzip -l "$apex" original_apex >/dev/null 2>&1; then
    unzip -q -o "$apex" original_apex -d "$work"
    unzip -q -o "$work/original_apex" apex_payload.img apex_manifest.pb -d "$work"
  else
    unzip -q -o "$apex" apex_payload.img apex_manifest.pb -d "$work"
  fi
  # The APEX's name is the first field of its manifest (a protobuf string), not its file's name:
  # com.google.android.art.apex holds com.android.art, and the boot classpath names that.
  name=$(python3 -I -c 'import sys; d = open(sys.argv[1], "rb").read(); print(d[2 : 2 + d[1]].decode())' "$work/apex_manifest.pb")
  "$files" "$work/apex_payload.img" "$out/apex/$name" /javalib /etc/classpaths 2>/dev/null || true
done

# Each bootclasspath.pb is a protobuf of jar entries; the paths are its printable strings.
{
  for pb in "$out"/apex/com.android.art/etc/classpaths/bootclasspath.pb \
    "$out"/system/etc/classpaths/bootclasspath.pb \
    "$out"/apex/*/etc/classpaths/bootclasspath.pb; do
    [[ -e $pb ]] && grep -aoE '/(system|apex)/[A-Za-z0-9_./-]+\.jar' "$pb"
  done
} | awk '!seen[$0]++' >"$out/bootclasspath.txt"
echo "$(wc -l <"$out/bootclasspath.txt") boot classpath jars in $out/bootclasspath.txt"
