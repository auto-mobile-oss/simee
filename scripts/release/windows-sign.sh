#!/usr/bin/env bash
# Authenticode signing for release.yml's Windows build (Git Bash on the runner), skipped with a
# notice when its secrets are absent (docs/release-packages.md "Signing"):
#
#   scripts/release/windows-sign.sh <file>...    # .exe or .msi, signed in place
#
# Secrets, from the environment:
#   WINDOWS_CERT_PFX           base64 of the code-signing certificate and key (.pfx)
#   WINDOWS_CERT_PASSWORD      its password
#   WINDOWS_TIMESTAMP_URL      optional RFC 3161 timestamp server (default DigiCert's)
set -euo pipefail

if [[ $# -eq 0 ]]; then
  echo "usage: scripts/release/windows-sign.sh <file>..." >&2
  exit 2
fi
if [[ -z ${WINDOWS_CERT_PFX:-} ]]; then
  echo "::notice::WINDOWS_CERT_PFX is not set: $(basename "$1") and the rest ship unsigned (SmartScreen asks on first run)"
  exit 0
fi

# The newest Windows SDK's x64 signtool.
signtool=$(find "/c/Program Files (x86)/Windows Kits/10/bin" -path '*/x64/signtool.exe' 2>/dev/null | sort -V | tail -n 1)
if [[ -z $signtool ]]; then
  echo "windows-sign: no signtool.exe under the Windows 10 SDK" >&2
  exit 1
fi
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/simee-sign.XXXXXX")
trap 'rm -rf -- "$work"' EXIT
printf '%s' "$WINDOWS_CERT_PFX" | base64 --decode >"$work/cert.pfx"
"$signtool" sign /fd SHA256 /td SHA256 /tr "${WINDOWS_TIMESTAMP_URL:-http://timestamp.digicert.com}" \
  /f "$(cygpath -w "$work/cert.pfx")" /p "${WINDOWS_CERT_PASSWORD:-}" "$@"
"$signtool" verify /pa "$@"
