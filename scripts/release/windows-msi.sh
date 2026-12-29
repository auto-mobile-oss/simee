#!/usr/bin/env bash
# The per-user MSI from packaging/windows/simee.wxs with WiX v5, pinned (Git Bash on a Windows
# runner, which has dotnet): release.yml's desktop job, and windows-install.yml when it builds the
# packages itself (#2252).
#
#   scripts/release/windows-msi.sh <dir> <version> <out.msi>
#
# <dir> holds simee.exe, emu.exe and simee-desktop.exe. The MSI is not signed here:
# scripts/release/windows-sign.sh signs it afterwards when its secrets exist.
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: scripts/release/windows-msi.sh <dir> <version> <out.msi>" >&2
  exit 2
fi
dir=$1 version=$2 out=$3
for f in simee.exe emu.exe simee-desktop.exe; do
  [[ -f "$dir/$f" ]] || {
    echo "windows-msi: $dir/$f is missing" >&2
    exit 1
  }
done

wxs="$(cd "$(dirname "$0")/../.." && pwd)/packaging/windows/simee.wxs"
export PATH="$PATH:${USERPROFILE:?run it on Windows}/.dotnet/tools"
if ! command -v wix >/dev/null 2>&1; then
  dotnet tool install --global wix --version 5.0.2
fi
mkdir -p "$(dirname "$out")"
# MSI versions are numeric: 0.3.0-rc.1 installs as 0.3.0, and the final 0.3.0 replaces it through
# MajorUpgrade's AllowSameVersionUpgrades. ICE61 warns about exactly that, but only `wix msi
# validate` runs ICEs: `wix build` has no -sice and refuses it (WIX0118).
wix build "$(cygpath -w "$wxs")" -arch x64 -d "Version=${version%%-*}" \
  -d "SourceDir=$(cygpath -w "$dir")" -o "$out"
# WiX's debug file, beside the MSI: no user needs it, and it has no .sha256, which stops a release (v0.6.0 shipped one).
rm -f "${out%.msi}.wixpdb"
