# Installing simee

Each [release](https://github.com/auto-mobile-oss/simee/releases) carries the command-line tools and the
desktop window for every host it supports. Every file has a `.sha256` beside it
(`shasum -a 256 -c <file>.sha256` checks it).

## The install line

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
| macOS, Apple silicon | `brew install kaeawc/tap/simee` | `simee-v<version>-aarch64-apple-darwin.tar.gz` (command line), `simee-v<version>-aarch64-apple-darwin.dmg` (desktop) |
| macOS, Intel | `simee-v<version>-x86_64-apple-darwin.tar.gz` | `simee-v<version>-x86_64-apple-darwin.dmg` (desktop) |
| Linux x86_64 | `brew install kaeawc/tap/simee` | `simee-v<version>-x86_64-unknown-linux-gnu.tar.gz`, `simee-desktop-v<version>-x86_64-unknown-linux-gnu.tar.gz` |
| Linux arm64 | `brew install kaeawc/tap/simee` | `simee-v<version>-aarch64-unknown-linux-gnu.tar.gz`, `simee-desktop-v<version>-aarch64-unknown-linux-gnu.tar.gz` |
| Windows x86_64 (Android only) | `scoop install simee` (and a "simee" Start menu entry) | `simee-v<version>-x86_64-pc-windows-msvc.zip`, or `simee-v<version>-x86_64-pc-windows-msvc.msi` |

`simee ui` looks for the desktop beside the CLI first (where a package that includes it puts it), then in
`/Applications` and `~/Applications` on macOS. The `simee-desktop-v<version>-<target>` archives
(`.tar.gz`, `.zip` on Windows) hold the desktop alone, at the archive's root: `simee.app` on
macOS, `simee-desktop` on Linux, `simee-desktop.exe` on Windows; you rarely need them by hand.

Reading an Android device's screen, acting on it and changing its settings need no JDK and no SDK `build-tools` or
platform on the host: the programs simee runs on the device for them are in the `simee` binary, already built. A JDK is
still needed to build a Gradle project (`build-app`, `host_test`), to install an `.aab` or `.apks` (bundletool), and to
change those two programs in a source checkout. `ui_updates` compiles its Compose agent on the host, with clang and lld.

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

macOS 14 and earlier also accept Control-click → **Open** in Finder. Homebrew's
copy (`brew install kaeawc/tap/simee`, opened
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
x86 board and **needs no QEMU**. v0.5.1 and older still need one here. On Ubuntu 24.04:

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
- `EMU_X86_BOARD=qemu`, or anything in `EMU_QEMU`, ends the start with an error: `emu` has no QEMU
  any more ([v0.6.0](#in-qemu-with-v060) was the last with one). Unset both.
- Frames are drawn on the CPU by simee's lavapipe. If `emu` says a library for it is missing it uses
  SwiftShader, which is slower; the packages are in
  [android.md](android.md#rendering-modes).
- With no display, `CI` set or `-no-window`, a phone boots at 540x960 and 30 Hz, as in software mode;
  `emu -avd NAME -profile full` keeps the AVD's own screen.
- Images need API 29 or newer ([android.md](android.md#api-29-to-33-on-x86-64-linux)). arm64 images are refused.
- arm64 Linux with KVM is a different board that has booted Android only in a nested VM, not on bare metal
  ([android.md](android.md#linux-hosts-with-kvm)).

## Linux: a container image

Each release from v0.7.0 on has an image, `ghcr.io/auto-mobile-oss/simee:VERSION` (`0.7.0`, say), which needs no
sign-in to pull. Name a version: there is no `latest` tag. It is for x86_64 Linux hosts with KVM and holds `simee`,
`emu` and the libraries the renderer links to, on Ubuntu 24.04. It has no QEMU: `emu` runs the guest on its own x86 board.

It holds none of Google's packages either. platform-tools, the system image and Google's renderer come under the
[Android Software Development Kit License](https://developer.android.com/studio/terms), which each user accepts
for themselves and which doesn't let simee pass copies on, so the first start downloads them into your volume, and
only with `SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1`. Without it, that start stops and names the license.

```sh
docker run -d --name simee --device /dev/kvm --group-add "$(stat -c %g /dev/kvm)" \
  --cap-drop ALL --security-opt no-new-privileges --stop-timeout 60 \
  -v simee-data:/data -e SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 \
  ghcr.io/auto-mobile-oss/simee:VERSION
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
  docker run ... -p 127.0.0.1:8377:8377 ghcr.io/auto-mobile-oss/simee:VERSION mcp --http 0.0.0.0:8377 --tls-self-signed
  docker exec simee cat /data/state/mcp-token              # the bearer token
  docker exec simee cat /data/state/mcp-tls-cert.pem       # the certificate for clients to trust, for https://localhost:8377/mcp
  ```

- any other command, such as `simee doctor` or `bash`, which runs as given and downloads nothing.

`SIMEE_PROVISION_API` (`36`) and `SIMEE_PROVISION_TAG` (`google_apis`) name the system image a start installs if the
volume lacks it. With `SIMEE_PROVISION_API=none` a start downloads nothing, for a volume that has an SDK already.

Limits:

- x86_64 (amd64) only: there is no arm64 image, and arm64 KVM hasn't been tried in a container. What
  [KVM on Linux](#linux-android-with-kvm) says about images and rendering applies here.
- The host's kernel has to be Linux 4.13 or newer, and 5.16 or newer for `clock` to move the guest's time.
- Without `/dev/kvm`, simee's own CPU needs memory it can run code from (`memfd_create`, `vm.memfd_noexec` 0 or 1), and
  a CPU with [the instructions it needs](#hosts-that-cant-run-android). Where a container policy or the host denies
  one, `serve` and `mcp` stop at once with the reason, and download nothing. Pass `/dev/kvm`, or lift the restriction.
- `adb` and the emulator ports listen on the container's own loopback. Use `docker exec` or MCP; a host's `adb`
  can't reach the devices.
- One container per volume at a time.
- It has been run with Docker only, not with Podman or on Kubernetes.

The `Container image` workflow (`.github/workflows/oci-image.yml`) boots API 36 with these flags on a KVM runner,
for every release and every change to the image (`scripts/ci/oci-image.sh`).

To build the image yourself ([packaging/oci](../packaging/oci/Dockerfile)), from the archive of v0.6.0 or newer, or one that a run
of release.yml or a build from main made:

```sh
# In the simee source tree, with the archive and its .sha256 in ./dist. Needs BuildKit, the default since Docker 23.
docker build -t simee:VERSION --build-context dist=dist \
  --build-arg ARCHIVE=simee-vVERSION-x86_64-unknown-linux-gnu.tar.gz packaging/oci
```

## Linux: Android in software mode

This is for x86_64 hosts without a usable `/dev/kvm`; with one, follow
[the section above](#linux-android-with-kvm), which is much faster. arm64 AVDs are refused on x86_64, and
`emu -provision` picks `x86_64` on its own there.

**Booting needs no KVM, no GPU and no QEMU**: a cloud VM or CI machine works, only slowly. `emu` runs the guest on
simee's own x86-64 CPU, a translator inside its own process, and draws frames on the CPU. v0.5.1 and older
still need a QEMU here. The steps are the ones for KVM without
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

- **Races in Android's own code crash an app more often than on KVM** ([#5377](https://github.com/auto-mobile-oss/simee/issues/5377)): in 345 rounds of
  continuous use the API 36 Play Store image crashed once in WebView, once in Google Maps and once in the garbage collector of
  Android's runtime, in the Google app. KVM beside it had no crash in 401 rounds, nor had API 36 `default` and Google TV on this CPU.
  The faults behind them have since been seen on KVM too.
- **The API 35 image with 16 KB pages crashes now and then, on KVM too**: Android's own programs did in 5 of 18 first boots here
  and in 7 of 18 on KVM.
- **Automotive images of API 34 and 35 boot and draw, but on a slow host their car and audio services can time out** and take
  the launcher and other apps down ([#5402](https://github.com/auto-mobile-oss/simee/issues/5402)): API 35 in 4 of 8 boots at first, and in none of 24 with a faster version of this CPU, on faster hosts. Those limits can't be changed.
- **Some things are slower than in the QEMU that ran the guest before v0.6.0**: code that another process has run before, in a program
  that starts, random loads in a large area of memory, some interpreters, and starting programs from `adb shell`
  (`getprop`, `pm`, `dumpsys`). Boots, frames while scrolling, app starts, file transfers and installs are faster, and memory and idle
  CPU lower. The numbers are [from shared hosted machines](benchmarks.md#linux-without-kvm-simees-own-x86-64-cpu-and-patched-qemu-4841);
  a quiet host's are [owed](benchmarks-pending.md).
- **It takes some 440 MiB more memory a device since it keeps 512 MiB of translated code and not 256**, for apps that open sooner. The numbers above are
  from before that. `simee boot --lower-memory yes`, or `SIMEE_LOWER_MEMORY=yes` for every start, has the
  old size. On a terminal `simee boot` asks when another device runs already ([more](api.md#less-memory-per-android-device-without-kvm)).
- **The console's `clock` changes and `profile start` don't work** without KVM.
- `EMU_X86_CPU=interpreter` runs the guest without translated code. It is for finding mistakes, not for use: a test kernel took
  about 47 s to its first program's line, against 1.0 s with translated code.

### Hosts that can't run Android

Without a usable `/dev/kvm`, simee's own CPU has to be able to run on the host. Where it can't, `emu` stops with both reasons
before it starts anything. Access to `/dev/kvm` is always a fix, and the fastest one
([how](#linux-android-with-kvm)). The others:

| What the host lacks | Without KVM, the fix |
| --- | --- |
| A CPU with SSE3, SSSE3, SSE4.1, SSE4.2, POPCNT and CMPXCHG16B | In a virtual machine, another CPU type for it: `host` or `x86-64-v2-AES` in Proxmox, whose `kvm64` type lacks some of them, or `host-passthrough` in libvirt. A real CPU without them can't run it |
| A system that lets a process run code from a memory file | `sysctl vm.memfd_noexec=0` (or 1), as root on the host. Nobody inside a container can set it. A security policy may refuse it too |

A host with none of these fixes stays on v0.6.0, the last version with QEMU. That v0.6.0 runs a guest on a virtual machine
with a CPU type such as `kvm64` follows from its code; it wasn't tried.

### In QEMU, with v0.6.0

```sh
cargo install --locked --git https://github.com/auto-mobile-oss/simee --tag v0.6.0 simee simee-emu
export EMU_X86_BOARD=qemu
emu -provision 36 -tag google_apis     # fetches a QEMU too
emu -accel-check                       # says which QEMU runs the guest, and on what
simee boot Pixel
```

[That version's docs/install.md](https://github.com/auto-mobile-oss/simee/blob/v0.6.0/docs/install.md#in-qemu-instead) has what it asks of
the host and how to build its QEMU. Unset `EMU_X86_BOARD` and `EMU_QEMU` before you go to a newer version, which refuses both.

QEMU was measured at 168 s for a boot to `sys.boot_completed` on an 8 GiB 4-vCPU Xeon VM (2026-11-26). Numbers are in
[benchmarks.md](benchmarks.md#android-software-mode-linux-without-kvm).

## Linux: the desktop

Extract `simee-desktop` and run it. It needs Vulkan and xkbcommon at run time (Debian and
Ubuntu: `libvulkan1 libxkbcommon0`, and a Vulkan driver such as `mesa-vulkan-drivers`).

How releases are built, signed and published to Homebrew and Scoop:
[release-packages.md](release-packages.md).
