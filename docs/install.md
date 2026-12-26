# Installing simee

Each [release](https://github.com/auto-mobile-oss/simee/releases) carries the command-line tools and the
desktop window for every host it supports. Every file has a `.sha256` beside it
(`shasum -a 256 -c <file>.sha256` checks it).

## The install line

Not yet available: v0.5.1, the latest release, carries no install scripts, so these URLs answer
404 until the next release. Until then, use [the packages and downloads](#packages-and-downloads).

One command per host installs the command line (`simee`, `emu`) for your user, with no sudo,
administrator, Gatekeeper or SmartScreen step:

```sh
curl -fsSL https://github.com/auto-mobile-oss/simee/releases/latest/download/install.sh | sh    # macOS (Apple silicon), Linux x86_64 and arm64
```

```powershell
irm https://github.com/auto-mobile-oss/simee/releases/latest/download/install.ps1 | iex           # Windows x86_64 (Android only)
```

Each script:

1. picks this host's archive and refuses a host with no build, saying why (Intel Macs:
   [#242](https://github.com/auto-mobile-oss/simee/issues/242); Windows on arm64:
   [#3671](https://github.com/auto-mobile-oss/simee/issues/3671); Linux with musl libc);
2. downloads it and its `.sha256` and stops before unpacking anything when they don't match;
3. installs into `~/.simee/bin` (macOS, Linux) or `%LOCALAPPDATA%\Programs\simee` (Windows, the
   MSI's folder: it refuses to overwrite an MSI install);
4. adds that folder to `PATH`: a line sourcing `~/.simee/bin/simee-env.sh` in `~/.profile`, and in
   `~/.bashrc` and `~/.zshrc` when you use or have them (fish: `conf.d/simee.fish`); on Windows,
   the user `PATH` in the registry. Open a new terminal to pick it up;
5. runs `simee setup`, which asks before it downloads anything, accepts a license or needs sudo.
   The script does none of those itself. A release without `setup` yet prints the next step instead.

On macOS curl sets no quarantine attribute, so the ad-hoc signed `emu` runs with no Open Anyway;
the script also clears one an archive carried and checks `emu` has the hypervisor entitlement.

| Option | `install.sh` | `install.ps1` |
| --- | --- | --- |
| Install only, no `simee setup` | `--no-setup` | `-NoSetup` |
| Leave `PATH` and the shell's files alone | `--no-modify-path` | `-NoModifyPath` |
| Another folder | `--prefix DIR` | `-Prefix DIR` |
| A given release | `--version 0.5.2` or `SIMEE_VERSION=0.5.2` | `-Version 0.5.2` or `$env:SIMEE_VERSION` |

Options reach a piped script like this:

```sh
curl -fsSL https://github.com/auto-mobile-oss/simee/releases/latest/download/install.sh | sh -s -- --no-setup
```

```powershell
& ([scriptblock]::Create((irm https://github.com/auto-mobile-oss/simee/releases/latest/download/install.ps1))) -NoSetup
```

To read a script before running it, download it and its `.sha256` from the
[release](https://github.com/auto-mobile-oss/simee/releases), check it, then run it (`sh install.sh`,
`powershell -ExecutionPolicy Bypass -File install.ps1`). To uninstall, delete the folder and the
line the script added to your shell's files (or the entry in the user `PATH`). Install one way per
host: the install line, Homebrew and Scoop each put their own `simee` on `PATH`. Every release
runs both scripts on fresh macOS, Linux x86_64 and arm64, and Windows runners before it publishes
(release.yml's `install` job), and a `.sha256` with one digit changed must make them fail.

## Packages and downloads

`simee ui` opens the desktop window. If the install didn't include it, `simee ui` asks, then
downloads the release's desktop archive (`simee ui --yes` skips the question). Scoop's zip carries
the desktop, so it also gets a "simee" Start menu entry:

```sh
brew install kaeawc/tap/simee && simee ui     # macOS (Apple silicon), Linux x86_64
scoop install simee && simee ui               # Windows
```

| Host | Install (command line `simee`, `emu`; the desktop where the package has it) | Other downloads |
| --- | --- | --- |
| macOS, Apple silicon | `brew install kaeawc/tap/simee` | `simee-v<version>-aarch64-apple-darwin.tar.gz` (command line), `simee-v<version>-aarch64-apple-darwin.dmg` (desktop), or `brew install --cask kaeawc/tap/simee-desktop` for the app in `/Applications` |
| macOS, Intel | `simee-v<version>-x86_64-apple-darwin.tar.gz` | `simee-v<version>-x86_64-apple-darwin.dmg` (desktop) |
| Linux x86_64 | `brew install kaeawc/tap/simee` | `simee-v<version>-x86_64-unknown-linux-gnu.tar.gz`, `simee-desktop-v<version>-x86_64-unknown-linux-gnu.tar.gz` |
| Linux arm64 | `brew install kaeawc/tap/simee` (the desktop: `simee ui` downloads it) | `simee-v<version>-aarch64-unknown-linux-gnu.tar.gz`, `simee-desktop-v<version>-aarch64-unknown-linux-gnu.tar.gz` |
| Windows x86_64 (Android only) | `scoop install simee` (and a "simee" Start menu entry) | `simee-v<version>-x86_64-pc-windows-msvc.zip`, or `simee-v<version>-x86_64-pc-windows-msvc.msi` |

`simee ui` looks for the desktop beside the CLI first (where a package that includes it puts it), then in
`/Applications` and `~/Applications` on macOS. The `simee-desktop-v<version>-<target>` archives
(`.tar.gz`, `.zip` on Windows) hold the desktop alone, at the archive's root: `simee.app` on
macOS, `simee-desktop` on Linux, `simee-desktop.exe` on Windows; you rarely need them by hand.

## From source

```sh
rustup update stable          # cargo install ignores rust-toolchain.toml; the workspace needs Rust 1.99 or newer
cargo install --locked simee simee-emu                                    # from crates.io
cargo install --locked --git https://github.com/auto-mobile-oss/simee simee simee-emu   # or from main
```

This installs the command line (`simee`, `emu`); `simee ui` then offers to download the desktop.
Each host needs a C toolchain first:

- macOS: the Xcode command line tools (`xcode-select --install`).
- Linux: a C and C++ compiler (Debian and Ubuntu: `build-essential`).
- Windows: the MSVC build tools (Visual Studio Build Tools, "Desktop development with C++").
  aws-lc's assembly comes prebuilt, so NASM, CMake, clang and Perl aren't needed.

## macOS: the disk image

Open the `.dmg` and drag `simee` onto the Applications folder beside it.

Releases are not yet signed with an Apple Developer ID or notarized, so the first launch is
blocked. On macOS 15 and later:

1. Open `simee` from Applications. macOS says it can't verify the developer; choose **Done**.
2. Open **System Settings → Privacy & Security**, scroll to Security, and choose **Open Anyway**
   beside the message about `simee`. Confirm with your password.
3. Open `simee` again and choose **Open**. macOS remembers the choice.

macOS 14 and earlier also accept Control-click → **Open** in Finder. A Homebrew cask install skips
none of this while the app is unsigned; the formula's copy (`brew install kaeawc/tap/simee`, opened
with `simee ui`) is not quarantined, so it opens without asking. The command-line `emu` from a tarball can need the same
Open Anyway the first time it runs (it is ad-hoc signed with the hypervisor entitlement), or
`xattr -d com.apple.quarantine emu` on the extracted file. [The install line](#the-install-line)
downloads with curl, which sets no quarantine, so its `emu` needs neither.

## macOS: the Android renderer

`emu -provision` and `simee tooling setup --platform android` install Google's gfxstream renderer (unless the SDK has the
stock emulator, whose copy serves) and simee's own build of it, 2 MB, which `emu` uses by default. Without simee's,
`emu` runs on Google's and says so. After an update of simee that names a newer build, get it with:

```sh
emu -provision-renderer
```

`export SIMEE_RENDERER_SOURCE=prebuilt` goes back to Google's ([details](android.md#the-forks-renderer-release-3098)).

## Windows: the installer

The `.msi` installs for the current user only, with no administrator prompt, into
`%LOCALAPPDATA%\Programs\simee`: `simee.exe`, `emu.exe`, `emulator\emu.exe` and
`simee-desktop.exe`. It adds that folder to your user `PATH` (open a new terminal to pick it up)
and a **simee** entry to the Start menu, which opens the desktop. A newer `.msi` replaces the
installed version; **Settings → Apps → Installed apps → simee → Uninstall** removes it, its
Start menu entry and its `PATH` entry. Uninstalling (the MSI or `scoop uninstall simee`) leaves
`%LOCALAPPDATA%\simee`, simee's state folder (your devices' records, recordings, the desktop's
settings): delete it by hand to remove everything. CI installs, opens and uninstalls each release
both ways on a fresh Windows runner ([development.md](development.md#developing-on-windows)).

The installer and the programs are not yet code-signed, so SmartScreen stops the first run with
"Windows protected your PC": choose **More info**, then **Run anyway**. The same applies to
`simee-desktop.exe` from a zip a browser downloaded. [`install.ps1`](#the-install-line) downloads
through PowerShell and clears the Mark of the Web from what it installs, so its `simee.exe` and
`emu.exe` start without asking.

Scoop installs the same programs from the zip; don't install both ways, or two `simee` folders
end up on `PATH`.

## Windows: the hypervisor

Installing needs no administrator; the Windows Hypervisor Platform does, once. It is the only
hypervisor Android emulators use on Windows now: Google retires AEHD on 2026-12-31 and the stock
emulator has not used HAXM since 36.2. `simee doctor` asks the platform itself, without
elevation, and reports one of four states (`hypervisor.whpx_state`):

| State | What it means | What to do |
| --- | --- | --- |
| `enabled` | a partition was created and deleted: a guest can run | nothing |
| `feature_off` | the optional feature is off | `simee tooling setup --platform android` |
| `restart_pending` | the feature is on, and the hypervisor starts at the next restart | restart, then run setup again |
| `firmware_off` | CPU virtualization is off in the firmware (UEFI or BIOS) | turn on Intel VT-x ("Intel Virtualization Technology") or AMD-V ("SVM Mode") in the firmware settings; in a VM, enable nested virtualization on its host. Windows can't change this |

`simee tooling setup --platform android` plans what the host lacks and asks once. When the
feature is off the plan has exactly one elevated step,
`Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All -NoRestart`, run
behind one UAC prompt that you approve (simee never elevates silently; declining stops the run
and changes nothing). The downloads (platform-tools and the x86_64 system image, API 36
google_apis unless `--api` and `--tag` say otherwise) run right after it, without waiting for the
restart. They need the Android SDK license: add `--accept-android-sdk-license` once you have
[read it](https://developer.android.com/studio/terms), or the run stops with `needs_license`. After the
downloads the run stops with `needs_restart`: simee never restarts the machine. After you restart, run the same command (or `tooling_setup` with the same `plan_token`): what is left runs
and what ran reads `already_done`.

Booting an Android guest on Windows isn't supported yet
([#2250](https://github.com/auto-mobile-oss/simee/issues/2250)): setup installs the packages, and
the boot follows. On arm64 Windows setup provisions nothing and says why: simee ships no arm64
Windows build of `emu` yet.

## Linux: Android with KVM

On an x86_64 host whose `/dev/kvm` your user can open, `emu` runs x86_64 Android images on its own
x86 board and **needs no QEMU**: `emu -provision` doesn't fetch one, and `EMU_QEMU` isn't used. This is
from the release after v0.5.1, which still needs QEMU here, so until then install from main, as
below. On Ubuntu 24.04:

```sh
sudo apt install build-essential curl \
  libx11-6 libxcb1 libpulse0 libgl1 libxkbfile1 libx11-xcb1      # a compiler, then what the renderer links to
sudo usermod -aG kvm $USER                                       # opens /dev/kvm to you; log out and in again after it
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh   # Rust; open a new shell after it
cargo install --locked --git https://github.com/auto-mobile-oss/simee simee simee-emu
emu -accel-check                                                 # says that KVM is usable, or what to fix
simee tooling setup --platform android --accept-android-sdk-license   # asks once: platform-tools, API 36 google_apis, the renderer
simee create Pixel --platform android --system-image 36
simee boot Pixel
export PATH=$HOME/Android/Sdk/platform-tools:$PATH               # setup doesn't put adb on the PATH
adb -s emulator-5554 shell
```

`--accept-android-sdk-license` accepts the
[Android Software Development Kit License](https://developer.android.com/studio/terms) for what setup
downloads, so read it first. On an SDK where nobody has accepted it, setup without the flag stops at the
first download and names the license.

The `user` job of `.github/workflows/linux-x86-boot.yml` runs these `simee` commands on an Ubuntu 24.04
runner (`scripts/ci/x86-user-boot.sh`), with programs built from the tree and
`SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1` in place of the flag; its other jobs use `emu -provision` and
`emu -create-avd`. This exact list hasn't been timed on a fresh host.

- No `/dev/kvm` at all: turn on virtualization (VT-x or AMD-V) in the firmware and load the module
  (`sudo modprobe kvm_intel` or `kvm_amd`); a VM needs nested virtualization on its host. Where that
  isn't possible, use [software mode](#linux-android-in-software-mode).
- `emu` moves to software mode by itself when it can't use KVM, and then asks for QEMU. `-accel on`
  makes that an error instead. `-accel off` runs QEMU's software translation even with KVM
  (`emu -provision 36 -accel off` fetches a QEMU for it).
- `EMU_X86_BOARD=qemu` runs the guest in QEMU on KVM, as v0.5.1 did. It stays for one release.
- Frames are drawn on the CPU by simee's lavapipe. If `emu` says a library for it is missing it uses
  SwiftShader, which is slower; the packages are in
  [android.md](android.md#rendering-modes).
- With no display, `CI` set or `-no-window`, a phone boots at 540x960 and 30 Hz, as in software mode;
  `emu -avd NAME -profile full` keeps the AVD's own screen.
- Images need API 35 or newer. Of API 34's, Automotive with Google APIs and google-xr boot; `emu` refuses the
  others and says why ([android.md](android.md#api-34-on-x86-64-linux)). arm64 images are refused.
- arm64 Linux with KVM is a different board that no Android image has been booted on yet
  ([android.md](android.md#linux-hosts-with-kvm)).

## Linux: Android in software mode

This is for x86_64 hosts without a usable `/dev/kvm`; with one, follow
[the section above](#linux-android-with-kvm). arm64 AVDs are refused on x86_64, and `emu -provision`
picks `x86_64` on its own there.

**Booting needs no KVM**: a cloud VM or CI machine with no `/dev/kvm` and no GPU works, only slowly
(below), in QEMU's software translation (TCG). This needs **QEMU 11.1 or newer** as
`qemu-system-x86_64`. Distro packages are older (Ubuntu 24.04 ships 8.2, and 6.2 panics this
guest), so build one with the script in the simee source tree: it downloads the pinned release
(SHA-256 checked), applies simee's patches and prints the binary's path. `scripts/qemu-deps.sh`
checks the build's tools and libraries in a second and prints the exact `apt-get` line for what is
missing; `scripts/bench/cloud-host.sh` runs it before its build rounds and exits 2, not 0, when QEMU
can't be had.

Instead of building, `emu -provision` fetches the prebuilt, patched QEMU 11.1.3 of auto-mobile-oss/qemu's
release `simee-2026.12.24.1` (about 57 MB, SHA-256 checked against `crates/emu-sdk/qemu-pin.txt`) into
`<sdk>/simee/qemu/`, when no usable QEMU is found; `emu` uses it when `EMU_QEMU` is unset and no new enough
QEMU is on the `PATH`, and passes its `share/qemu` with `-L`. It needs x86_64 Linux and glibc 2.35 or newer
(Ubuntu 22.04's); on an older or musl host provisioning says so and the build above is the way.
A download that fails is a warning: the image and the AVD are still made, and `emu -provision` again
retries. `SIMEE_QEMU_BASE_URL` mirrors the download. `emu -accel-check` points at both ways.

This is the whole path on a fresh Ubuntu 24.04 x86_64 host (4 vCPUs, 4 GB of RAM, no `/dev/kvm`),
as run on 2026-12-15 in a clean Ubuntu 24.04 chroot on a 4-vCPU VM (a different machine from the
benchmarks'; times are for orientation, not published numbers):

```sh
sudo apt install build-essential ninja-build python3-venv python3-tomli pkg-config \
  libglib2.0-dev libpixman-1-dev libslirp-dev curl git unzip    # Debian and Ubuntu; 30 s
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh   # Rust, 13 s; open a new shell after it
cargo install --locked simee simee-emu                           # 7 min; `simee` and `emu` in ~/.cargo/bin
git clone https://github.com/auto-mobile-oss/simee && cd simee   # 10 s; only for scripts/qemu-build.sh
export EMU_QEMU=$(scripts/qemu-build.sh)               # 4 min, cached under ~/.cache/simee/qemu
emu -accel-check                                       # says which QEMU runs the guest, and on what
emu -provision 36 -tag google_apis                     # 1 min: platform-tools, the x86_64 image (1.9 GB), the renderer
simee create Pixel --platform android --system-image 36
simee boot Pixel                                       # TCG boots take minutes; the wait defaults to 900 s
export PATH=$HOME/Android/Sdk/platform-tools:$PATH     # provisioning doesn't put adb on the PATH
adb -s emulator-5554 shell
```

- Build from source on Ubuntu 24.04: v0.5.1's archive has a `simee` that needs glibc 2.43 and stops
  with ``version `GLIBC_2.43' not found`` there
  ([#4258](https://github.com/auto-mobile-oss/simee/issues/4258)); its `emu` runs. `emu -provision`
  needs `curl` and `tar`, and in v0.5.1 `unzip`; `qemu-build.sh` needs `curl`.
- If you built QEMU, keep `EMU_QEMU` exported in the shell that runs `simee boot`: `simee` starts `emu`,
  and `emu` reads it. Without it `emu` takes a new enough `qemu-system-x86_64` on the `PATH`, then the one
  `emu -provision` installed. With KVM neither is used.
- Disk after the run above: `~/Android` 3.8 GB (image and renderer), the AVD in `~/.android` 1.0 GB, QEMU 0.5 GB, Rust
  1 GB: about 6.5 GB, and the QEMU build itself needs a few GB more while it runs.

Without a QEMU that is new enough, `emu -avd` and `emu -accel-check` stop with a message that
names this build script, or that says which QEMU it found and that 11.1 is the minimum. TCG is
slow (a boot to `sys.boot_completed` took 168 s on an 8 GiB 4-vCPU Xeon VM, 2026-11-26, and
frames are drawn on the CPU; the first boot of the run above, on 4 GB, took 7 min 34 s): numbers in
[benchmarks.md](benchmarks.md#android-software-mode-linux-without-kvm), design in
[android.md](android.md#software-mode-linux-without-kvm).

## Linux: the desktop

Extract `simee-desktop` and run it. It needs Vulkan and xkbcommon at run time (Debian and
Ubuntu: `libvulkan1 libxkbcommon0`, and a Vulkan driver such as `mesa-vulkan-drivers`).

How releases are built, signed and published to Homebrew and Scoop:
[release-packages.md](release-packages.md).
