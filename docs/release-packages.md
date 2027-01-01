# Release packages

What [release.yml](../.github/workflows/release.yml)'s `desktop` jobs upload beside `build`'s CLI
archives (#2083), how each is signed, and the Homebrew, Scoop and winget changes that follow a release in
their own repositories. What a user does with them: [install.md](install.md).

Homebrew and Scoop install the desktop with the CLI, and `simee ui` opens it: it looks beside the
CLI (`<exe dir>/../simee.app`, `<exe dir>/../libexec/simee.app`), then in `/Applications` and
`~/Applications`. The app starts the `emu` of its own package, `<prefix>/libexec/emu` beside
`simee.app`, so it needs no `PATH`; without one there it takes the `emu` on the `PATH`.

## Assets

Per release, each with a `.sha256` in `shasum -a 256` format:

| Asset | Targets | Holds |
| --- | --- | --- |
| `simee-v<version>-<target>.tar.gz` / `.zip` | every target | the CLI, unchanged: `simee`, `emu`, `emulator/emu` (and `simee-desktop.exe` in the Windows zip, for Scoop, when the desktop job's Windows leg succeeds) |
| `simee-desktop-v<version>-<target>.tar.gz` | `aarch64-apple-darwin`, `x86_64-apple-darwin` | `simee.app/` at the root |
| `simee-desktop-v<version>-<target>.tar.gz` | `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` | `simee-desktop` at the root |
| `simee-desktop-v<version>-x86_64-pc-windows-msvc.zip` | Windows | `simee-desktop.exe` at the root |
| `simee-v<version>-<target>.dmg` | both macOS targets | `simee.app` and an `Applications` link (`scripts/release/make-dmg.sh`, `hdiutil -format UDZO`) |
| `install.sh`, `install.ps1` | macOS (Apple silicon) and Linux; Windows | the install line (`scripts/release/`, #3672): picks this host's CLI archive, checks its `.sha256`, installs per user and runs `simee setup`; release.yml's `install` job runs both on fresh runners before publishing ([install.md](install.md#the-install-line)) |
| `simee-v<version>-x86_64-pc-windows-msvc.msi` | Windows | per-user install of `simee.exe`, `emu.exe`, `emulator\emu.exe`, `simee-desktop.exe` ([simee.wxs](../packaging/windows/simee.wxs)) |

`simee.app` comes from `scripts/desktop-app.sh --target <target>`. The MSI is built with WiX
5.0.2 (`scripts/release/windows-msi.sh`, its package checked against a SHA-256), installs to `%LOCALAPPDATA%\Programs\simee`, adds that folder to the
user's `PATH` and a Start menu "simee" shortcut to the desktop, and keeps one `UpgradeCode`
(`78C2D2E8-1A76-4C69-8DC6-751D13301D15`, never change it) so `MajorUpgrade` replaces an older
install. MSI versions are numeric, so a prerelease `0.3.0-rc.1` installs as `0.3.0`; the final
`0.3.0` still replaces it because `MajorUpgrade` sets `AllowSameVersionUpgrades` (that setting
draws ICE61, a validation warning only `wix msi validate` reports: `wix build`, in
`scripts/release/windows-msi.sh`, runs no ICEs and refuses `-sice`).

OpenH264's x86_64 code is assembled with one nasm on Linux and Windows, in releases and in CI:
`scripts/ci/nasm.sh` names its version and the SHA-256 of nasm.us's source and Windows zip, and a
download that doesn't match stops the build. So a build needs nasm.us to answer. GitHub's runner
images (Xcode, MSVC, the linkers) aren't pinned; a run's log names the image version.

The desktop starts beside `build`; only `desktop-windows`, which packs the Windows zips and the MSI, waits for `build`'s signed
CLI. `github-release` attaches every desktop asset those jobs uploaded and prints a warning for each one missing.

A `workflow_dispatch` run of release.yml (a dry run on any branch) builds all of it and uploads it
as the `dist-<target>` (CLI) and `desktop-<target>` artifacts; a release also attaches it to the
GitHub release. That dry run is the real test of these jobs. A release pull request (`release/v*`) runs it
too; another pull request that changes `release.yml` or `scripts/release/` runs it without the Macs (#5627).

## Not built twice

A release pull request's dry run builds, starts and installs every file. The merge ships those files, and builds nothing, when
its source tree is the one the dry run built (`scripts/release/reuse-dry-run.sh`, from the `version` job): the run is release.yml's, green,
on the last commit of the pull request merged as this commit, from a `release/v<version>` branch of this repository. That last commit
contains the main it was merged into and has this commit's tree, so its merge with any earlier main, which is what the run built,
is this tree too: git shows it, not a note of the run. A tree covers every tracked file, the workflow and the lockfiles too; no
binary holds the commit's id. When main moved past the release branch before the merge, or anything can't be read, the release
builds as before, and the `version` job's log says why. Two things differ from a second build: signing secrets set after the dry run
aren't used (rerun the dry run first), and the files are as old as the dry run. GitHub keeps them 90 days and the
container image 7; with one of them gone, the release builds again. The client libraries are always built by the release itself (`clients`).

Not tried in a real release yet (2026-12-29): the choice was checked against v0.7.0's own merge on GitHub, whose dry run's files it
would have shipped, and with stand-ins for the cases that build again. Until a release has shipped this way, read the `version`
job's log and the files' names after the merge.

`github-release` checks each file against its `.sha256` before it attaches any, and stops at a file that has none.

## When a job fails

`publish` puts the crates on crates.io, and everything else a user can download follows it. It waits until every job that builds
or tries a part of the release has passed: `build`, `launch`, `install`, `package`, `desktop`, `desktop-windows`,
`desktop-launch`, `image` and `clients` (a pre-release doesn't wait for `clients`, which can't build one). `profile` is the
exception: without it the Linux `emu` is built the plain way, and the run warns. So a failed job leaves nothing published.

Press "Re-run failed jobs" on the run (or `gh run rerun <run> --failed`). GitHub repeats the failed jobs and the ones after them, `publish`
too; the jobs that passed keep their files. If the job fails for a reason in the code, fix it on main and release that:
until `publish` has run, the version isn't used up. A release that ships its dry run's files has only `clients` to wait for.

The same button is right when `publish` or a later job fails. `scripts/publish.sh` skips the crates that are already on
crates.io, `github-release` replaces the files of a release that exists, and jobs that passed don't run again.

## Container image

`image` (`oci-image.yml`) builds [packaging/oci](../packaging/oci/Dockerfile) from the Linux x86_64 archive on every
run that isn't skipped, dry runs included, boots an API 36 device in it on the runner's KVM, and keeps it for 7 days
as the run's `oci-image` artifact (`docker load -i simee-image.tar.gz`). The release waits for it.

`image-push` pushes that same image as `ghcr.io/auto-mobile-oss/simee:<version>` while the repository variable
`PUBLISH_OCI_IMAGE` is `true`, which it has been since 2026-12-28. v0.7.0's was the first. The package is public since
2026-12-29, so a new version's image is too. To test a published image as a user gets it, pulled with no sign-in:
`gh workflow run oci-image.yml -f published=0.7.0`. The image has no Google
package in it; [install.md](install.md#linux-a-container-image) says why.

The base image is pinned by digest in the Dockerfile. To move it to today's `ubuntu:24.04`, take the digest that
`docker buildx imagetools inspect ubuntu:24.04` prints.

## Client libraries

`clients` ([clients.sh](../scripts/release/clients.sh)) builds the Python client's wheel and source archive on every run that isn't
skipped, installs each into an empty environment and checks the Go module. In a release, once `client-install` has
installed the new release with both clients on clean machines:

- `client-python` uploads to [PyPI](https://pypi.org/project/simee/) by trusted publishing, with no token. The publisher
  on PyPI is repository `auto-mobile-oss/simee`, workflow `release.yml`, environment `pypi`. Before the project exists it is
  added as a pending publisher, which doesn't reserve the name.
- `client-go` puts the tag `clients/go/v<version>` on the release's commit and gets the module through Go's proxy.

`client-python` runs only while the repository variable `PUBLISH_PYPI` is `true`. Set it
(`gh variable set PUBLISH_PYPI --body true`) once the publisher and the environment exist; until then the job is skipped and
`clients` says so. If a release went out before that, set it all up, then rerun `clients` and what follows it in that release's run.

The environment `pypi` accepts only `main`, where a release's version change is merged. In a run for a `vX.Y.Z` tag pushed by hand,
`client-python` therefore fails before it uploads anything, and `clients` warns about it. To publish from such a run, allow the tag in
the environment, rerun `client-python`, then remove the tag from the environment again.

`publish` waits for `clients`, but no job of the main release needs `client-python` or `client-go`: when one of those fails, the
crates, the GitHub release and the image stay as they are, and "Re-run failed jobs" repeats it alone. Both jobs can be repeated after they went through. Both clients have the release's version.
Neither registry lets a version be replaced: a mistake needs a new release.
A pre-release goes out without the clients: Python writes 0.7.0-rc.1 as 0.7.0rc1, which `clients.sh` refuses.

## Web player

`player` builds the web player (`player/`), packs it with `player/pack.mjs`, and plays a recording with the tarball in two pages that
are copied out of the repository: one with React and Vite, one with neither (`player/consumer`). It does so on every run that
isn't skipped, and `publish` waits for it. The tarball is the run's `web-player` artifact for 7 days. It has the release's
version: `scripts/release.sh` writes it, and repo-rules checks that every file agrees.

`player-npm` publishes that same tarball as [`@simee/player`](https://www.npmjs.com/package/@simee/player), by npm's trusted
publishing: no token is stored, and npm adds the provenance. A pre-release gets the tag `next`. The job runs only while the repository
variable `PUBLISH_NPM` is `true`; until then it is skipped, and `player` says so. It can be rerun alone and after it went
through. npm doesn't take a version twice: a mistake needs a new release.

Setting it up, once. The npm organization `simee` exists since 2026-12-31.

1. npm accepts a trusted publisher only for a package that exists, so the first version is published by hand, signed in as an
   owner of the organization with two-factor authentication. Take the `web-player` artifact of a green run on `main`, and run
   `npm publish simee-player-<version>.tgz --access public`. This one version has no provenance.
2. Make the GitHub environment `npm`, and let it accept only `main`, as `pypi` does.
3. On npmjs.com, in the package's Settings, Trusted publishing, GitHub Actions: organization `auto-mobile-oss`, repository
   `simee`, workflow `release.yml`, environment `npm`, and allow `npm publish`. **npm drops a publisher that hasn't published within
   2 days**, so do this on the day of a release.
4. `gh variable set PUBLISH_NPM --body true`.
5. After the first release that went out this way, in Publishing access: "Require two-factor authentication and disallow tokens".

## Signing

Every signing step runs only when its secrets exist (repository secrets, read by the `build`
and `desktop` jobs). A missing secret prints a `::notice::` and the build goes on unsigned; it never fails.

macOS, `scripts/release/macos-sign.sh`:

| Secret | What |
| --- | --- |
| `APPLE_DEVELOPER_ID_P12` | base64 of the "Developer ID Application" certificate with its private key (`.p12`) |
| `APPLE_DEVELOPER_ID_P12_PASSWORD` | the `.p12`'s export password |
| `APPLE_NOTARY_KEY` | base64 of an App Store Connect API key (`AuthKey_<id>.p8`, Developer role) |
| `APPLE_NOTARY_KEY_ID` | that key's id |
| `APPLE_NOTARY_ISSUER_ID` | the key's issuer id |

With the certificate, `simee`, `emu`, the app's nested dylibs, `simee.app` and the `.dmg` are
signed with `codesign --options runtime --timestamp`. Entitlements:

- `emu`: [emu.entitlements](../packaging/macos/emu.entitlements), the hypervisor and
  `com.apple.security.cs.disable-library-validation`. The hardened runtime's library validation
  only loads code signed by Apple or by the same Team ID, and `emu` `dlopen`s the gfxstream
  renderer emu-sdk downloads on demand (`crates/emu-gfxstream/src/loader.rs`), which is neither.
  `scripts/hypervisor.entitlements` (the hypervisor alone) stays for ad-hoc and development
  builds, which have no hardened runtime.
- `simee.app`: [desktop.entitlements](../packaging/macos/desktop.entitlements), camera and
  microphone. The desktop needs no library-validation exception: on macOS it `dlopen`s only
  Apple-signed frameworks (CoreSimulator, SimulatorKit, AVFoundation's, the private frameworks
  `sim-coresim` names), draws with Metal, and its own dylibs (the iOS camera shims) are signed
  with the app's identity before the bundle.

With the notary key too, the app and the `.dmg` go through `notarytool submit --wait --timeout
20m` and are stapled, and the bare `simee` and `emu` are notarized in a zip (a bare binary can't
carry a ticket). The macOS desktop legs have 150 minutes for two submissions; `build`'s macOS legs
60. Without the certificate, `emu` stays ad-hoc signed with the hypervisor entitlement and
`simee.app` keeps `desktop-app.sh`'s ad-hoc signature.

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

## Homebrew formula

The tap, [`kaeawc/homebrew-tap`](https://github.com/kaeawc/homebrew-tap), is a separate repository
that release.yml does not update. Its `update-simee.yml` looks for a new release every hour,
rewrites the download section of `Formula/simee.rb` from the release's `.sha256` files, checks that
formula on macOS and Linux, and pushes it only if the check passes. The check upgrades from the
formula before it, installs afresh, compares every installed file with the release and verifies the
signatures.

The formula installs the desktop with the CLI from the release's desktop archive, as a `resource`
per platform and architecture, so the CLI tarball stays as it is. On macOS `simee.app` goes into the
keg's prefix (`Cellar/simee/<version>/simee.app`), the `<exe dir>/../simee.app` that `simee ui`
checks first, since the CLI runs from `libexec`. On Linux `simee-desktop` goes into `libexec` beside
`simee`.

Homebrew writes its own absolute path into the install name of every dylib in a keg and signs the
file again. In 0.5.1 and 0.6.0 that broke the signature of `simee.app`, which seals the camera shim's
dylibs, and failed for one of them whose header had no room. Two things keep the files as released:

- the formula says `preserve_rpath`, so Homebrew leaves install names that start with `@rpath` alone;
- every dylib simee ships has such a name. `scripts/release/macos-sign.sh` refuses any other, in
  dry runs too.

## Homebrew cask (optional)

For people who want the app in `/Applications`, the tap can also carry `Casks/simee-desktop.rb`
with the two `.dmg` hashes. It installs beside the formula (`simee ui` finds either copy, the
formula's first):

```ruby
cask "simee-desktop" do
  arch arm: "aarch64", intel: "x86_64"

  version "0.4.0"
  sha256 arm:   "<sha256 of simee-v0.4.0-aarch64-apple-darwin.dmg>",
         intel: "<sha256 of simee-v0.4.0-x86_64-apple-darwin.dmg>"

  url "https://github.com/auto-mobile-oss/simee/releases/download/v#{version}/simee-v#{version}-#{arch}-apple-darwin.dmg"
  name "simee"
  desc "Desktop window for iOS simulators and Android emulators"
  homepage "https://github.com/auto-mobile-oss/simee"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on macos: ">= :ventura"

  app "simee.app"

  # ~/Library/Application Support/simee is shared with the CLI (devices, recordings, the perf
  # store: crates/sim-core/src/state_dir.rs), so zap takes only the desktop's own files there:
  # its settings (desktop/src/settings.rs) and the copies it sets aside of a bad one.
  zap trash: [
    "~/Library/Application Support/simee/desktop.json",
    "~/Library/Application Support/simee/desktop.json.*.bak",
    "~/Library/Preferences/dev.simee.desktop.plist",
    "~/Library/Saved Application State/dev.simee.desktop.savedState",
  ]
end
```

While the app is unsigned the cask installs it quarantined, so the first launch asks as
[install.md](install.md#macos-the-disk-image) says.

## Scoop shortcut

The bucket, `kaeawc/scoop-simee`, is a separate repository too. The Windows CLI zip carries
`simee-desktop.exe` beside `simee.exe` and `emu.exe` (#2013); after the first release with the
desktop, change `bucket/simee.json` there:

```diff
-    "bin": ["simee.exe", "emu.exe"],
+    "bin": ["simee.exe", "emu.exe"],
+    "shortcuts": [["simee-desktop.exe", "simee"]],
```

`bin` stays as it is (the CLI and the emulator); `simee ui` finds `simee-desktop.exe` beside the
`simee.exe` that Scoop's shim runs. `shortcuts` adds a "simee" entry to the Start
menu that opens the desktop, and `scoop uninstall simee` removes it. `autoupdate` and `hash`
need no change: the zip keeps its name and layout, and the desktop is inside it. If the manifest
lists files in `bin` by a `simee-v$version-x86_64-pc-windows-msvc` subdirectory, the shortcut
target takes the same `extract_dir`-relative path as `simee.exe`.

`windows-install.yml` installs each release through the bucket's manifest on a fresh runner
(#2252). The bucket's update workflow writes `shortcuts` when the release zip carries
`simee-desktop.exe`; the check fails when the published manifest lacks it for such a zip. It
adds the entry to its own copy so the later steps still run.

## winget

Owner decision on #2013 (2026-12-08): winget installs the Windows CLI zip as a portable package,
one manifest set per release. MSIX and code signing wait until enterprise users or the Windows
desktop need them (MSIX's package identity would give notifications and a clean uninstall, but
needs a signed package; SmartScreen warns about an unsigned `simee.exe` either way).

**Not submitted yet** (owner decision, 2026-12-29): nothing goes to `microsoft/winget-pkgs` until the
Windows binaries are signed. 0.7.1's manifests passed `winget validate`, and a local-manifest install
and uninstall worked on a `windows-2025` runner ([run](https://github.com/auto-mobile-oss/simee/actions/runs/52685014867)).

`scripts/winget-manifest.sh` renders the three files winget-pkgs takes, from the release's
version and its `simee-v<version>-x86_64-pc-windows-msvc.zip` with that zip's `.sha256`:

```bash
gh release download v0.4.0 --repo auto-mobile-oss/simee \
  --pattern 'simee-v0.4.0-x86_64-pc-windows-msvc.zip.sha256'
scripts/winget-manifest.sh --version 0.4.0 \
  --sha256-file simee-v0.4.0-x86_64-pc-windows-msvc.zip.sha256 --release-date 2026-12-01
```

They land under `dist/winget/manifests/a/AutoMobileOSS/simee/0.4.0/` (`--out` moves the root):

| File | Holds |
| --- | --- |
| `AutoMobileOSS.simee.yaml` | the version manifest: identifier, version, `DefaultLocale: en-US` |
| `AutoMobileOSS.simee.installer.yaml` | `InstallerType: zip`, `NestedInstallerType: portable`, `simee.exe` and `emu.exe` inside the zip's `simee-v<version>-<target>` folder with the `simee` and `emu` aliases, the x64 URL and the uppercase sha256 |
| `AutoMobileOSS.simee.locale.en-US.yaml` | publisher, name, Apache-2.0, description, tags, the release's notes URL |

`--url` takes another location for the zip (the GitHub release's by default), `--sha256` a
digest instead of the file, `--id` another `Publisher.Package` identifier. Manifest schema
1.9.0. `scripts/test-winget-manifest.sh` checks the output and the inputs it refuses.

winget extracts the whole zip into its package folder and links the two aliases into its
`Links` folder on the `PATH`. `simee ui` resolves the `simee` link and finds `simee-desktop.exe`
beside the real `simee.exe`; a boot finds `emu` through its alias. winget's portable packages
make no Start menu shortcut: the desktop opens with `simee ui` (Scoop's bucket adds the shortcut).
`winget uninstall AutoMobileOSS.simee` removes the package folder and the links, but likely not
the emulator copy a boot leaves. Before starting `emu`, simee copies it to `emulator\emu.exe`
beside the `simee` it was started as (`stage_emulator_copy` in `crates/sim-android/src/lib.rs`,
so the stock emulator's gRPC run can't remove its advertisement). Started through winget's link,
that is `%LOCALAPPDATA%\Microsoft\WinGet\Links\emulator\emu.exe` (`%ProgramFiles%\WinGet\Links`
for a machine-scope install), a folder winget didn't create and doesn't remove. This is
unconfirmed until checked on a Windows host. After uninstalling, with no emulator running:

```powershell
Remove-Item -Recurse -Force "$env:LOCALAPPDATA\Microsoft\WinGet\Links\emulator"
```

Publishing a release by hand: render the files, check them with `winget validate --manifest
<dir>` on Windows, try them with `winget install --manifest <dir>` (after `winget settings
--enable LocalManifestFiles`), then open a pull request adding the folder to
`microsoft/winget-pkgs`. The first version goes through winget's manual review; later ones are
usually merged by its bots once validation passes. release.yml doesn't run the script yet:
rendering the files from the release's `.sha256` and opening the winget-pkgs pull request is
#2995, as is CI running the script's test (`scripts/check.sh` and `cargo xtask check` do).
