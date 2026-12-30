# simee

<img src="assets/brand/simee-mark.svg" alt="The simee mark: a cut emerald" align="right" height="96">

iOS simulators and Android emulators without Simulator.app or the SDK emulator: one Rust core, one
CLI, one JSON socket API and one desktop window for both platforms. Your existing tools keep
working, because each device looks like the stock one: `adb`, `adb emu`, `simctl` and test
harnesses drive it unchanged.

![The desktop window with iOS and Android devices](docs/desktop.png)

## Performance

Against the stock tools on the same host and day, medians of 3 or more. Each simee cell reads
Android / iOS: Android against the SDK emulator (QEMU), iOS against Simulator.app. ↗ opens a
row's benchmark, Android's first; its tooltip names the host, date and script, which creates and
deletes its own devices.

| Measure | simee, Android / iOS | Android emulator (QEMU), software graphics | Simulator.app | Source |
| --- | --- | --- | --- | --- |
| Cold boot, a new device | **9.5 s** / 18.6 s | 22.9 s | 18.5 s | [↗](docs/benchmarks.md#android-emu-against-the-sdk-emulator "Android: M3 Max, 2026-11-24, scripts/bench/android-boot.sh") [↗](docs/research/ios-site-measures.md#results "iOS: M3 Max, 2026-11-27, loaded host, no script yet") |
| Warm boot | **3.5 s** / 6.6 s | 17.1 s | 6.6 s | [↗](docs/benchmarks.md#android-emu-against-the-sdk-emulator "Android: M3 Max, 2026-11-24, scripts/bench/android-boot.sh") [↗](docs/research/ios-site-measures.md#results "iOS: M3 Max, 2026-11-27, loaded host, no script yet") |
| Peak memory of the process tree, warm (Android: RSS; iOS: `footprint`) | **2.09 GB** / 2.99 GB | 3.78 GB | 3.11 GB | [↗](docs/benchmarks.md#android-emu-against-the-sdk-emulator "Android: M3 Max, 2026-11-24, scripts/bench/android-boot.sh") [↗](docs/research/ios-site-measures.md#results "iOS: M3 Max, 2026-11-27, loaded host, no script yet") |
| Screenshot as a command, median, with `simee serve` running | **11.2 ms** / **13.9 ms** | 536.6 ms (`adb exec-out screencap`) | 479.0 ms (`simctl io screenshot`) | [↗](docs/benchmarks.md#screenshot-as-a-command-android "Android: M3 Max, 2026-12-29, simee 0.7.1, scripts/bench/android-command.sh") [↗](docs/benchmarks.md#screenshot-and-tap-as-a-command-ios "iOS: M3 Max, 2026-12-30, simee 0.7.1, scripts/bench/ios-command.sh") |
| Idle host CPU, of a core | **2.1%** / 13.6% (noisy) | 3.7% | **12.5%** (noisy) | [↗](docs/benchmarks.md#api-29-and-30-first-boots-and-idle-host-cpu "Android: M3 Max, 2026-11-26, scripts/bench/android-idle.sh") [↗](docs/research/ios-site-measures.md#results "iOS: M3 Max, 2026-11-27, loaded host, no script yet") |

Software graphics: the SDK emulator ran with no window and its default graphics. In 37.2.13.0 that
is drawing on the CPU, while emu drew on the Mac's GPU. For the boot, memory and idle rows no log of the
renderer was kept, so this is the likely case, not a recorded one; a rerun with `-gpu host` is due. The screenshot
command was measured both ways and took 537.0 ms with `-gpu host`
([#5426](https://github.com/auto-mobile-oss/simee/issues/5426)).

Bold marks the better of a
pair; a pair within 5% has none. A boot ends at `sys.boot_completed` on Android and when the boot
command returns on iOS. Android's peak is the largest sum of resident sizes (RSS) over the process tree while
the device boots. simee's 2.09 GB is likely too low: memory was read about once a second, which can miss the end of a warm
boot, where it grows fastest. A rerun is due ([#5426](https://github.com/auto-mobile-oss/simee/issues/5426)).
RSS counts a shared page in every process that maps it, so it is not memory per
device. iOS's figures are `footprint` summed over the device's process tree, which counts each
page once, so the two columns are not comparable; the per-device figure is the farm benchmark's
([#2718](https://github.com/auto-mobile-oss/simee/issues/2718)).

On iOS simee is level with Simulator.app, not ahead. Its 6.6 s warm boot matches Simulator.app
with its window open, but a headless `simctl` boot on a device set of its own takes 2.6 s. simee
couldn't use a custom device set when that was measured; it can now (`--set`), and its headless
boot hasn't been timed yet. The iOS
idle CPU was measured under high host load (1-minute load 28-60): read it as indicative only. The
screenshots are `simee screenshot` forwarded to `simee serve`; in its own process it takes 11.0 ms on
Android and 96.1 ms on iOS.

Android's idle CPU is API 30's; on API 29 it is 2.9% against 5.4%. Every row ran on an M3 Max: the
screenshots 2026-12-29 and 30 on a quiet host, the rest of Android 2026-11-24 to 26, of iOS 2026-11-27. `scripts/bench/run-all.sh --list` names the scripted benchmarks behind
the numbers on this page; the iOS boot, memory and idle rows have no script yet. The Android
comparison below is from SDK emulator 37.2.13.0 and is due a rerun ([#3271](https://github.com/auto-mobile-oss/simee/issues/3271)).

## Compared with the stock tools

### Android: emu against the SDK emulator

The same API 36 `google_apis` AVD (4 vCPU, 2 GB) under both, on one M3 Max, 2026-11-24, median
of 3 boots each. A cold boot is a new AVD's first; a warm boot is any later one, without a snapshot.
The SDK emulator's renderer wasn't recorded; by default 37.2.13.0 draws on the CPU
([#5426](https://github.com/auto-mobile-oss/simee/issues/5426)).

| | emu, on the Mac's GPU | SDK emulator, software graphics (likely) |
| --- | --- | --- |
| Cold boot, until `sys.boot_completed` | **9.5 s** | 22.9 s |
| Warm boot, until `sys.boot_completed` | **3.5 s** | 17.1 s |
| Warm boot, until `adb` sees the device | **1.6 s** | 8.5 s |
| Peak memory of the process tree, warm (Android: RSS; iOS: `footprint`) | **2.09 GB** | 3.78 GB |
| Java needed to provision an image | no | yes (`sdkmanager`) |

emu's 2.09 GB is likely too low, because the script could miss the end of a warm boot; a rerun is due
([#5426](https://github.com/auto-mobile-oss/simee/issues/5426)).

The SDK emulator restores a snapshot in 2.8 s; emu has no snapshots yet, and its warm boot is
within a second of that restore.

Guest code runs natively under both. Part of the gap may be the SDK emulator drawing on the CPU. The
rest is the emulator itself: an in-kernel interrupt controller, zero-copy disk and adb paths, and
memory that is committed only
when the guest touches it.

### Android on Linux with KVM

On an x86_64 Linux host with a usable `/dev/kvm`, emu runs x86_64 images on its own x86 board, in one
process, with no QEMU. Its boot time
and memory have no published numbers yet: only shared CI runners have measured them, which the
benchmark rules don't accept ([what is owed](docs/benchmarks-pending.md)).
Steps: [docs/install.md](docs/install.md#linux-android-with-kvm).

To boot x86_64 images faster, emu changes two bytes of Android's `/init`, in memory only:
[what changes and how to turn it off](docs/android.md#what-emu-changes-in-the-android-image).

### Android on Linux without KVM

Software mode, for cloud and CI machines with no `/dev/kvm` and no GPU: emu runs the guest on simee's own
x86-64 CPU, a translator in its own process, with no QEMU.
It is new. Races in Android's own code crash an app more often than on KVM
([#5377](https://github.com/auto-mobile-oss/simee/issues/5377)), and some work, such as random loads in a
large area of memory, is slower than in QEMU: [the limits](docs/android.md#limits-of-simees-own-cpu).
v0.6.0 was the last release that could run the guest in QEMU.

Its numbers against QEMU are [from shared hosted machines](docs/benchmarks.md#linux-without-kvm-simees-own-x86-64-cpu-and-patched-qemu-4841) only; a quiet host's are
[owed](docs/benchmarks-pending.md). These are QEMU's, with emu's
devices: the API 36 x86_64 image on a 4-vCPU Xeon VM with 8 GiB, 2026-11-26
([benchmarks](docs/benchmarks.md#android-software-mode-linux-without-kvm)).

| | v0.6.0's `emu`, guest in QEMU (since removed) | SDK emulator, `-accel off` |
| --- | --- | --- |
| Warm boot, until `sys.boot_completed`, median of 3 or more | **168 s** | 2302 s (1 of 3 never finished in 40 minutes) |
| Host CPU once idle | **0.75 cores** | 1.09 cores |
| Peak RSS, QEMU and emu | 3.29 GB | **3.12 GB** |
| Tap / screenshot through the API, median | **60.8 ms / 36.9 ms** | no display socket; its framework kept restarting |

The SDK emulator runs every vCPU on one translator thread, and emu's QEMU ran one per vCPU.
Everything is drawn on the CPU: the launcher drew about 7 frames a second there.

### iOS: simee against Simulator.app and `simctl`

| | simee | Simulator.app and `simctl` |
| --- | --- | --- |
| Booting a device | headless, no app window | opens Simulator.app, or `simctl boot` with no screen |
| Screenshot as a command, median | **13.9 ms** through `simee serve`, 96.1 ms alone | 479.0 ms (`simctl io screenshot`) |
| Tap as a command (40 ms of it the finger's hold), median | 57.4 ms through `simee serve`, 143.0 ms alone | `simctl` has no tap |
| Touch, keys, buttons, Digital Crown, Siri Remote | CLI and API | by hand in the window |
| Network conditions | per device, per host, live, no root | Network Link Conditioner: whole Mac, needs install |
| Audio | capture or mute one device, no driver | host output only |
| Processes, sockets, traffic per process | listed per device, signalable | Activity Monitor, across the whole Mac |
| App containers and preferences | browse, read, write, clear | find the path yourself |
| Core Animation overlays, memory warning, Face ID | scriptable | Debug menu, by hand |
| CarPlay display | attach, touch, screenshot | window only |

Every row on the left is a CLI command, an API method and a control in the desktop window.

How each number was measured, the `scripts/bench/` command that reruns it, and what has not been
measured yet: [docs/benchmarks.md](docs/benchmarks.md). The full comparison:
[docs/comparison.md](docs/comparison.md).

## Quick start

Install a release:

```bash
brew install kaeawc/tap/simee                 # macOS (Apple silicon) and Linux
```

```powershell
scoop bucket add simee https://github.com/kaeawc/scoop-simee
scoop install simee                           # Windows: Android devices only; the desktop too, as "simee" in the Start menu
```

There is also one install line per host, for your user, with no sudo
or administrator; each checks the download's SHA-256, then runs `simee setup`
([docs/install.md](docs/install.md#the-install-line)):

```bash
curl -fsSL https://github.com/auto-mobile-oss/simee/releases/latest/download/install.sh | sh   # macOS (Apple silicon), Linux
```

```powershell
irm https://github.com/auto-mobile-oss/simee/releases/latest/download/install.ps1 | iex          # Windows: Android devices only
```

`simee ui` opens the desktop window; if the install didn't include it, `simee ui` offers to
download it. Then `simee list` shows your devices (`simee devices` is the same command).

Or [build from source](docs/install.md#from-source) (`cargo install --locked simee simee-emu`), or download an archive from the
[releases](https://github.com/auto-mobile-oss/simee/releases): a `.dmg` for the desktop on macOS, an
`.msi` on Windows. They are not code-signed yet, so the first run asks:
[docs/install.md](docs/install.md).

Needs macOS on Apple silicon and, for iOS, Xcode with a simulator runtime; building from source
needs Rust (pinned in `rust-toolchain.toml`). `simee doctor` says what this Mac can run and why.

| | Apple silicon (M1 and later) | Intel |
| --- | --- | --- |
| iOS devices | Xcode 26 or 27 (macOS 15.6+) | planned ([#241](https://github.com/auto-mobile-oss/simee/issues/241)) |
| iOS audio capture and mute | macOS 14.2+ | planned |
| Android devices (`emu`) | macOS 15+; 4 KiB guest memory pages on macOS 26+ | planned ([#242](https://github.com/auto-mobile-oss/simee/issues/242)) |

Tested on macOS 26; the floors and their sources: [docs/development.md](docs/development.md#support-matrix).

```bash
cargo build && alias simee=target/debug/simee

simee list                                   # every iOS and Android device
simee boot "iPhone 17"                       # headless; waits until it has booted
simee screenshot booted out.png
simee tap booted 600 1300
```

No Xcode yet? `simee tooling setup --xcode 26.4` prints every command it would run and every license it
would accept, and asks once. Xcode comes from Apple through your browser, where you sign in yourself; simee checks and
installs the file, with no Homebrew: [docs/ios-versions.md](docs/ios-versions.md#a-new-mac). The whole path hasn't been tried on a clean Mac yet.

Android, with no Android Studio and no Java:

```bash
emu -provision 36 -tag google_apis            # platform-tools, the system image, the renderer
simee create Pixel --platform android --system-image 36   # API 36, google_apis, this host's ABI
simee boot Pixel
adb -s emulator-5554 shell                    # an ordinary emulator to every tool
```

On x86_64 Linux the image is x86_64, and `emu -provision` needs `curl` and `tar`.
adb isn't put on the `PATH`.

- With a usable `/dev/kvm`, the renderer's host libraries are all that is left to install:
  [the steps](docs/install.md#linux-android-with-kvm).
- Without one the guest runs in software mode, on simee's own CPU, and needs the same libraries. A few hosts can do
  neither: [which, and what to do](docs/install.md#hosts-that-cant-run-android). Boots take minutes, and
  `simee boot` waits up to 900 s: [the steps](docs/install.md#linux-android-in-software-mode).

To put emu behind tools that launch `emulator` themselves: `make shim`, then
`export ANDROID_HOME=~/.simee/sdk`.

## What it covers

Phones, tablets, foldables, watches, TVs, cars and headsets on both platforms, each with its own
inputs (hinge, rotary, D-pad, Digital Crown, Siri Remote, vehicle properties, XR head pose).
iOS's foldable is the iPhone Duo. The matrix and its gaps:
[docs/form-factors.md](docs/form-factors.md).

## Not yet

- iOS needs an Apple silicon Mac (Intel: [#241](https://github.com/auto-mobile-oss/simee/issues/241)). Android
  runs on Apple silicon (Intel: [#242](https://github.com/auto-mobile-oss/simee/issues/242)), and on x86_64 Linux
  (x86_64 images). Without KVM it is slow, and its CPU is new, and apps crash more often than on KVM (see above). arm64 Linux with KVM boots the board (a Linux
  guest, under KVM inside an emulated machine in CI), but no Android image has been booted on
  arm64 KVM hardware yet. KVM boots attach the renderer on software Vulkan (lavapipe), also
  unverified with a guest
  ([#54](https://github.com/auto-mobile-oss/simee/issues/54)).
- No whole-machine Android snapshots, so every boot is a full boot (`simee snapshot` saves apps, their data and settings).
- `emu` doesn't implement some of the SDK emulator's flags: `-snapshot`, `-dns-server`, `-http-proxy`,
  most `-feature` names, `-wifi-*`, and the ones that change what boots
  (`-initdata`, `-sdcard`, `-partition-size`, `-cache`, `-datadir`, `-encryption-key`). It refuses the ones that change
  what boots, naming each (`-simee-lenient-flags` ignores them with a warning instead), and ignores
  the rest with a warning on stderr; `-strict-flags` refuses all of them
  ([the table](docs/android.md#sdk-emulator-flags-3274)). Its gRPC service (`-grpc`) serves `streamAudio`,
  `injectAudio`, `getStatus`, `sendTouch`, `sendKey`, `getScreenshot` and `setVmState`; every other
  method answers UNIMPLEMENTED, so Android Studio's Running Devices still doesn't work.
- Under emu's defaults, played video shows solid green in simee's frame and streams on API 30 and 33 images, and on API 35 google_apis video playback restarts SurfaceFlinger ([#1542](https://github.com/auto-mobile-oss/simee/issues/1542)).
- AutoMobile drives simee's devices only through `adb`, `simctl` and its own daemon: with those taken
  away none of its harness tools run. Called directly, simee has a method for all but 4 of the 40
  Android tool calls in that harness and 3 of the 46 on iOS; most were run once, without reading the
  effect back ([the score and the gaps](docs/automobile-tool-matrix.md#harness-score)).
- iOS is tested on 27.2 only. Older versions worked when they were last run
  ([dates and results](docs/ios-versions.md)).
- Automotive images boot, but the car's cameras (EVS) and cluster display aren't modeled, and its microphone is untested. Without
  KVM, on a slow host, the car and audio services of the API 34 and 35 images can time out and take apps down
  ([details](docs/android.md#limits-of-simees-own-cpu)).
- Android XR headset images boot, but some of the SDK emulator's XR features have no equivalent
  ([which](docs/form-factors.md#known-gaps)).
- iOS microphone injection still needs a loopback audio device.
- Android system images below API 29 are refused with the reason; emu hasn't been brought up on
  them.
- Android guests reach the internet over IPv4 only (TCP, UDP, ping); no IPv6 or inbound port
  forwarding yet. IP fragments the guest sends are dropped, and DNS goes to the host's first
  resolver, not to a VPN's scoped one.

## Documentation

| | |
| --- | --- |
| [Comparison](docs/comparison.md) | what differs from the stock tools, and why |
| [Benchmarks](docs/benchmarks.md) | every published number and the command behind it |
| [CLI](docs/cli.md) and [API](docs/api.md) | commands and methods for both platforms |
| [MCP server](docs/mcp.md) | `simee mcp`: every method as a tool for an agent, with resources, tasks and a device view |
| [Client libraries](docs/clients.md) | typed Python and Go clients generated from the method table |
| [Debugging](docs/debugging.md) | the iOS debug surface, network shaping, audio, Android counters |
| [Desktop window](docs/desktop.md) | the window, its shortcuts and per-device controls |
| [Android backend](docs/android.md) | emu status, provisioning, performance notes |
| [Apps checked to launch](docs/launched-apps.md) | public Android apps, with version, image and command |
| [Architecture](docs/architecture.md) | layers, process model, design decisions |
| [Development](docs/development.md) | requirements, checks against real devices |

## Contributing

We don't take pull requests. [Open an issue](https://github.com/auto-mobile-oss/simee/issues/new/choose)
that describes the bug or idea; a maintainer reads it and decides. [CONTRIBUTING.md](CONTRIBUTING.md)
says what makes an issue quick to act on. Report a security problem privately: [SECURITY.md](SECURITY.md).

## License

Apache License 2.0. Copyright 2026 Jason Pearson. See [LICENSE](LICENSE).
