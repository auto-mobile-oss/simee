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
| Another folder | `--prefix DIR` or `SIMEE_INSTALL_DIR=DIR` | `-Prefix DIR` or `$env:SIMEE_INSTALL_DIR` |
| A given release | `--version 0.5.2` or `SIMEE_VERSION=0.5.2` | `-Version 0.5.2` or `$env:SIMEE_VERSION` |

Options reach a piped script like this:

```sh
curl -fsSL https://github.com/auto-mobile-oss/simee/releases/latest/download/install.sh | sh -s -- --no-setup
```

```powershell
& ([scriptblock]::Create((irm https://github.com/auto-mobile-oss/simee/releases/latest/download/install.ps1))) -NoSetup
```

Where simee keeps its own files once it runs, and how to move each, is in [api.md](api.md#transport) under "Directories".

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

The `user (kvm)` job of `.github/workflows/linux-x86-boot.yml` runs these `simee` commands on an Ubuntu 24.04
runner (`scripts/ci/x86-user-boot.sh`), with programs built from the tree and
`SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1` in place of the flag; its other jobs use `emu -provision` and
`emu -create-avd`. This exact list hasn't been timed on a fresh host.

- No `/dev/kvm` at all: turn on virtualization (VT-x or AMD-V) in the firmware and load the module
  (`sudo modprobe kvm_intel` or `kvm_amd`); a VM needs nested virtualization on its host. Where that
  isn't possible, use [software mode](#linux-android-in-software-mode).
- `emu` moves to software mode by itself when it can't use KVM, and says why. `-accel on`
  makes that an error instead. `-accel off` picks software mode even with KVM.
- `EMU_X86_BOARD=qemu` runs the guest in QEMU on KVM, as v0.5.1 did. It stays for one release, and needs
  [a QEMU](#in-qemu-instead).
- Frames are drawn on the CPU by simee's lavapipe. If `emu` says a library for it is missing it uses
  SwiftShader, which is slower; the packages are in
  [android.md](android.md#rendering-modes).
- With no display, `CI` set or `-no-window`, a phone boots at 540x960 and 30 Hz, as in software mode;
  `emu -avd NAME -profile full` keeps the AVD's own screen.
- Images need API 34 or newer. Of API 34's, `emu` refuses Automotive with the Play Store and older phone images, and says
  why ([android.md](android.md#api-34-on-x86-64-linux)). arm64 images are refused.
- arm64 Linux with KVM is a different board that no Android image has been booted on yet
  ([android.md](android.md#linux-hosts-with-kvm)).

## Linux: a container image

**No image is published yet.** The repository has the image's definition
([packaging/oci](../packaging/oci/Dockerfile), [#4245](https://github.com/auto-mobile-oss/simee/issues/4245)), and
you build it from a release archive. It is for x86_64 Linux hosts with KVM and holds `simee`, `emu` and the
libraries the renderer links to, on Ubuntu 24.04. It has no QEMU: `emu` runs the guest on its own x86 board. So it
needs an archive of the release after v0.5.1, or one that a run of release.yml or a build from main made.

It holds none of Google's packages either. platform-tools, the system image and Google's renderer come under the
[Android Software Development Kit License](https://developer.android.com/studio/terms), which each user accepts
for themselves and which doesn't let simee pass copies on, so the first start downloads them into your volume, and
only with `SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1`. Without it, that start stops and names the license.

```sh
# In the simee source tree, with the archive and its .sha256 in ./dist. Needs BuildKit, the default since Docker 23.
docker build -t simee:VERSION --build-context dist=dist \
  --build-arg ARCHIVE=simee-vVERSION-x86_64-unknown-linux-gnu.tar.gz packaging/oci

docker run -d --name simee --device /dev/kvm --group-add "$(stat -c %g /dev/kvm)" \
  --cap-drop ALL --security-opt no-new-privileges --stop-timeout 60 \
  -v simee-data:/data -e SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 simee:VERSION
docker logs -f simee                  # the first start downloads; then "simee API on /data/state/simee.sock"
docker exec simee simee create Pixel --platform android --system-image 36
docker exec simee simee boot Pixel
docker exec simee adb devices
```

| Flag | Why |
| --- | --- |
| `--device /dev/kvm` | The guest's CPU. Without it devices run on simee's own x86-64 CPU, which is [much slower](#linux-android-in-software-mode), and the log says so |
| `--group-add "$(stat -c %g /dev/kvm)"` | The image runs as uid 1000, not root, and `/dev/kvm` belongs to the host's `kvm` group |
| `-v simee-data:/data` | The SDK (`/data/sdk`), the AVDs (`/data/avd`), and simee's state with the MCP token (`/data/state`). A bind mount works too: its folder has to be writable by uid 1000 |
| `--stop-timeout 60` | `docker stop` ends the server, then each device in order. Docker kills whatever still runs after 10 s by default |

It needs no `--privileged` and no added capability. The container's command is one of:

- `serve` (the default): `simee serve`, the API on a socket inside the container, for `docker exec`.
- `mcp` with its flags: [the MCP server](mcp.md#over-http). Its authentication is the same as outside a container: a
  published port needs `--http 0.0.0.0:8377`, which simee refuses without TLS (or `--insecure-remote`), and refuses
  with `--no-auth`. Every request needs the token in `/data/state/mcp-token`. Add `-p 127.0.0.1:8377:8377` to keep
  the port on the host:

  ```sh
  docker run ... -p 127.0.0.1:8377:8377 simee:VERSION mcp --http 0.0.0.0:8377 --tls-self-signed
  docker exec simee cat /data/state/mcp-token              # the bearer token
  docker exec simee cat /data/state/mcp-tls-cert.pem       # the certificate for clients to trust, for https://localhost:8377/mcp
  ```

- any other command, such as `simee doctor` or `bash`, which runs as given and downloads nothing.

`SIMEE_PROVISION_API` (`36`) and `SIMEE_PROVISION_TAG` (`google_apis`) name the system image a start installs if the
volume lacks it. With `SIMEE_PROVISION_API=none` a start downloads nothing, for a volume that has an SDK already.

Limits:

- x86_64 (amd64) only: there is no arm64 image, and no Android image has been booted on arm64 KVM. What
  [KVM on Linux](#linux-android-with-kvm) says about images and rendering applies here.
- The host's kernel has to be Linux 4.13 or newer, and 5.16 or newer for `clock` to move the guest's time.
- `EMU_X86_BOARD=qemu`, the fallback to QEMU that stays for one release, can't work in this image: it has no QEMU,
  and `serve` and `mcp` stop at the start with it set.
- Without `/dev/kvm`, simee's own CPU needs memory it can run code from (`memfd_create`, `vm.memfd_noexec` 0 or 1), and
  a CPU with SSE4.2, POPCNT and CMPXCHG16B. Where a container policy or the host denies one, `emu` alone would turn to
  QEMU. Here `serve` and `mcp` stop at once with the reason, such as "this host doesn't let a program run code from a
  memfd", and download nothing. `simee boot` gives the same reason, then how to get a QEMU: that part isn't for this
  image. Pass `/dev/kvm`, or lift the restriction.
- `adb` and the emulator ports listen on the container's own loopback. Use `docker exec` or MCP; a host's `adb`
  can't reach the devices.
- One container per volume at a time.
- It has been run with Docker only, not with Podman or on Kubernetes.

The `Container image` workflow (`.github/workflows/oci-image.yml`) boots API 36 with these flags on a KVM runner,
for every release and every change to the image (`scripts/ci/oci-image.sh`).

## Linux: Android in software mode

This is for x86_64 hosts without a usable `/dev/kvm`; with one, follow
[the section above](#linux-android-with-kvm), which is much faster. arm64 AVDs are refused on x86_64, and
`emu -provision` picks `x86_64` on its own there.

**Booting needs no KVM, no GPU and no QEMU**: a cloud VM or CI machine works, only slowly. `emu` runs the guest on
simee's own x86-64 CPU, a translator inside its own process, and draws frames on the CPU. This is from the release
after v0.5.1, which still needs QEMU here, so until then install from main. The steps are the ones for KVM without
the `kvm` group. On Ubuntu 24.04:

```sh
sudo apt install build-essential curl \
  libx11-6 libxcb1 libpulse0 libgl1 libxkbfile1 libx11-xcb1      # a compiler, then what the renderer links to
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh   # Rust; open a new shell after it
cargo install --locked --git https://github.com/auto-mobile-oss/simee simee simee-emu
emu -accel-check                                                 # says what runs the guest, and why not KVM
emu -provision 36 -tag google_apis                               # platform-tools, the x86_64 image, the renderer
simee create Pixel --platform android --system-image 36
simee boot Pixel                                                 # takes minutes; the wait defaults to 900 s
export PATH=$HOME/Android/Sdk/platform-tools:$PATH               # provisioning doesn't put adb on the PATH
adb -s emulator-5554 shell
```

The `user (soft)` job of `.github/workflows/linux-x86-boot.yml` boots this way on an Ubuntu 24.04 runner with `/dev/kvm`
removed, through `simee tooling setup` in place of `emu -provision`. This exact list hasn't been timed on a fresh host.

What to know before you rely on it ([all of it](android.md#limits-of-simees-own-cpu)):

- **Three crashes are unexplained** ([#5377](https://github.com/auto-mobile-oss/simee/issues/5377)): in 345 rounds of
  continuous use the API 36 Play Store image crashed once in WebView, once in Google Maps and once in the garbage collector of
  Android's runtime, in the Google app. KVM beside it had no crash in 401 rounds, nor had API 36 `default` and Google TV on this CPU.
- **The API 35 image with 16 KB pages crashes now and then, on KVM too**: Android's own programs did in 5 of 18 first boots here
  and in 7 of 18 on KVM.
- **Automotive images of API 34 and 35 boot and draw, but on a slow host their car and audio services can time out** and take
  the launcher and other apps down ([#5402](https://github.com/auto-mobile-oss/simee/issues/5402)). Those limits can't be changed. QEMU
  doesn't run these images at all.
- **Some things are slower than in the QEMU that ran the guest before**: code that another process has run before, in a program
  that starts, random loads in a large area of memory, some interpreters, and starting programs from `adb shell`
  (`getprop`, `pm`, `dumpsys`). Boots, frames while scrolling, app starts, file transfers and installs are faster, and memory and idle
  CPU lower. The numbers are [from shared hosted machines](benchmarks.md#linux-without-kvm-simees-own-x86-64-cpu-and-patched-qemu-4841);
  a quiet host's are [owed](benchmarks-pending.md).
- **The console's `clock` changes and `profile start` don't work** without KVM.
- The host's CPU needs SSE4.2, POPCNT and CMPXCHG16B. On one without, `emu` says so and uses QEMU.
- `EMU_X86_BOARD=qemu` goes back to QEMU, for one release, as below.

### In QEMU instead

For a crash or a slowdown that QEMU doesn't have. Set the variable for every command, so export it:

```sh
export EMU_X86_BOARD=qemu
emu -provision 36 -tag google_apis     # fetches a QEMU too
emu -accel-check                       # says which QEMU runs the guest, and on what
simee boot Pixel
```

- With the variable set and no usable QEMU found, `emu -provision` fetches the prebuilt, patched QEMU 11.1.3 of
  auto-mobile-oss/qemu's release `simee-2026.12.24.1` (about 57 MB, SHA-256 checked against
  `crates/emu-sdk/qemu-pin.txt`) into `<sdk>/simee/qemu/`, and `emu` passes its `share/qemu` with `-L`. It needs x86_64
  Linux and glibc 2.35 or newer (Ubuntu 22.04's); on an older or musl host provisioning says so and the build below is
  the way. A download that fails is a warning: the image and the AVD are still made, and `emu -provision` again
  retries. `SIMEE_QEMU_BASE_URL` mirrors the download.
- **QEMU has to be 11.1 or newer.** Distro packages are older (Ubuntu 24.04 ships 8.2, and 6.2 panics this
  guest). To build one, run `export EMU_QEMU=$(scripts/qemu-build.sh)` in the simee source tree: it downloads the
  pinned release (SHA-256 checked), applies simee's patches and prints the binary's path. `scripts/qemu-deps.sh`
  checks the build's tools and libraries in a second and prints the exact `apt-get` line for what is
  missing.
- `emu` takes the QEMU that `EMU_QEMU` names, then a new enough `qemu-system-x86_64` on the `PATH`, then the one
  `emu -provision` installed. `simee` starts `emu`, so keep the variables exported in the shell that runs
  `simee boot`. Without `EMU_X86_BOARD=qemu` none of them is used.
- Without a QEMU that is new enough, `emu -avd` and `emu -accel-check` stop with a message that
  says how to get one, or which QEMU they found and that 11.1 is the minimum.

v0.5.1 always works this way without KVM, with no variable. There, build QEMU or let `emu -provision` fetch it. Build
v0.5.1 from source on Ubuntu 24.04 (`cargo install --locked simee simee-emu`): its archive has a `simee` that needs
glibc 2.43 and stops with ``version `GLIBC_2.43' not found``
([#4258](https://github.com/auto-mobile-oss/simee/issues/4258)); its `emu` runs. Its `emu -provision` also needs `unzip`.

QEMU was measured at 168 s for a boot to `sys.boot_completed` on an 8 GiB 4-vCPU Xeon VM (2026-11-26). The first boot of
a walk through v0.5.1's steps, on a clean Ubuntu 24.04 with 4 vCPUs and 4 GB (2026-12-15, for orientation only), took
7 min 34 s and left about 6.5 GB on the disk: 3.8 GB in `~/Android` (image and renderer), 1.0 GB for the AVD, 0.5 GB of
QEMU, 1 GB of Rust. The QEMU build needs a few GB more while it runs. Numbers are in
[benchmarks.md](benchmarks.md#android-software-mode-linux-without-kvm), the design in
[android.md](android.md#in-qemu).

## Linux: the desktop

Extract `simee-desktop` and run it. It needs Vulkan and xkbcommon at run time (Debian and
Ubuntu: `libvulkan1 libxkbcommon0`, and a Vulkan driver such as `mesa-vulkan-drivers`).

How releases are built, signed and published to Homebrew and Scoop:
[release-packages.md](release-packages.md).
