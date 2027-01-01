#!/usr/bin/env bash
# The home page's moving figures, made from committed renders: each device still flattened on the
# plate's color for the turning strip, and each loop's first frame as its poster.
#
#   website/scripts/motion-assets.sh     # writes website/assets/motion; needs magick, ffmpeg, cwebp
set -euo pipefail
assets=$(cd "$(dirname "$0")/../assets" && pwd)
out=$assets/motion
mkdir -p "$out"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
for body in iphone-17-pro android-foldable-open apple-watch android-tablet apple-tv carplay; do
  for view in front three-quarter side back; do
    magick "$assets/stills/$body-$view.webp" -resize 360x -background '#111314' -flatten -quality 80 "$out/turn-$body-$view.webp"
  done
done
for loop in fold inspect; do
  ffmpeg -v error -y -i "$assets/loops/$loop.mp4" -frames:v 1 "$tmp/$loop.png"
  cwebp -quiet -q 80 "$tmp/$loop.png" -o "$out/poster-$loop.webp"
done
