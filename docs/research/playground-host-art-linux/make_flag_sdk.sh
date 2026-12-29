#!/usr/bin/env bash
# make_flag_sdk.sh SRC_SDK DEST_SDK 'FLAGS...' ['VAR=value ...']
# A private copy of an SDK (hard links, so little disk) whose `dalvikvm64` is a one-line wrapper that adds runtime flags (and
# environment). Only for measuring what a flag does: the sandbox is not part of this (the runs use --no-sandbox, see REPORT.md).
set -euo pipefail
src=$1 dest=$2 flags=${3:-} envs=${4:-}
rm -rf "$dest"
mkdir -p "$dest/simee"
ln -s "$src/system-images" "$dest/system-images"
cp -al "$src/simee/host-art" "$dest/simee/host-art"
bin=$dest/simee/host-art/art-15.0.0-beta2/bin/dalvikvm64
rm "$bin"   # a hard link to the original: removing it leaves the original alone
cat >"$bin" <<EOS
#!/bin/sh
exec env $envs "$src/simee/host-art/art-15.0.0-beta2/bin/dalvikvm64" $flags "\$@"
EOS
chmod +x "$bin"
