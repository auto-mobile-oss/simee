#!/usr/bin/env bash
# Packs simee.app into a compressed disk image with an /Applications link beside it, so the
# window that opens is "drag simee to Applications" (release.yml, one per macOS target):
#
#   scripts/release/make-dmg.sh <path/to/simee.app> <out.dmg>
#
# The app is copied with ditto (which keeps its signature, extended attributes and symlinks)
# into a staging folder next to the output, and the folder is removed afterwards. Nothing is
# mounted: `hdiutil create -srcfolder` builds the image straight from the folder.
set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "usage: scripts/release/make-dmg.sh <path/to/simee.app> <out.dmg>" >&2
  exit 2
fi
app=$1
out=$2
if [[ ! -d $app/Contents/MacOS ]]; then
  echo "make-dmg: $app is not an app bundle" >&2
  exit 1
fi
mkdir -p "$(dirname "$out")"
stage=$(mktemp -d "$(dirname "$out")/dmg-stage.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT
ditto "$app" "$stage/simee.app"
ln -s /Applications "$stage/Applications"
rm -f -- "$out"
hdiutil create -quiet -volname simee -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$out"
echo "$out"
