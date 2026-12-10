#!/usr/bin/env bash
# Renders a release's winget manifests (#2013): the version, installer and defaultLocale files of
# the Windows CLI zip, installed by winget as a portable package (InstallerType zip,
# NestedInstallerType portable: no installer, no signing). docs/release-packages.md "winget".
#
#   scripts/winget-manifest.sh --version 0.4.0 --sha256-file simee-v0.4.0-x86_64-pc-windows-msvc.zip.sha256
#   scripts/winget-manifest.sh --version 0.4.0 --sha256 <hex> [--url <zip URL>] [--out dist/winget]
#                              [--release-date YYYY-MM-DD] [--id AutoMobileOSS.simee]
#
# --url defaults to the GitHub release's zip; --sha256-file takes the release's `.sha256`
# (`shasum -a 256` format). The files land in winget-pkgs' layout under --out
# (manifests/<letter>/<Publisher>/<Package>/<version>/), and each path written is printed.
# Bad input exits 2 with a reason and writes nothing.
set -euo pipefail

manifest_version=1.9.0
repo=https://github.com/auto-mobile-oss/simee
target=x86_64-pc-windows-msvc

usage() {
  sed -n '2,13s/^# \{0,1\}//p' "$0"
}
die() {
  echo "winget-manifest: $*" >&2
  exit 2
}

version='' sha='' sha_file='' url='' out=dist/winget date='' id=AutoMobileOSS.simee
while [[ $# -gt 0 ]]; do
  case $1 in
    -h | --help)
      usage
      exit 0
      ;;
    --version | --sha256 | --sha256-file | --url | --out | --release-date | --id)
      [[ $# -ge 2 ]] || die "$1 needs a value"
      ;;
    *) die "unknown argument: $1 (see --help)" ;;
  esac
  case $1 in
    --version) version=$2 ;;
    --sha256) sha=$2 ;;
    --sha256-file) sha_file=$2 ;;
    --url) url=$2 ;;
    --out) out=$2 ;;
    --release-date) date=$2 ;;
    *) id=$2 ;;
  esac
  shift 2
done

version=${version#v}
[[ -n $version ]] || die "--version is required"
# SemVer as release.sh writes it: X.Y.Z with an optional prerelease. It also names a folder.
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$ ]] ||
  die "--version $version is not X.Y.Z or X.Y.Z-pre"

[[ -z $sha || -z $sha_file ]] || die "give --sha256 or --sha256-file, not both"
if [[ -n $sha_file ]]; then
  [[ -r $sha_file ]] || die "can't read $sha_file"
  read -r sha _ <"$sha_file" || true
fi
[[ -n $sha ]] || die "--sha256 or --sha256-file is required"
[[ $sha =~ ^[0-9A-Fa-f]{64}$ ]] || die "the sha256 is not 64 hex digits: $sha"
sha=$(tr '[:lower:]' '[:upper:]' <<<"$sha")

zip_dir=simee-v$version-$target
[[ -n $url ]] || url=$repo/releases/download/v$version/$zip_dir.zip
[[ $url =~ ^https://[^[:space:]]+\.zip$ ]] || die "--url must be an https URL of a .zip: $url"

[[ -z $date || $date =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]] || die "--release-date must be YYYY-MM-DD: $date"

# Publisher.Package, each part winget's identifier characters; the parts become folders.
[[ $id =~ ^[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$ ]] || die "--id must be Publisher.Package: $id"

letter=$(tr '[:upper:]' '[:lower:]' <<<"${id:0:1}")
dir=$out/manifests/$letter/${id//.//}/$version
mkdir -p "$dir"

header() { # manifest kind for the schema URL
  # shellcheck disable=SC2016 # a literal $schema, read by YAML editors
  printf '# yaml-language-server: $schema=https://aka.ms/winget-manifest.%s.%s.schema.json\n' "$1" "$manifest_version"
  printf '\nPackageIdentifier: %s\nPackageVersion: %s\n' "$id" "$version"
}
footer() { # ManifestType
  printf 'ManifestType: %s\nManifestVersion: %s\n' "$1" "$manifest_version"
}

{
  header version
  printf 'DefaultLocale: en-US\n'
  footer version
} >"$dir/$id.yaml"

# The zip holds one folder, simee-v<version>-<target>, as release.yml packs it. winget extracts it
# whole and links each alias to its file there: `simee ui` resolves the link to find
# simee-desktop.exe beside simee.exe, and boots find emu through the emu alias on the PATH.
{
  header installer
  cat <<EOF
InstallerType: zip
NestedInstallerType: portable
NestedInstallerFiles:
  - RelativeFilePath: $zip_dir\\simee.exe
    PortableCommandAlias: simee
  - RelativeFilePath: $zip_dir\\emu.exe
    PortableCommandAlias: emu
Commands:
  - simee
  - emu
EOF
  [[ -z $date ]] || printf 'ReleaseDate: %s\n' "$date"
  cat <<EOF
Installers:
  - Architecture: x64
    InstallerUrl: $url
    InstallerSha256: $sha
EOF
  footer installer
} >"$dir/$id.installer.yaml"

{
  header defaultLocale
  cat <<EOF
PackageLocale: en-US
Publisher: auto-mobile-oss
PublisherUrl: https://github.com/auto-mobile-oss
PublisherSupportUrl: $repo/issues
PackageName: simee
PackageUrl: $repo
License: Apache-2.0
LicenseUrl: $repo/blob/main/LICENSE
ShortDescription: Android emulator devices on Windows from one command-line tool, with its own Android emulator, a JSON API and an MCP server.
Moniker: simee
Tags:
  - android
  - android-emulator
  - emulator
  - mcp
  - mobile-testing
ReleaseNotesUrl: $repo/releases/tag/v$version
EOF
  footer defaultLocale
} >"$dir/$id.locale.en-US.yaml"

printf '%s\n' "$dir/$id.yaml" "$dir/$id.installer.yaml" "$dir/$id.locale.en-US.yaml"
