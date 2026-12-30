#!/usr/bin/env bash
# Developer ID signing and notarization for release.yml's macOS builds, each step skipped with a
# notice when its secrets are absent (docs/release-packages.md "Signing"):
#
#   scripts/release/macos-sign.sh setup              # import the Developer ID certificate into a
#                                                    # temporary keychain; exports SIMEE_SIGN_IDENTITY
#   scripts/release/macos-sign.sh emu <path>         # the emulator: hypervisor entitlement (and,
#                                                    # with a Developer ID, no library validation)
#   scripts/release/macos-sign.sh binary <path>...   # other command-line binaries
#   scripts/release/macos-sign.sh app <simee.app>    # the bundle, its nested dylibs first
#   scripts/release/macos-sign.sh dmg <file.dmg>
#   scripts/release/macos-sign.sh notarize <file>... # submit and wait; a .dmg or .app is stapled,
#                                                    # anything else goes up in one zip
#   scripts/release/macos-sign.sh cleanup            # delete the temporary keychain
#
# `binary` and `app` first refuse a dylib whose install name isn't @rpath/...: Homebrew's formula keeps
# only those as released and rewrites any other, which breaks the signature around it. This check
# needs no secret, so every dry run makes it.
#
# Without a Developer ID (no APPLE_DEVELOPER_ID_P12) `emu` is ad-hoc signed with the hypervisor
# entitlement, as `make emu-dist` does, the app keeps desktop-app.sh's ad-hoc signature and the
# rest is left as built. Without the notary key notarization is skipped.
#
# Secrets, from the environment:
#   APPLE_DEVELOPER_ID_P12           base64 of the "Developer ID Application" certificate and key (.p12)
#   APPLE_DEVELOPER_ID_P12_PASSWORD  its export password
#   APPLE_NOTARY_KEY                 base64 of an App Store Connect API key (.p8)
#   APPLE_NOTARY_KEY_ID              that key's id
#   APPLE_NOTARY_ISSUER_ID           its issuer id
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
tmp_root=${RUNNER_TEMP:-${TMPDIR:-/tmp}}
keychain=$tmp_root/simee-signing.keychain-db
identity=${SIMEE_SIGN_IDENTITY:-}

notice() { echo "::notice::$*"; }

sign() {
  codesign --force --timestamp --options runtime --sign "$identity" "$@"
}

# Fails when one of the files is a dylib with another install name than @rpath/<name>.
check_names() {
  local file names bad=0
  for file in "$@"; do
    [[ $file == *.dylib ]] || continue
    # One line per architecture; the others name the file and end in a colon.
    names=$(otool -D "$file" | grep -v ':$' | sort -u)
    if [[ $names != @rpath/* || $names == *$'\n'* ]]; then
      echo "macos-sign: $file has the install name '$names': link it with -install_name @rpath/<file>" >&2
      bad=1
    fi
  done
  return "$bad"
}

cmd=${1:-}
[[ $# -gt 0 ]] && shift
case $cmd in
  setup)
    if [[ -z ${APPLE_DEVELOPER_ID_P12:-} ]]; then
      notice "APPLE_DEVELOPER_ID_P12 is not set: the macOS build ships unsigned (emu and simee.app ad-hoc signed)"
      exit 0
    fi
    password=$(openssl rand -hex 16)
    p12=$tmp_root/simee-developer-id.p12
    printf '%s' "$APPLE_DEVELOPER_ID_P12" | base64 --decode >"$p12"
    security create-keychain -p "$password" "$keychain"
    security set-keychain-settings -lut 21600 "$keychain"
    security unlock-keychain -p "$password" "$keychain"
    security import "$p12" -k "$keychain" -P "${APPLE_DEVELOPER_ID_P12_PASSWORD:-}" -T /usr/bin/codesign
    rm -f -- "$p12"
    security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$keychain" >/dev/null
    # Searched after the user's keychains, so codesign finds the identity by name.
    # shellcheck disable=SC2046
    security list-keychains -d user -s "$keychain" $(security list-keychains -d user | tr -d '"')
    found=$(security find-identity -v -p codesigning "$keychain" |
      sed -n 's/.*"\(Developer ID Application: .*\)"$/\1/p' | head -n 1)
    if [[ -z $found ]]; then
      echo "macos-sign: APPLE_DEVELOPER_ID_P12 holds no \"Developer ID Application\" identity" >&2
      exit 1
    fi
    echo "SIMEE_SIGN_IDENTITY=$found" >>"${GITHUB_ENV:-/dev/null}"
    echo "macos-sign: signing as $found"
    ;;
  emu)
    path=${1:?usage: macos-sign.sh emu <path>}
    if [[ -n $identity ]]; then
      # The hardened runtime's library validation would refuse the downloaded gfxstream
      # renderer: the release entitlements turn it off for emu alone.
      sign --entitlements "$root/packaging/macos/emu.entitlements" "$path"
    else
      codesign --sign - --force --entitlements "$root/scripts/hypervisor.entitlements" "$path"
    fi
    codesign --display --entitlements - "$path"
    ;;
  binary)
    check_names "$@"
    [[ -n $identity ]] || exit 0
    sign "$@"
    ;;
  app)
    app=${1:?usage: macos-sign.sh app <simee.app>}
    find "$app/Contents" -type f -name '*.dylib' -print0 | while IFS= read -r -d '' lib; do
      check_names "$lib"
    done
    [[ -n $identity ]] || exit 0
    # Nested code first, then the bundle, which seals them (no --deep: it would sign each
    # dylib with the app's entitlements).
    find "$app/Contents" -type f -name '*.dylib' -print0 | while IFS= read -r -d '' lib; do
      sign "$lib"
    done
    sign --entitlements "$root/packaging/macos/desktop.entitlements" "$app"
    codesign --verify --strict --deep --verbose=2 "$app"
    ;;
  dmg)
    dmg=${1:?usage: macos-sign.sh dmg <file.dmg>}
    [[ -n $identity ]] || exit 0
    codesign --force --timestamp --sign "$identity" "$dmg"
    ;;
  notarize)
    [[ $# -gt 0 ]] || {
      echo "usage: macos-sign.sh notarize <file>..." >&2
      exit 2
    }
    if [[ -z $identity ]]; then
      notice "no Developer ID: notarization skipped"
      exit 0
    fi
    if [[ -z ${APPLE_NOTARY_KEY:-} || -z ${APPLE_NOTARY_KEY_ID:-} || -z ${APPLE_NOTARY_ISSUER_ID:-} ]]; then
      notice "APPLE_NOTARY_KEY, APPLE_NOTARY_KEY_ID or APPLE_NOTARY_ISSUER_ID is not set: notarization skipped"
      exit 0
    fi
    work=$(mktemp -d "$tmp_root/simee-notary.XXXXXX")
    trap 'rm -rf -- "$work"' EXIT
    key=$work/AuthKey.p8
    printf '%s' "$APPLE_NOTARY_KEY" | base64 --decode >"$key"
    submit() {
      local out status
      out=$(xcrun notarytool submit "$1" --key "$key" --key-id "$APPLE_NOTARY_KEY_ID" \
        --issuer "$APPLE_NOTARY_ISSUER_ID" --wait --timeout 20m --output-format json)
      echo "$out"
      status=$(printf '%s' "$out" | plutil -extract status raw -o - - 2>/dev/null || true)
      if [[ $status != Accepted ]]; then
        id=$(printf '%s' "$out" | plutil -extract id raw -o - - 2>/dev/null || true)
        [[ -n $id ]] && xcrun notarytool log "$id" --key "$key" --key-id "$APPLE_NOTARY_KEY_ID" \
          --issuer "$APPLE_NOTARY_ISSUER_ID" || true
        echo "macos-sign: notarization of $1 ended $status" >&2
        exit 1
      fi
    }
    loose=()
    for f in "$@"; do
      case $f in
        *.dmg)
          submit "$f"
          xcrun stapler staple "$f"
          ;;
        *.app)
          ditto -c -k --keepParent "$f" "$work/$(basename "$f").zip"
          submit "$work/$(basename "$f").zip"
          xcrun stapler staple "$f"
          ;;
        *) loose+=("$f") ;;
      esac
    done
    # A bare binary can't carry a ticket; Gatekeeper looks it up online on first run.
    if [[ ${#loose[@]} -gt 0 ]]; then
      mkdir "$work/loose"
      cp -- "${loose[@]}" "$work/loose/"
      ditto -c -k "$work/loose" "$work/binaries.zip"
      submit "$work/binaries.zip"
    fi
    ;;
  cleanup)
    [[ -f $keychain ]] && security delete-keychain "$keychain"
    exit 0
    ;;
  *)
    sed -n '2,25p' "$0" >&2
    exit 2
    ;;
esac
