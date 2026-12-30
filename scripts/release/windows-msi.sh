#!/usr/bin/env bash
# The per-user MSI from packaging/windows/simee.wxs with WiX v5, pinned (Git Bash on a Windows
# runner, which has dotnet): release.yml's desktop job, and windows-install.yml when it builds the
# packages itself (#2252).
#
#   scripts/release/windows-msi.sh <dir> <version> <out.msi>
#
# <dir> holds simee.exe, emu.exe, simee-desktop.exe and their license files. The MSI is not signed here:
# scripts/release/windows-sign.sh signs it afterwards when its secrets exist.
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: scripts/release/windows-msi.sh <dir> <version> <out.msi>" >&2
  exit 2
fi
dir=$1 version=$2 out=$3
for f in simee.exe emu.exe simee-desktop.exe LICENSE THIRD_PARTY_LICENSES.txt THIRD_PARTY_LICENSES-desktop.txt; do
  [[ -f "$dir/$f" ]] || {
    echo "windows-msi: $dir/$f is missing" >&2
    exit 1
  }
done

wxs="$(cd "$(dirname "$0")/../.." && pwd)/packaging/windows/simee.wxs"
# WiX's package, checked against its SHA-256 (#5776) and installed from that file alone, into a
# directory of its own: a `wix` the runner already has is never used.
: "${USERPROFILE:?run it on Windows}"
wix_version=5.0.2
wix_sha256=f30ef0c74e2a986126539c5780be93ac24e8136eaf723b1937b26272703ae173
tool=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/simee-wix.XXXXXX")
trap 'rm -rf "$tool"' EXIT
"$(cd "$(dirname "$0")/../ci" && pwd)/fetch-verified.sh" \
  "https://api.nuget.org/v3-flatcontainer/wix/$wix_version/wix.$wix_version.nupkg" "$wix_sha256" \
  "$tool/wix.$wix_version.nupkg"
printf '<configuration><packageSources><clear /><add key="checked" value="%s" /></packageSources></configuration>\n' \
  "$(cygpath -w "$tool")" >"$tool/nuget.config"
dotnet tool install wix --version "$wix_version" --tool-path "$(cygpath -w "$tool/bin")" \
  --configfile "$(cygpath -w "$tool/nuget.config")" --no-cache
export PATH="$tool/bin:$PATH"
mkdir -p "$(dirname "$out")"
# MSI versions are numeric: 0.3.0-rc.1 installs as 0.3.0, and the final 0.3.0 replaces it through
# MajorUpgrade's AllowSameVersionUpgrades. ICE61 warns about exactly that, but only `wix msi
# validate` runs ICEs: `wix build` has no -sice and refuses it (WIX0118).
wix build "$(cygpath -w "$wxs")" -arch x64 -d "Version=${version%%-*}" \
  -d "SourceDir=$(cygpath -w "$dir")" -o "$out"
# WiX's debug file, beside the MSI: no user needs it, and it has no .sha256, which stops a release (v0.6.0 shipped one).
rm -f "${out%.msi}.wixpdb"
