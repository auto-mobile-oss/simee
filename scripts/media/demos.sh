#!/usr/bin/env bash
# The website's /demos/ figures (website/src/demos.rs, content::FIGURES): the desktop's headless
# renders (`--snap`, synthetic screens, no device), settled before capture, then WebP.
#
#   scripts/media/demos.sh [OUT_DIR]     # default website/assets/demos
#
# The window figures are the whole window at 2x, scaled to 1600 px wide; each 3D figure is the 3D
# stage (`--crop scene-3d`) from the default three-quarter view at 1.5x, scaled to 420 px wide.
# The folded iPhone Duo is the duo-17 scene with its hinge closed by a scripted tap on the
# hinge control's Close. Needs cwebp and ImageMagick (magick).
set -euo pipefail
# shellcheck source=scripts/media/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

out=${1:-$root/website/assets/demos}
need cwebp magick || exit 1
build_desktop
mkdir -p "$out"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# A fresh settings file: the user's saved layout never reaches a figure.
export SIMEE_DESKTOP_SETTINGS=$work/settings.json

# webp PNG NAME WIDTH QUALITY
webp() {
  magick "$1" -resize "$3x" "$work/scaled.png"
  cwebp -quiet -q "$4" -m 6 "$work/scaled.png" -o "$out/$2.webp"
}

# snap NAME SCENE [ARGS...]: a settled headless render into $work/NAME.png.
snap() {
  local name=$1 scene=$2
  shift 2
  "$desktop_bin" --snap "$work/$name.png" --scene "$scene" "$@" >/dev/null 2>"$work/err" || {
    cat "$work/err" >&2
    exit 1
  }
}

snap window demo --scale 2
webp "$work/window.png" window 1600 82
SIMEE_VIEW=3d snap window-3d duo-half --scale 2
webp "$work/window-3d.png" window-3d 1600 82

# The hinge control's Close, in window points, then time for the hinge to finish closing.
echo '[{"t":0.5,"type":"tap","x":296,"y":829},{"t":4,"type":"mark","name":"end"}]' >"$work/close.json"

for entry in demo:iphone android:pixel duo:duo-open duo-half:duo-half duo-17:duo-folded \
  foldable:fold-open foldable-half:fold-half folded:fold-folded apple-watch:apple-watch \
  watch:wear-os ipad:ipad tablet:android-tablet apple-tv:apple-tv tv:android-tv \
  carplay:carplay carplay-pair:carplay-pair auto:automotive; do
  scene=${entry%%:*}
  name=${entry#*:}
  extra=()
  media=1
  # The folded Duo is closed by a tap on the hinge control, so that one keeps it.
  [[ $name == duo-folded ]] && extra=(--script "$work/close.json") media=
  SIMEE_MEDIA=$media SIMEE_VIEW=3d snap "$name" "$scene" --scale 1.5 --crop scene-3d ${extra[@]+"${extra[@]}"}
  webp "$work/$name.png" "$name" 420 85
done
du -ch "$out"/*.webp | tail -1 | sed "s|total|in $out|"
