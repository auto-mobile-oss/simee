#!/usr/bin/env bash
# Renders windows-matrix.yml's job summary: one row per (image tag, API level) cell from the
# `<tag>-<api>.tsv` files windows-matrix-cell.sh wrote, then what each form factor maps to.
# Fields of a cell file, tab separated: tag, API level, provisioning result (ok, no-image: the
# SDK repository has no such x86_64 package, no-kernel, failed), furthest boot stage (or `-`),
# seconds, cell id. `timed-out` is a cell whose step hit its time limit (its stage says whether
# provisioning or the boot hung). With no cells, BUILD_RESULT (the build job's result) says why.
#
#   scripts/windows-matrix-summary.sh <dir with the .tsv files>
set -euo pipefail
dir="${1:?usage: windows-matrix-summary.sh <dir>}"
[[ -d "$dir" ]] || {
  echo "windows-matrix-summary: no directory $dir" >&2
  exit 2
}
echo "## emu on Windows: exploration matrix (WHPX, windows-latest)"
echo
echo "Each cell provisions the x86_64 image and boots its \`kernel-ranchu\` to the probe's line"
echo "(\`x86_boot\`); how far it got is \`scripts/x86-boot-stage.sh\`'s furthest stage. Android's own"
echo "userspace, the stock emulator and the AutoMobile harness need a full x86 boot (#2250) and are"
echo "not run: a cell never fails the run, and every cell below the last stage is a known gap."
echo
echo "| Image tag | API | Image | Furthest boot stage | Seconds |"
echo "| --- | --- | --- | --- | --- |"
shopt -s nullglob
n=0
for f in "$dir"/*.tsv; do
  IFS=$'\t' read -r tag api prov stage secs _ <"$f"
  case $prov in
    ok) image="provisioned" ;;
    no-image) image="no x86_64 image published" ;;
    no-kernel) image="provisioned, no kernel-ranchu" ;;
    timed-out)
      image="timed out ($stage)"
      stage="-"
      ;;
    *) image="provisioning failed" ;;
  esac
  echo "| \`$tag\` | $api | $image | $stage | $secs |"
  n=$((n + 1))
done
if ((n == 0)); then
  if [[ "${BUILD_RESULT:-success}" != success ]]; then
    echo "| (the build job ${BUILD_RESULT}: no cell ran) | | | | |"
  else
    echo "| (no cell reported) | | | | |"
  fi
fi
echo
echo "Form factors boot from these images: phone, tablet and foldable from \`default\` or"
echo "\`google_apis\` (the AVD's profile changes the display and sensors, not the image), TV from"
echo "\`android-tv\`, Wear from \`android-wear\`, Automotive from \`android-automotive\`, XR from"
echo "\`android-xr\`. \"no x86_64 image published\" is an expected gap, not a bug; any other cell short"
echo "of \"furthest stage: 11/11\" is a known gap until the x86 machine boots Android (#2250)."
