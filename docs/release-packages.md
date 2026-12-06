# Release packages

What [release.yml](../.github/workflows/release.yml)'s `build` job uploads beside the CLI
archives (#2083), how each is signed, and the Homebrew and Scoop changes that follow a release in
their own repositories. What a user does with them: [install.md](install.md).

## Assets

Per release, each with a `.sha256` in `shasum -a 256` format:

| Asset | Targets | Holds |
| --- | --- | --- |
| `simee-v<version>-<target>.tar.gz` / `.zip` | every target | the CLI, unchanged: `simee`, `emu`, `emulator/emu` (and `simee-desktop.exe` in the Windows zip, for Scoop) |
| `simee-desktop-v<version>-<target>.tar.gz` | `aarch64-apple-darwin`, `x86_64-apple-darwin` | `simee.app/` at the root |
| `simee-desktop-v<version>-x86_64-unknown-linux-gnu.tar.gz` | Linux x86_64 | `simee-desktop` at the root |
| `simee-desktop-v<version>-x86_64-pc-windows-msvc.zip` | Windows | `simee-desktop.exe` at the root |
| `simee-v<version>-<target>.dmg` | both macOS targets | `simee.app` and an `Applications` link (`scripts/release/make-dmg.sh`, `hdiutil -format UDZO`) |
| `simee-v<version>-x86_64-pc-windows-msvc.msi` | Windows | per-user install of `simee.exe`, `emu.exe`, `emulator\emu.exe`, `simee-desktop.exe` ([simee.wxs](../packaging/windows/simee.wxs)) |

`simee.app` comes from `scripts/desktop-app.sh --target <target>`. The MSI is built with WiX v5
(pinned in release.yml), installs to `%LOCALAPPDATA%\Programs\simee`, adds that folder to the
user's `PATH` and a Start menu "simee" shortcut to the desktop, and keeps one `UpgradeCode`
(`78C2D2E8-1A76-4C69-8DC6-751D13301D15`, never change it) so `MajorUpgrade` replaces an older
install. MSI versions are numeric, so a prerelease `0.3.0-rc.1` installs as `0.3.0`.

A `workflow_dispatch` run of release.yml (a dry run on any branch) builds all of it and uploads it
as the `dist-<target>` artifacts; a release also attaches it to the GitHub release.

## Signing

Every signing step runs only when its secrets exist (repository secrets, read by the `build`
job). A missing secret prints a `::notice::` and the build goes on unsigned; it never fails.

macOS, `scripts/release/macos-sign.sh`:

| Secret | What |
| --- | --- |
| `APPLE_DEVELOPER_ID_P12` | base64 of the "Developer ID Application" certificate with its private key (`.p12`) |
| `APPLE_DEVELOPER_ID_P12_PASSWORD` | the `.p12`'s export password |
| `APPLE_NOTARY_KEY` | base64 of an App Store Connect API key (`AuthKey_<id>.p8`, Developer role) |
| `APPLE_NOTARY_KEY_ID` | that key's id |
| `APPLE_NOTARY_ISSUER_ID` | the key's issuer id |

With the certificate, `simee`, `emu` (with `scripts/hypervisor.entitlements`), the app's nested
dylibs, `simee.app` (with [desktop.entitlements](../packaging/macos/desktop.entitlements): camera
and microphone) and the `.dmg` are signed with `codesign --options runtime --timestamp`. With the
notary key too, the app and the `.dmg` go through `notarytool submit --wait` and are stapled, and
the bare `simee` and `emu` are notarized in a zip (a bare binary can't carry a ticket). Without
the certificate, `emu` stays ad-hoc signed with the hypervisor entitlement and `simee.app` keeps
`desktop-app.sh`'s ad-hoc signature.

Windows, `scripts/release/windows-sign.sh` (signtool from the runner's Windows SDK, SHA-256 with
an RFC 3161 timestamp), over `simee.exe`, `emu.exe`, `simee-desktop.exe` before they are zipped,
then the `.msi`:

| Secret | What |
| --- | --- |
| `WINDOWS_CERT_PFX` | base64 of the code-signing certificate with its private key (`.pfx`) |
| `WINDOWS_CERT_PASSWORD` | its password |

The timestamp server defaults to DigiCert's; set `WINDOWS_TIMESTAMP_URL` in the step's
environment to change it. A certificate held in a cloud HSM (Azure Trusted Signing) instead of a
`.pfx` would replace this script's `signtool sign` with that service's action.

## Homebrew cask

The tap, `kaeawc/homebrew-tap`, is a separate repository that release.yml does not update. After
a release, add or bump `Casks/simee-desktop.rb` there with the two `.dmg` hashes (the `.sha256`
files' first field):

```ruby
cask "simee-desktop" do
  arch arm: "aarch64", intel: "x86_64"

  version "0.4.0"
  sha256 arm:   "<sha256 of simee-v0.4.0-aarch64-apple-darwin.dmg>",
         intel: "<sha256 of simee-v0.4.0-x86_64-apple-darwin.dmg>"

  url "https://github.com/kaeawc/simee/releases/download/v#{version}/simee-v#{version}-#{arch}-apple-darwin.dmg"
  name "simee"
  desc "Desktop window for iOS simulators and Android emulators"
  homepage "https://github.com/kaeawc/simee"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on macos: ">= :ventura"

  app "simee.app"

  zap trash: [
    "~/Library/Application Support/dev.simee.desktop",
    "~/Library/Preferences/dev.simee.desktop.plist",
    "~/Library/Saved Application State/dev.simee.desktop.savedState",
  ]
end
```

The formula `simee` (the CLI) and the cask install side by side. While the app is unsigned the
cask installs it quarantined, so the first launch asks as [install.md](install.md#macos-the-disk-image)
says. Check the `zap` paths against where the desktop really keeps its state before the first
cask lands.

## Scoop shortcut

The bucket, `kaeawc/scoop-simee`, is a separate repository too. The Windows CLI zip carries
`simee-desktop.exe` beside `simee.exe` and `emu.exe` (#2013); after the first release with the
desktop, change `bucket/simee.json` there:

```diff
-    "bin": ["simee.exe", "emu.exe"],
+    "bin": ["simee.exe", "emu.exe"],
+    "shortcuts": [["simee-desktop.exe", "simee"]],
```

`bin` stays as it is (the CLI and the emulator). `shortcuts` adds a "simee" entry to the Start
menu that opens the desktop, and `scoop uninstall simee` removes it. `autoupdate` and `hash`
need no change: the zip keeps its name and layout, and the desktop is inside it. If the manifest
lists files in `bin` by a `simee-v$version-x86_64-pc-windows-msvc` subdirectory, the shortcut
target takes the same `extract_dir`-relative path as `simee.exe`.
