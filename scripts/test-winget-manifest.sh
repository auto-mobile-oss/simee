#!/usr/bin/env bash
# Tests for scripts/winget-manifest.sh (#2013): the three winget manifests a release renders from
# its version, the Windows zip's sha256 and URL, where they land, and the inputs it refuses.
#
#   scripts/test-winget-manifest.sh
# shellcheck disable=SC2016 # a literal $schema in the patterns
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tool=$here/winget-manifest.sh
work=$(mktemp -d "${TMPDIR:-/tmp}/test-winget-manifest.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then
    echo "ok   $1"
  else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }
has() { grep -qxF -- "$2" "$1"; } # file, exact line

sha=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
SHA=$(tr '[:lower:]' '[:upper:]' <<<"$sha")
url=https://github.com/auto-mobile-oss/simee/releases/download/v0.4.0/simee-v0.4.0-x86_64-pc-windows-msvc.zip

out=$("$tool" --version 0.4.0 --sha256 "$sha" --out "$work/a" --release-date 2026-12-01)
check "renders with a version and a sha256" "$(is test $? -eq 0)"
dir=$work/a/manifests/a/AutoMobileOSS/simee/0.4.0
v=$dir/AutoMobileOSS.simee.yaml
i=$dir/AutoMobileOSS.simee.installer.yaml
l=$dir/AutoMobileOSS.simee.locale.en-US.yaml
check "writes winget-pkgs' layout" "$(is test -f "$v" -a -f "$i" -a -f "$l")"
check "writes exactly three files" "$(is test "$(find "$work/a" -type f | wc -l)" -eq 3)"
check "prints each path it wrote" "$(is test "$(grep -c "^$dir/" <<<"$out")" -eq 3)"

check "version: type" "$(is has "$v" 'ManifestType: version')"
check "version: default locale" "$(is has "$v" 'DefaultLocale: en-US')"
check "version: the package version" "$(is has "$v" 'PackageVersion: 0.4.0')"
for f in "$v" "$i" "$l"; do
  b=$(basename "$f")
  check "$b: identifier" "$(is has "$f" 'PackageIdentifier: AutoMobileOSS.simee')"
  check "$b: manifest version" "$(is has "$f" 'ManifestVersion: 1.9.0')"
  check "$b: schema line first" "$(is grep -q '^# yaml-language-server: \$schema=https://aka.ms/winget-manifest\..*1\.9\.0\.schema\.json$' <(head -1 "$f"))"
  check "$b: no tabs, no trailing spaces" "$(is test "$(grep -c $'\t\\| $' "$f")" -eq 0)"
done

check "installer: type" "$(is has "$i" 'ManifestType: installer')"
check "installer: a zip" "$(is has "$i" 'InstallerType: zip')"
check "installer: a portable inside it" "$(is has "$i" 'NestedInstallerType: portable')"
check "installer: simee.exe under the zip's folder" "$(is has "$i" '  - RelativeFilePath: simee-v0.4.0-x86_64-pc-windows-msvc\simee.exe')"
check "installer: the simee alias" "$(is has "$i" '    PortableCommandAlias: simee')"
check "installer: emu.exe too" "$(is has "$i" '  - RelativeFilePath: simee-v0.4.0-x86_64-pc-windows-msvc\emu.exe')"
check "installer: the emu alias" "$(is has "$i" '    PortableCommandAlias: emu')"
check "installer: x64" "$(is has "$i" '  - Architecture: x64')"
check "installer: the default release URL" "$(is has "$i" "    InstallerUrl: $url")"
check "installer: sha256 in uppercase" "$(is has "$i" "    InstallerSha256: $SHA")"
check "installer: the release date" "$(is has "$i" 'ReleaseDate: 2026-12-01')"

check "locale: type" "$(is has "$l" 'ManifestType: defaultLocale')"
check "locale: en-US" "$(is has "$l" 'PackageLocale: en-US')"
check "locale: license" "$(is has "$l" 'License: Apache-2.0')"
check "locale: name" "$(is has "$l" 'PackageName: simee')"
check "locale: moniker" "$(is has "$l" 'Moniker: simee')"
check "locale: the short description" "$(is has "$l" 'ShortDescription: Android emulator devices on Windows from one command-line tool, with its own Android emulator, a JSON API and an MCP server.')"
check "locale: no iOS claim (the Windows build runs Android devices only)" "$(is test "$(grep -ci 'ios' "$l")" -eq 0)"
check "locale: the mcp tag" "$(is has "$l" '  - mcp')"
check "locale: release notes of this version" "$(is has "$l" 'ReleaseNotesUrl: https://github.com/auto-mobile-oss/simee/releases/tag/v0.4.0')"

# A v prefix, a .sha256 file in shasum's format, an explicit URL and no release date.
printf '%s  simee-v0.5.0-rc.1-x86_64-pc-windows-msvc.zip\n' "$SHA" >"$work/zip.sha256"
mirror=https://example.com/dl/simee-v0.5.0-rc.1-x86_64-pc-windows-msvc.zip
"$tool" --version v0.5.0-rc.1 --sha256-file "$work/zip.sha256" --url "$mirror" --out "$work/b" >/dev/null
check "a v prefix and a .sha256 file" "$(is test $? -eq 0)"
i=$work/b/manifests/a/AutoMobileOSS/simee/0.5.0-rc.1/AutoMobileOSS.simee.installer.yaml
check "a prerelease keeps its version" "$(is test -f "$i")"
check "the given URL" "$(is has "$i" "    InstallerUrl: $mirror")"
check "the file's sha256" "$(is has "$i" "    InstallerSha256: $SHA")"
check "the zip's folder follows the version" "$(is has "$i" '  - RelativeFilePath: simee-v0.5.0-rc.1-x86_64-pc-windows-msvc\simee.exe')"
check "no release date unless given" "$(is test "$(grep -c ReleaseDate "$i")" -eq 0)"

# Another identifier lands under its own publisher's folder.
"$tool" --version 0.4.0 --sha256 "$sha" --id Kaeawc.Simee --out "$work/c" >/dev/null
check "--id moves the files" "$(is test -f "$work/c/manifests/k/Kaeawc/Simee/0.4.0/Kaeawc.Simee.installer.yaml")"
check "--id is the identifier" "$(is has "$work/c/manifests/k/Kaeawc/Simee/0.4.0/Kaeawc.Simee.yaml" 'PackageIdentifier: Kaeawc.Simee')"

# Refusals: status 2, a reason on stderr, nothing written.
refuses() { # description, args...
  local d=$1 err
  shift
  rm -rf "$work/r"
  err=$("$tool" --out "$work/r" "$@" 2>&1 >/dev/null)
  local st=$?
  check "refuses $d" "$(is test $st -eq 2 -a -n "$err" -a ! -e "$work/r")"
}
refuses "no version" --sha256 "$sha"
refuses "no sha256" --version 0.4.0
refuses "a short sha256" --version 0.4.0 --sha256 abc123
refuses "a non-hex sha256" --version 0.4.0 --sha256 "${sha%?}g"
refuses "both sha256 forms" --version 0.4.0 --sha256 "$sha" --sha256-file "$work/zip.sha256"
refuses "a missing .sha256 file" --version 0.4.0 --sha256-file "$work/nope.sha256"
refuses "a version that isn't one" --version 0.4 --sha256 "$sha"
refuses "a version with a path in it" --version '0.4.0/../x' --sha256 "$sha"
refuses "an http URL" --version 0.4.0 --sha256 "$sha" --url http://example.com/simee.zip
refuses "a URL that isn't a zip" --version 0.4.0 --sha256 "$sha" --url https://example.com/simee.msi
refuses "a bad release date" --version 0.4.0 --sha256 "$sha" --release-date 12/01/2026
refuses "a one-part identifier" --version 0.4.0 --sha256 "$sha" --id simee
refuses "an unknown flag" --version 0.4.0 --sha256 "$sha" --bogus
"$tool" --help >/dev/null
check "--help succeeds" "$(is test $? -eq 0)"

if [ "$fails" -gt 0 ]; then
  echo "$fails failed"
  exit 1
fi
echo "all passed"
