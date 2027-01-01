# Benchmarks

Every number the README and [comparison.md](comparison.md) quote comes from this page. Each row
says what was run, on what, and when. The rules for keeping it current are in
[AGENTS.md](../AGENTS.md#benchmarks-and-public-docs).

## Reproducing a number

Most benchmarks below name the script that reproduces it, under `scripts/bench/`. Rows marked "no
script" have none, and so do these, which no script can rerun today: the iOS site measures
([research](research/ios-site-measures.md), #945), the "emu with GL" frame pacing rows (they need a
build from before the Vulkan-only renderer), and the Metal cold-cache and no-network-device idle
measures (see their sections for the commands used). Each script:

- takes `--help`, `--rounds N` (default 3; the tables report medians), `--quick` (one short round:
  a smoke test, not a number to publish) and `--out DIR`;
- creates the AVDs and simulators it uses and deletes them at the end (AVDs with
  `emu -delete-avd`, simulators by UDID); it never touches another device, never opens or quits
  Simulator.app, never runs `adb kill-server`, and stops only the processes it started;
- alternates simee and the stock tool from round to round where it compares them;
- records the host (model, CPU, macOS or Linux version, CPU count, memory, the 1-minute load
  average from `spectra load` when installed, else the kernel's) and simee's commit at the start
  and the end, writes every sample to `bench/results/<name>-<time>.json`, and prints the result
  as a Markdown table in the shape the sections below use.

A benchmark that creates an AVD says how (`AVD created fresh`): its first boot is a real first
boot, with `-no-golden` passed wherever `emu -create-avd` would otherwise start the AVD from a
settled golden userdata.

```bash
scripts/bench/run-all.sh --list                    # every benchmark, what it needs, its command
scripts/bench/run-all.sh --only android-boot       # one of them
scripts/bench/run-all.sh --kind host --quick       # the device-free ones, one short round each
```

Before/after rows compare two builds of simee: build the "before" commit into its own target
directory (`CARGO_TARGET_DIR=<dir> cargo build --release --bin simee --bin emu` in a checkout of that
commit; sign its `emu`) and pass it with `--baseline` (`--emu` for `android-reset.sh`); the
scripts then alternate the builds. Rows marked "no script" say why: their method isn't
recoverable from what was recorded, or they need something the repository doesn't hold.

emu's rows measured on a Mac (M3 Max) up to 2026-12-26 ran Google's prebuilt renderer (37.x), which was the default
there. Since then emu on Apple silicon loads simee's own build of it (#2102). The two haven't been compared
yet ([pending](benchmarks-pending.md)); `SIMEE_RENDERER_SOURCE=prebuilt` runs a script on Google's again.

emu's Android rows up to 2026-12-28 ran with `-disk-cache unsafe`, the default then: a guest's flush never waited for the drive.
Since then it does once a device's first boot is over (`auto`, #3273). The rows with a first boot, an `adb install` or a disk write in
them are due a rerun on a quiet host ([pending](benchmarks-pending.md)): the cold boots of
[API 36](#android-emu-against-the-sdk-emulator), [API 29 and 30's first boots](#api-29-and-30-first-boots-and-idle-host-cpu), the cold
boot of [software mode on KVM](#android-software-mode-on-kvm-githubs-x86_64-runner), and the first boots, installs and disk writes under
[shared hosted machines](#shared-hosted-machines). `SIMEE_DISK_CACHE=unsafe` runs a script the old way.

The SDK emulator's rows measured on a Mac before 2026-12-26 don't record which graphics it used, and most likely compare
its software graphics with emu on the host GPU ([which rows, and why](#which-graphics-the-sdk-emulator-used)).

| Benchmark | simee | Baseline (stock tool, unless it says simee) | Host, date | Reproduce |
| --- | --- | --- | --- | --- |
| [Android boot, API 36](#android-emu-against-the-sdk-emulator) | 9.5 s cold, 3.5 s warm, 2.09 GB ([likely too low](#android-emu-against-the-sdk-emulator)) | SDK emulator, likely [software graphics](#which-graphics-the-sdk-emulator-used), 22.9 s, 17.1 s, 3.78 GB | M3 Max, 2026-11-24 | `scripts/bench/android-boot.sh --snapshot` |
| [Android boot, API 29](#api-29-gles-over-the-goldfish-pipe) | 4.8 s warm | SDK emulator, [graphics not recorded](#which-graphics-the-sdk-emulator-used), 6.4 s | M3 Max, 2026-11-26 | `scripts/bench/android-boot.sh --image …android-29/default…` |
| [First boots and idle CPU, API 29/30](#api-29-and-30-first-boots-and-idle-host-cpu) | 2.9% / 2.1% of a core idle | SDK emulator, [graphics not recorded](#which-graphics-the-sdk-emulator-used), 5.4% / 3.7% | M3 Max, 2026-11-26 | `scripts/bench/android-idle.sh` |
| [Idle host CPU, the NAT](#idle-host-cpu) | 5.9% of a core | not measured | M3 Max, 2026-11-25 | `scripts/bench/android-net.sh --mode idle` |
| [NAT throughput](#idle-host-cpu) | 610 MB/s up, 2.1 GB/s down | not measured | M3 Max, 2026-11-25 | `scripts/bench/android-net.sh --mode throughput` |
| [Frame pacing](#frame-pacing) | 0% / 0% janky | SDK emulator with `-gpu host` 5.1% / 5.4%; by default, on software graphics, 91% / 36.8% | M3 Max, 2026-12-30 | `scripts/bench/android-frames.sh --device tablet\|phone` |
| [Idle host CPU, API 36](#api-36-idle-host-cpu) | 8.3% of a core | SDK emulator with `-gpu host` 18.7%; by default, on software graphics, 19.1% | M3 Max, 2026-12-30 | `scripts/bench/android-idle.sh --image system-images/android-36/google_apis/arm64-v8a` |
| [Software mode on KVM, API 36 x86_64](#android-software-mode-on-kvm-githubs-x86_64-runner) (emu on its QEMU board, not today's default) | 28.8 s cold, 16.6 s warm, 2.27 GB | SDK emulator 37.3.10 30.3 s, 19.2 s, 3.00 GB | GitHub `ubuntu-latest` VM (4-vCPU Xeon 8573C), 2026-11-27 | `EMU_X86_BOARD=qemu scripts/bench/android-boot.sh --image system-images/android-36/default/x86_64 --lcd 720x1280@320`, at tag v0.6.0 |
| [Software mode, CPU model](#android-software-mode-linux-without-kvm) (plain QEMU) | zygote 49.4 s | | 4-vCPU Xeon VM, 2026-11-26 | `scripts/bench/software-mode.sh --arms "tcg:…"`, at tag v0.6.0 |
| [Software mode, boot](#boot-to-sysboot_completed-with-emus-devices) (guest in QEMU, not today's default) | 168 s, 0.75 cores idle | SDK emulator `-accel off` 2302 s, 1.09 cores | 4-vCPU Xeon VM, 2026-11-26 | `scripts/bench/software-mode.sh --arms "emu stock"`, at tag v0.6.0 |
| [Software mode, `emu -avd`](#software-mode-through-emu--avd) (guest in QEMU, not today's default) | 161 s, tap 60.8 ms, screenshot 36.9 ms | SDK emulator unusable | 4-vCPU Xeon VM, 2026-11-26 | `android-frames.sh`, `api-steps.sh --android`, with `EMU_X86_BOARD=qemu`, at tag v0.6.0 |
| [Software mode, software-lite profile](#software-mode-a-smaller-screen-and-30-hz) (guest in QEMU, not today's default) | 0.53 cores idle, 2.01 cores swiping, p90 frame 200 ms | default profile 0.59, 2.43, 300 ms | 4-vCPU Xeon VM, 2026-11-28 | `scripts/bench/software-profile.sh --qemu <qemu-system-x86_64> --rounds 3 --arms "default lcd540 vsync30 lite shipped"`, at tag v0.6.0 (the software-lite numbers are the `shipped` arm) |
| [Cloud agent hosts](#cloud-agent-hosts) | fingerprints; Hive worker cold build 179 s, test run 173 s; software-mode runs not publishable yet | | Claude Code cloud session, 2026-11-30; Hive worker, 2026-11-28 and 2026-12-04 | `scripts/bench/cloud-host.sh`, `scripts/bench/cargo-host.sh` |
| [Android farm](#android-farm) | 8 settled in 266 s | not measured | not recorded, before 2026-11-24 | `scripts/bench/android-farm.sh` |
| [Device bundles](#android-device-bundles) | 1156 MB, 1.31 s export, 1.37 s import; the first of each after a boot 1.43 to 2.36 s | no stock tool | M3 Max, 2026-12-30, simee 0.7.1 | `scripts/bench/android-bundle.sh` |
| [Prototype spec to first frame, host ART](#prototypes-on-host-art-from-a-spec-to-the-first-frame-5729) | small app 235 ms, team chat 295 ms (the first start of all: 3.0 s, 3.2 s); a patch while it runs 6.4 ms, 45.3 ms | no stock tool | M3 Max, 2027-01-01 | `scripts/bench/prototype-frame.py --rounds 9 --cold-rounds 5 --patch …` |
| [iOS boot](#ios-simee-against-simctl) | 15.5 s first, 2.3 s later | `simctl` 18.9 s, 2.3 s | M3 Max, 2026-11-24 | `scripts/bench/ios-boot.sh` |
| [iOS farm, default and slim](#ios-simee-against-simctl) | slim: 8 of 8 in 392 s, 1158 MB | simee default profile: 5 of 8, 2176 MB | M3 Max, 2026-11-24 | `scripts/bench/ios-farm.sh` |
| [iOS settle, slim profile](#ios-simee-against-simctl) | 4 clones in 43 s | simee before: 229 s | M3 Max, 2026-11-26/27 | `scripts/bench/ios-settle.sh`, `ios-farm.sh` |
| [iOS slim profile, 62 or 74 jobs](#ios-the-slim-profiles-jobs-62-against-74) | 20.1 s settled | simee, 62-job profile: 33.2 s | M3 Max, 2026-11-27 | `scripts/bench/ios-settle.sh --baseline …` |
| [Time per automation step](#ios-simee-against-simctl) | tap 63.4 ms (60 ms hold, the old default), screenshot 24.5 ms | simee before: 137.5, 99.7 ms | M3 Max, 2026-11-26 | `scripts/bench/api-steps.sh` |
| [Android app lifecycle](#android-app-lifecycle-against-adb) | install 98.1 ms, launch 395 ms, terminate 19.9 ms, uninstall 25.5 ms | `adb`/`am`: 83.8, 383, 30.4, 41.8 ms | M3 Max, 2026-12-31 | `scripts/bench/android-lifecycle.py` |
| [`host_test` against `bazel test`](#host_test-on-host-art-against-bazel-test) | 19 tests 0.41 s, 126 tests 0.83 s, 17,073 tests 11.2 s | `bazel test` 0.74, 1.09, 6.21 s | M3 Max, 2026-12-31 | `scripts/bench/host-test.sh` |
| [iOS gestures](#ios-gestures) | swipe 324 ms, pinch 323 ms (both 300 ms gestures), 5-finger tap 59.6 ms | no stock tool | M3 Max, 2026-12-31 | `scripts/bench/ios-api.py --suite gestures` |
| [Screenshot and tap as a command, iOS](#screenshot-and-tap-as-a-command-ios) | screenshot 13.9 ms, tap 57.4 ms via `simee serve`; 96.1, 143.0 ms in its own process | `simctl io screenshot` 479.0 ms; no tap | M3 Max, 2026-12-30, simee 0.7.1 | `scripts/bench/ios-command.sh` |
| [Screenshot as a command, Android](#screenshot-as-a-command-android) | 11.2 ms via `simee serve`, 11.0 ms in its own process | SDK emulator, `adb exec-out screencap` 536.6 ms on software graphics, 537.0 ms with `-gpu host` | M3 Max, 2026-12-29, simee 0.7.1 | `scripts/bench/android-command.sh` |
| [Frame pacing, iOS](#frame-pacing-ios) | 7.5% janky (home-screen swipes, iPhone 17, iOS 27.2) | none: Xcode 27 ships no Simulator.app | M3 Max, 2026-12-07 | `scripts/bench/ios-frames.sh --rounds 5 --runs 3 --runtime com.apple.CoreSimulator.SimRuntime.iOS-27-2` |
| [HTTPS inspection, per request](#https-inspection-per-request) | new host, first byte 0.711 ms; open connection 40.3 us; 64 MiB at 1299 MB/s | direct 0.312 ms, 19.3 us, 4236 MB/s; tunnel (inspection off) 0.423 ms, 33.0 us, 3643 MB/s | M3 Max, 2026-12-07 | `scripts/bench/proxy-tls.sh --rounds 5` |
| [Emulator internals](#emulator-internals) | before/after rows | | various | see the section |
| [`launch` with and without restart](#launch-with-and-without-restart) | 17–136 ms | | M3 Max, 2026-11-27 | `scripts/bench/ios-api.py --suite launch` |
| [Per-call device lookup](#per-call-device-lookup-on-a-crowded-host) | 0.66 / 0.04 ms | simee before: 1.54 / 0.34 ms | M3 Max, 2026-11-26 | `ios-api.py --suite lookup` |
| [Android device resolution](#android-device-resolution) | exact name 0.14 ms, `booted` 0.39 ms (kept); one-shot call 6.7 ms | simee before: 0.25, 2.02 ms; 21 ms | 4-vCPU Xeon VM (Linux), 2026-11-28 | `scripts/bench/android-resolve.py --baseline …` |
| [Introspection](#introspection-processes-connections-kill-network_state) | 2.5–3.5 ms | `ps`/`lsof`/`kill`: 126–191 ms | M3 Max, 2026-11-27 | `ios-api.py --suite introspection` |
| [iPad pointer click](#ipad-pointer-click) | 408 ms later click | simee before: 3641 ms | M3 Max, 2026-11-27 | `ios-api.py --suite pointer` (timings) |
| [iOS input defaults](#ios-input-defaults) | tap 12.6 ms (10 ms hold; the default is 40 ms since 2026-12-24, not timed again), type 20 chars 121 ms | simee before: 64.5, 749 ms | M3 Max, 2026-11-27 | `ios-api.py --suite input` (timings) |
| [iOS app preferences](#ios-app-preferences) | read 0.11 ms | | M3 Max, 2026-11-27 | `ios-api.py --suite prefs` (reads) |
| [iOS memory tools](#ios-memory-tools) | `mem_vmmap` 0.60 s … `mem_leaks` 2.30 s | | M3 Max, 2026-11-27 | `ios-api.py --suite mem` |
| [An iOS app without a simulator](#ios-an-app-without-a-simulator-experimental) (`host-app`, experimental) | first frame 0.53 s, picture 2.71 s, 58 MB in all | simulator already booted (`simctl`): 0.45 s, 0.85 s, 2,745 MB | M3 Max, 2026-12-29 | `scripts/bench/ios-first-frame.sh --rounds 5` |
| [Desktop: Metal against wgpu](#desktop-runes-native-metal-backend-against-wgpu) | | | M3 Max, 2026-11-27 | no script (below) |
| [CLI cold start](#cli-cold-start) | forwarded `screenshot` 4.66 ms, `--version` 3.48 ms | simee before: 6.62, 3.56 ms | Linux VM (cloud), 4-vCPU Xeon, 2026-12-10 | `scripts/bench/cli-start.sh --rounds 5 --runs 30 --baseline …` |
| [MCP server](#mcp-server) | 1 crate | `rmcp`: 75 crates, 41 s build | Linux VM, 2026-11-26 | `scripts/bench/mcp-build.sh` |
| [MCP idle subscription](#mcp-idle-subscription) | 1 wake-up a second, 0 ms CPU in 10 s | simee before: 98.5 wake-ups a second, 40 ms | 4-vCPU Xeon VM, 2026-11-27 | `cargo test --release -p simee-mcp idle_subscription -- --ignored --nocapture` |
| [Build times](#build-times-local) | 74–77 CPU s | simee before: 131–136 | Apple silicon, 2026-11-26 | `scripts/bench/build-times.sh` |

## Android: emu against the SDK emulator

One API 36 `google_apis` arm64 AVD (4 vCPU, 2 GB) on an M3 Max (macOS 26.6.2), 2026-11-24, SDK
emulator 37.2.13.0. This is the boot table's AVD only: the idle CPU rows use API 29 and 30 AVDs at
720x1280, and frame pacing uses its own phone and tablet AVDs (each section says which). Medians of 3 boots of each kind; host load average 3–5 during the boots.
These runs predate emu's Vulkan-only renderer (2026-11-25), which shortened a phone's warm boot
and lowered its peak memory on another AVD ([internals](#emulator-internals)); this table is due
a rerun with it. It is also older than a month on 2026-12-24 (AGENTS.md's rerun rule) and than the
stock release now in use on Linux (37.3.10); the rerun is #3271, and nothing here is re-dated until
it runs. The SDK emulator ran with `-no-window` and no `-gpu`, so most likely on
[software graphics](#which-graphics-the-sdk-emulator-used); emu used the host GPU.

- **Cold:** a new AVD's first boot (no userdata yet: emu formats and encrypts `/data`).
- **Warm:** a later boot of the same AVD. The SDK emulator runs with `-no-snapshot-load`; emu
  has no snapshots, so both do a full boot.
- **Snapshot:** the SDK emulator restoring its quickboot snapshot, for reference.

```bash
scripts/bench/android-boot.sh --snapshot          # new AVD per round: cold and warm, both tools, stock's snapshot
scripts/android-bench.sh <label> <avd> emu|stock [-no-snapshot-load]   # one boot, one result line
```

| Measure | emu | SDK emulator | Ratio |
| --- | --- | --- | --- |
| Cold: launch until `sys.boot_completed` | 9.5 s | 22.9 s | 2.4× faster |
| Cold: launch until `adb` lists the device | 5.2 s | 14.9 s | 2.9× faster |
| Cold: peak RSS, process tree | 3764 MB | 4988 MB | 25% less |
| Warm: launch until `sys.boot_completed` | 3.5 s | 17.1 s | 4.9× faster |
| Warm: launch until `adb` lists the device | 1.6 s | 8.5 s | 5.3× faster |
| Warm: peak RSS, process tree | 2090 MB | 3780 MB | 45% less |
| Snapshot restore until `sys.boot_completed` | none | 2.8 s | |
| `adb shell echo`, warm | 0.02 s | 0.03 s | equal |
| Guest CPU, 100k shell loop, warm | 0.22 s | 0.36 s | |
| Guest CPU, 4× md5, warm | 0.43 s | 0.59 s | |

emu's 2090 MB on a warm boot is likely too low, and a rerun is due (#5426). The script read memory about once a second and not at
the end of the boot, and emu's grows fastest just before the end. Since simee#6193 it reads it once more when the boot ends. The
SDK emulator was read the same way; how much its figures miss wasn't checked.

Peak RSS is the largest sum of resident sizes over the process tree during the boot. RSS counts a
shared page in every process that maps it, so these rows are not memory per device; a figure that
counts each page once is `footprint`, which the farm table below is due to publish (#2718).

These replace the 2026-11-22 run, whose 1.67 GB peak memory for emu (against 5.09 GB) did not
hold up when remeasured.

### Which graphics the SDK emulator used

The SDK emulator's rows measured on a Mac up to 2026-12-26 don't record which
graphics it used, and most likely compare its software graphics with emu on the host GPU ([#5426](https://github.com/auto-mobile-oss/simee/issues/5426)).
None of the recorded commands passes `-gpu`. Without it, 37.2.13.0 picks lavapipe and SwANGLE, which draw on the CPU: on
API 36 with or without a window, and on API 30 without one (its log, one boot each on an M3 Max, 2026-12-26; API 29
wasn't checked). With `-gpu host` it uses the Mac's GPU. Measured both
ways so far, each run's log naming the renderer: [the screenshot command](#screenshot-as-a-command-android) (2026-12-29), where the
graphics made no difference, and [frame pacing](#frame-pacing) and [API 36's idle CPU](#api-36-idle-host-cpu) (2026-12-30). The boot table
above and the API 29 and 30 rows still wait for that.

### API 29 (GLES over the goldfish pipe)

One API 29 `default` arm64 AVD (2 GB, 720x1280), same host (Apple silicon Mac, 16 CPUs, macOS
26.6), 2026-11-26, SDK emulator 37.2.13.0. Warm boots (the AVD had booted before under both),
medians of 3, emu and stock alternating; host load average 21–30 during the runs. The SDK emulator had no
`-gpu`, and [which graphics it used](#which-graphics-the-sdk-emulator-used) wasn't recorded.

```bash
scripts/bench/android-boot.sh --image system-images/android-29/default/arm64-v8a --lcd 720x1280@320
PORT=5610 scripts/android-bench.sh a29-emu-N <avd> emu        # the single boots it runs
PORT=5612 scripts/android-bench.sh a29-stock-N <avd> stock
```

| Measure | emu | SDK emulator | Ratio |
| --- | --- | --- | --- |
| Warm: launch until `sys.boot_completed` | 4.8 s | 6.4 s | 1.3× faster |
| Warm: launch until `adb` lists the device | 2.4 s | 3.5 s | 1.5× faster |
| Warm: peak RSS, process tree | 1596 MB | 1692 MB | 6% less |
| Guest CPU, 100k shell loop, warm | 0.29 s | 0.59 s | |
| Guest CPU, 4× md5, warm | 0.43 s | 0.94 s | |

First boots (`-wipe-data`) and warm boots of one API 29 `default` AVD under emu by host GLES
backend (#94), same host, 2026-11-26, rounds of first boot, warm boot, warm boot on SwiftShader,
3 rounds; host load average 10–14. Seconds from launch until `sys.boot_completed` and until the
launcher has focus (`dumpsys window`), polled once a second, so whole seconds. On Metal a first
boot never reaches the launcher (1 of 1 that day, 4 of 4 earlier: the renderer fault in
[android.md](android.md#performance-notes)); emu now runs a first boot on SwiftShader. Not yet
compared with stock's first boot.

```bash
scripts/bench/android-idle.sh --arms "emu emu:ANGLE_DEFAULT_PLATFORM=metal" --launcher --window 0          # first boots
scripts/bench/android-idle.sh --warm --arms "emu emu:ANGLE_DEFAULT_PLATFORM=swiftshader" --launcher --window 0  # warm
```

By hand, as these rows were run:

```bash
target/release/emu -avd <avd> -port 5620 -wipe-data   # first boot; without -wipe-data: warm
ANGLE_DEFAULT_PLATFORM=swiftshader target/release/emu -avd <avd> -port 5620   # warm, SwiftShader
# then once a second: adb -s emulator-5620 shell getprop sys.boot_completed, and
# adb -s emulator-5620 shell dumpsys window | grep mCurrentFocus (Launcher)
```

| Boot | Host GLES | `sys.boot_completed`, median (runs) | Launcher, median (runs) |
| --- | --- | --- | --- |
| First | ANGLE on SwiftShader (emu's default) | 4 s (4, 3, 4) | 4 s (4, 4, 5) |
| First | ANGLE on Metal | 9 s (1 run) | never (watchdog restarts) |
| Warm | ANGLE on Metal (emu's default) | 5 s (4, 5, 7) | 6 s (6, 5, 7) |
| Warm | ANGLE on SwiftShader | 4 s (4, 3, 4) | 4 s (4, 4, 5) |

### API 29 and 30: first boots and idle host CPU

One API 29 `default` and one API 30 `google_apis` arm64 AVD (4 vCPU, 2 GB, 720x1280), each booted
under emu built from `main` (1ea8508), emu with the reference RIL's modem answers (#83) and SDK
emulator 37.2.13.0, same host (Apple silicon Mac, 16 CPUs, macOS 26.6), 2026-11-26, 3 rounds
alternating the three (stock's third API 30 run waited 40 minutes for a boot slot and ran just
after midnight). Every boot is a first boot (`-wipe-data`), all with `-no-window -no-audio
-no-boot-anim -no-snapshot-save`; the boot time is launch until `sys.boot_completed` (polled every
0.5 s). Each device then sits 120 s, and idle host CPU is the emulator's process tree's CPU time
over the next 120 s (`ps -o time`). Other lanes' work put the 1-minute load between 5 and 48
during the boots and idle windows (one idle window ended at 109; its numbers are in line with the
others). The SDK emulator had no `-gpu`: on API 30 that is most likely
[software graphics](#which-graphics-the-sdk-emulator-used), and on API 29 it wasn't checked.

```bash
scripts/bench/android-idle.sh                                                     # API 29 default
scripts/bench/android-idle.sh --image system-images/android-30/google_apis/arm64-v8a   # API 30
# by hand, as run:
emu -avd <avd> -port 5640 -no-window -no-audio -no-boot-anim -no-snapshot-save -wipe-data
emulator -avd <avd> -port 5644 -no-window -no-audio -no-boot-anim -no-snapshot-save -wipe-data
# then adb -s emulator-<port> shell getprop sys.boot_completed every 0.5 s; 120 s later,
# ps -o time= -p <pid and children> at the start and end of 120 s
```

| Measure | emu | SDK emulator |
| --- | --- | --- |
| API 29 first boot until `sys.boot_completed` | 3.7 s (3.7, 3.2, 7.7) | 4.8 s (5.9, 4.8, 4.8) |
| API 30 first boot until `sys.boot_completed` | 18.0 s (31.3, 17.4, 18.0) | 17.0 s (20.5, 17.0, 16.3) |
| API 29 idle host CPU | 2.9% of a core (2.2, 2.9, 3.0) | 5.4% (4.1, 8.2, 5.4) |
| API 30 idle host CPU | 2.1% of a core (2.1, 2.5, 2.0) | 3.7% (3.5, 3.7, 3.8) |

The "before the modem fix" numbers below are a build before #148: pass it as an arm's emu
(`--arms` takes `emu` only for this checkout's build, so run the script from a checkout of that
commit).

Before the modem fix, emu from `main` idled at 149% of a core on API 29 (141.8, 149.3, 161.7)
and 156% on API 30 (156.3, 163.5, 156.1), with `com.android.phone` at 68% of a guest core and
`system_server` at 28% (`top`, API 29, run 1): by the end of each idle window the radio log
showed the phone switching between GSM and CDMA 1–10 times (none on stock or the fixed emu), and
the reference RIL had sent the modem 593 AT commands against stock's 159 and the fixed emu's 152
(API 30, run 2). Its first boots took 4.3 s (8.0, 4.3, 3.7) and 18.5 s (25.5, 18.5, 17.9).
The mechanism is in [android.md](android.md#performance-notes).

### API 36 idle host CPU

A new API 36 `google_apis` arm64 AVD (4 vCPU, 2 GB, 720x1280) each round, booted without a window under each tool in turn;
120 s after `sys.boot_completed`, the CPU time of the emulator's process tree over the next 120 s. M3 Max (Mac15,9), macOS
27.3.1, simee d82d2bbe0 with its own renderer, SDK emulator 37.2.13, 2026-12-30, quiet gate passed, AC power, medians of 3
rounds. Each run's log named the renderer: lavapipe and SwANGLE for the SDK emulator by default, the Mac's GPU for the others.

```bash
scripts/bench/android-idle.sh --image system-images/android-36/google_apis/arm64-v8a
```

| Measure | emu | SDK emulator, `-gpu host` | SDK emulator, default (software graphics) |
| --- | --- | --- | --- |
| Idle host CPU, of a core | 8.3% (8.3, 8.3, 7.9) | 18.7% (19.5, 18.4, 18.7) | 19.1% (19.3, 18.4, 19.1) |

### Idle host CPU

The same API 36 AVD, warm-booted under emu built without and with its network device (#29),
alternating, 3 runs each, M3 Max, 2026-11-24. Each run waits 60 s after `sys.boot_completed`,
then takes emu's CPU time over 240 s (`ps -o time`) and counts `SETUP_DATA_CALL` in the radio log
over the same window. Other work on the host put the load average between 4 and 34 across the
runs.

| emu | Idle host CPU, median (runs) | Data calls in 240 s |
| --- | --- | --- |
| No network device | 65.9% of a core (61.6, 65.9, 66.3) | 276–294 |
| Link-only virtio-net | 6.0% of a core (5.7, 6.0, 6.6) | 0 |

Without an `eth0`, the guest's telephony retries the data call without a delay; with one, the
call succeeds once and the guest goes idle. No script: the "no network device" arm is a build
before #29 (emu has had a network device since), and these runs' command wasn't recorded beyond
the description above; `EMU_NET=link` (the link-only row) is what `scripts/net-bench.sh idle`
measures today.

With the user-mode NAT behind it (#36): one fresh API 36 google_apis AVD and one emu build, the
NAT on and off (`EMU_NET=link`), 3 warm boots each, alternating after one uncounted first boot,
M3 Max (16 CPUs), 2026-11-25. Each waits 60 s after `sys.boot_completed`, then takes emu's CPU
time over 60 s (`ps -o time`). `scripts/net-bench.sh idle <avd>`. Other lanes' work on the host
put the 1-minute load between 4.5 and 77 across the runs (each run's load at its start and end
below); the first link-only run had 65–77, the rest 4.5–15.6. Reproduce:
`scripts/bench/android-net.sh --mode idle`.

| emu | Idle host CPU, median (runs, 1-minute load) | Guest internet |
| --- | --- | --- |
| Link-only virtio-net | 5.6% of a core (7.5 at 77–65, 5.6 at 9.3–8.9, 4.9 at 5.4–4.5) | none |
| virtio-net with the NAT | 5.9% of a core (5.9 at 11.9–8.9, 5.0 at 9.6–7.4, 7.3 at 10.8–15.6) | validated |

The difference is inside the run-to-run spread. `sample <pid> 5` on the idle NAT device found its
net thread blocked in `poll` in all 3939 samples.

Throughput through the NAT on the same AVD, build and day, after the boot above: 200 MiB between
the guest's toybox `nc` and a Python socket server on the host's loopback (the guest's
10.0.2.2), one uncounted warm-up transfer then 3 runs each way, all timed on the host by the
server (from accept to the guest's last byte, or to the guest's close after the host's last
byte); the 1-minute load was 6.5–7.5. `scripts/net-bench.sh throughput <avd>`; with its own
AVD: `scripts/bench/android-net.sh --mode throughput`.

| Direction | Time for 200 MiB, median (runs) | Rate |
| --- | --- | --- |
| Guest to host | 0.342 s (0.321, 0.349, 0.342) | about 610 MB/s |
| Host to guest | 0.102 s (0.109, 0.102, 0.098) | about 2.1 GB/s |

The SDK emulator's slirp was not measured on this host.

### Frame pacing

How smoothly the guest draws under steady motion: 10 app-drawer swipes up and down on the
launcher, then the launcher's own frame stats (`dumpsys gfxinfo`). Janky frames missed their
deadline. A fresh API 36 `google_apis` AVD of each size (4 vCPU, 2 GB), warm-booted under each tool in
turn and given 60 s to settle. M3 Max (Mac15,9), macOS 27.3.1, simee d82d2bbe0 with its own renderer,
SDK emulator 37.2.13, 2026-12-30, quiet gate passed, AC power. Medians of 3 rounds on the tablet and 5
on the phone. Host CPU is the emulator's whole process tree over the swipes.

The SDK emulator has two columns: started as by default, when it draws on the CPU (lavapipe and SwANGLE), and
with `-gpu host`, when it draws on the Mac's GPU as emu does. Each run's log named the renderer.

```bash
scripts/bench/android-frames.sh --device tablet
scripts/bench/android-frames.sh --device phone --rounds 5
```

| Device | Measure | emu | SDK emulator, `-gpu host` | SDK emulator, default (software graphics) |
| --- | --- | --- | --- | --- |
| Pixel Tablet, 2560×1600 | janky frames | 0% | 5.1% | 91% |
| | frame time p50 / p90 / p99 | 5 / 5 / 8 ms | 16 / 17 / 20 ms | 61 / 101 / 150 ms |
| | frames drawn | 1347 | 1342 | 625 |
| | host CPU, of a core | 42% | 58% | 670% |
| Phone, 1080×2400 | janky frames | 0% | 5.4% | 36.8% |
| | frame time p50 / p90 / p99 | 5 / 5 / 6 ms | 16 / 18 / 23 ms | 28 / 48 / 73 ms |
| | frames drawn | 791 | 791 | 647 |
| | host CPU, of a core | 30% | 42% | 373% |

A first phone run the same night, 3 rounds, was over its noise budget and isn't used; the phone's
figures are a second, whole run with more rounds.

These replace the runs of 2026-11-25, whose record didn't say how the SDK emulator was started. Its janky
frames then, 5.6% on the tablet and 6.2% on the phone, are close to those of `-gpu host` now and far from
the default's, with the same version of the SDK emulator. So those runs most likely compared GPU with GPU, and their
later label, "likely software graphics", was most likely wrong; no log settles it. That day emu
before the Vulkan-only renderer (`EMU_RENDERER_GL=1`, since removed) had 9.5% janky frames on the tablet and 5.0% on the phone.

#### Frame-path priority role

[#1641](https://github.com/auto-mobile-oss/simee/issues/1641): emu gives itself the foreground application
role at startup so the vCPU and frame-path threads keep their UserInteractive and UserInitiated
priority when started from a shell (`SIMEE_EMU_ROLE=0` turns it off). The same phone AVD and
swipes as above, the two arms differing only in that variable, 5 rounds of 3 runs, order
alternated, 60 s settle, on an otherwise quiet host (no other load but the swipes): M3 Max
(Mac15,9), macOS 26.6.2, simee ac2a535b, 2026-12-07, quiet gate passed, AC power. Median of 15
runs:

| Measure | role on (default) | role off |
| --- | --- | --- |
| janky frames | 0% (one run at 0.35%) | 0% (two runs at 0.25%) |
| frame time p50 / p90 | 5 / 5 ms | 5 / 5 ms |
| frame time p99 | 5 ms (every run) | 8 ms (6 to 8 ms) |
| frames rendered | 793 | 794 |
| host CPU during the swipes | 18% of a core | 18% |

With nothing else competing for the cores the role moves only the p99 frame time (5 against 8
ms); janky frames and CPU don't differ. It was not measured under host load, which is where the
issue expects it to matter. Reproduce: `scripts/bench/android-frames.sh --device phone --arms
"emu:SIMEE_EMU_ROLE=1 emu:SIMEE_EMU_ROLE=0" --runs 3 --rounds 5`, then `python3 -I
scripts/bench/summarize.py check <result.json>` (publishable). A first run of the same command was
refused as noisy (p99 spread from two early runs), and is not used.

## Android: software mode on KVM (GitHub's x86_64 runner)

This is emu's QEMU board, not what emu runs on KVM today. Since #4826 that is simee's own x86 board,
which has no publishable numbers yet ([benchmarks-pending.md](benchmarks-pending.md));
[v0.6.0](https://github.com/auto-mobile-oss/simee/tree/v0.6.0) was the last release with the board measured here.

Software mode with QEMU on the host's KVM (`-accel kvm -cpu host`, the default there at the time)
against the SDK emulator 37.3.10 on the same KVM, on a GitHub-hosted
`ubuntu-latest` runner: a VM with 4 vCPUs of a Xeon Platinum 8573C and 15.6 GB, Ubuntu 26.04
(kernel 7.0, Azure), 2026-11-27, simee 4605415. API 36 `default` x86_64 image, 720x1280@320, 4
vCPUs and 2 GB per AVD, a new AVD each round (`-no-golden`), the arms' order alternating, medians
of 3 rounds ([run 46070750188](https://github.com/auto-mobile-oss/simee/actions/runs/46070750188), the
`Software mode` workflow's kvm leg, which is gone; the command repeats it at tag v0.6.0):

```bash
EMU_X86_BOARD=qemu scripts/bench/android-boot.sh --image system-images/android-36/default/x86_64 --lcd 720x1280@320
```

| Measure | emu (QEMU board) | SDK emulator 37.3.10 |
| --- | --- | --- |
| cold: launch until sys.boot_completed, s | **28.8** (28.8, 29.3, 28.3) | 30.3 (30.7, 30.3, 28.9) |
| cold: launch until adb lists the device, s | **16.7** (16.7, 17.1, 16.7) | 19.2 (19.9, 19.2, 18.7) |
| cold: peak RSS of the process tree, MB | **2270** | 2999 |
| warm: launch until sys.boot_completed, s | **16.6** (16.6, 16.4, 16.7) | 19.2 (19.5, 19.2, 19.1) |
| warm: launch until adb lists the device, s | **6.8** (6.1, 6.8, 7.1) | 10.8 (10.8, 10.8, 10.7) |
| warm: peak RSS of the process tree, MB | **1858** | 1954 |
| warm: guest 4x md5 of 64 MiB, s | 0.35 | 0.52 |
| warm: guest 100k shell loop, s | 0.74 | 0.77 |
| warm: adb shell echo, s | 0.04 | 0.04 |

Three of the twelve boots (emu cold in round 3, both warm boots in round 2) saw a 1-minute load
just above the 4 CPUs at a sample (`starved=yes`); each is inside the other rounds' spread, and
without them the medians are emu 29.1 s cold and 16.7 s warm, the SDK emulator 30.3 s and 19.3 s.
Both use the renderer from the same emulator package. emu used it on SwiftShader Vulkan, its default then (simee's lavapipe since #4160). The SDK emulator's
default for `-no-window` on a host with no GPU is lavapipe Vulkan with SwANGLE GLES (`emuglConfig_init:
vulkan_mode_selected:lavapipe gles_mode_selected:swangle` in its log). `cold` includes each one
formatting its own userdata. The runner is a shared cloud
VM, so absolute times move between runs; the comparison is within one run.

## Android: software mode (Linux without KVM)

Everything in this section ran the guest's CPU in QEMU, not what emu runs without KVM today. Since #4841
that is simee's own x86-64 CPU, whose numbers so far are [from shared hosted machines](#linux-without-kvm-simees-own-x86-64-cpu-and-patched-qemu-4841);
a quiet host's are [owed](benchmarks-pending.md). [v0.6.0](https://github.com/auto-mobile-oss/simee/tree/v0.6.0) was the last release with a guest in QEMU, and
every command in this section is for that tag, with `EMU_X86_BOARD=qemu` in the environment for `emu`.

The CPU decision for hosts with no hardware virtualization
([#55](https://github.com/auto-mobile-oss/simee/issues/55)), measured on its motivating host: a
Firecracker x86_64 guest (Ubuntu 22.04, 4 vCPUs of a Xeon at 2.2 GHz with AVX-512, 3.8 GiB RAM,
no `/dev/kvm`, no GPU), 2026-11-26. One API 36 `default` image of each architecture (r2; the
google_apis x86_64 image's 4.2 GB `system.img` didn't fit this host's 10 GB disk beside the
toolchain), 4 vCPUs and 2 GB, booted by plain QEMU 11.1.3 TCG with stock's disk layout and no GPU,
so these time the translator alone, before any of emu's devices. Without a GPU SurfaceFlinger
can't start, so the milestones are a root shell on the console and zygote's first start
(`boot_progress_start`, in guest uptime). Then the framework is stopped and android-bench.sh's
guest CPU microbenchmarks run. Medians of 3 warm boots after one uncounted first boot; each boot's
microbenchmarks are the median of 3 rounds.

```bash
scripts/bench/software-mode.sh --qemu <qemu-system-x86_64> --arms "tcg:max,-erms,-fsrm,-fzrm,-fsrs,-fsrc tcg:max"
scripts/tcg-bench.py <sysdir> <workdir> --qemu <qemu-system-x86_64|aarch64> [--cpu MODEL] [--boots 3]
```

The wrapper runs x86_64 images only; the arm64 rows and the single-boot configurations
(`--tb-size`, `--threads`) run `scripts/tcg-bench.py` directly.

| Guest | CPU model | Shell | Zygote starts | 100k shell loop | 4× md5 of 64 MiB | QEMU peak RSS |
| --- | --- | --- | --- | --- | --- | --- |
| x86_64 | `max,-erms,-fsrm,-fzrm,-fsrs,-fsrc` | 16.5 s | 49.4 s | 9.8 s | 1.82 s | 1138 MB |
| x86_64 | `max` | 18.9 s | 54.5 s | 10.1 s | 2.75 s | 1126 MB |
| arm64 | `max,pauth=off,sve=off` | 13.8 s | 55.6 s | 17.3 s | 3.67 s | 1113 MB |

The same microbenchmarks under emu on Hypervisor.framework take 0.22 s and 0.43 s (M3 Max,
[above](#android-emu-against-the-sdk-emulator)). Single boots of other configurations on the same host and day, each with the median of 3
microbenchmark rounds (`--cpu`, `--tb-size`, `--threads`; the x86_64 ones with the guest's
`mitigations=off`, which made no difference, see below), which decided the defaults:

| Configuration (single boot) | Zygote starts | 100k shell loop | 4× md5 |
| --- | --- | --- | --- |
| x86_64, `max` without the fast-string features (the best row's model) | 50.1 s | 11.0 s | 1.98 s |
| x86_64, Haswell model (AVX2) without ERMS | 56.3 s | 10.7 s | 2.23 s |
| x86_64, Haswell model with ERMS | not recorded | 10.2 s | 3.03 s |
| x86_64, SSE4.2-only model (`qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+cx16`) | 66.0 s | 10.4 s | 2.84 s |
| x86_64, Haswell without ERMS, translation cache 256 MiB instead of QEMU's default 1 GiB | 54.5 s | 13.9 s | 3.43 s |
| x86_64, Haswell without ERMS, one translator thread for all vCPUs (`thread=single`) | 115.0 s | 17.7 s | 11.7 s |
| arm64, `max,pauth=off,sve=off`, booted in the same sequence as the next three | 72.4 s | 19.3 s | 4.53 s |
| arm64, pointer authentication emulated (`pauth-impdef=on`) | 78.3 s | 19.9 s | 4.85 s |
| arm64, `max` (QARMA pointer authentication) | 77.1 s | 20.2 s | 4.55 s |
| arm64, `cortex-a76` | 97.0 s | 19.4 s | 6.33 s |

The arm64 single boots ran second to fifth after a first boot and reached zygote later than the
three counted boots above; compare them with each other.

What decided it:

- **x86_64 images on x86_64 hosts.** Same-ISA translation runs guest code 1.8 (shell loop) to
  2.0 (md5) times faster than the best arm64 configuration, and arm64 takes 13% longer to reach
  zygote, though it reaches the shell sooner (its kernel and first-stage init are lighter). What
  comes after zygote (the framework, ART) is guest code, so the guest-code ratio decides.
- **QEMU 11 or newer.** Ubuntu 22.04's QEMU 6.2 panics this guest within seconds under
  multi-threaded TCG (`int3` in `kmem_cache_alloc`: a CPU running the kernel's live-patching
  breakpoint after the patch finished); 11.1.3, which has QEMU's fix for it
  ([LP #2051965](https://bugs.launchpad.net/ubuntu/+source/qemu/+bug/2051965)), booted these
  20-odd boots without it. The window isn't closed: one of about a dozen full boots on emu's
  devices, before the boot rows below, hit the same panic.
- **Hide the fast-string features.** With ERMS/FSRM advertised the guest kernel's memcpy is
  `rep movsb`, which TCG runs as a byte loop: md5 of `/dev/zero` takes 51% longer and zygote
  starts 10% later.
- **Keep the 1 GiB translation cache and one translator thread per vCPU.** A single translator
  thread, the model a translator library such as Unicorn offers, takes twice as long to reach
  zygote (115 s against 56.3 s for the same CPU model) and five times as long for the parallel
  md5s, so option 2 of #55 is not pursued.
- `mitigations=off` in the guest made no difference: a single boot with it (zygote 50.1 s, md5
  1.98 s) falls inside the spread of an earlier set of 3 boots without it (48.8 to 50.1 s, 1.84 to
  2.05 s).

adb into the same guest under QEMU 11 TCG on the same host, through emu's virtio-vsock served
over vhost-user (`crates/emu-vmm/examples/vhost_user_vsock.rs`, emu's adb bridge on the host
side) and, for comparison on the same boot, through QEMU's own user-mode network to adbd's TCP
listener (`-netdev user,hostfwd`). Framework stopped; 21 `adb shell echo` round trips and 3
transfers of 64 MiB each way per round, two rounds alternating, every transfer byte-checked.

| Transport | `adb shell echo`, median (2 rounds) | 64 MiB push | 64 MiB pull |
| --- | --- | --- | --- |
| emu's vsock over vhost-user | 149, 131 ms | 42 to 54 MiB/s | 62 to 99 MiB/s |
| QEMU's user network to adbd's TCP port | 134, 125 ms | 38 to 45 MiB/s | 13 to 18 MiB/s |
| emu's vsock, every queue called on each raise (before) | 157, 171 ms | 38 to 48 MiB/s | 47 to 66 MiB/s |

No script for this table: the guest was wired to `crates/emu-vmm/examples/vhost_user_vsock.rs`
by hand on a QEMU command line that wasn't recorded.

Calling every queue on each raise cost the guest a spurious interrupt per completion, because
vsock's queues share one MSI vector: 14 vsock interrupts per round trip before, 9 after
(`/proc/interrupts`, 20 round trips). emu's vsock server used 0.53 s of CPU for a whole boot plus
the 384 MiB of transfers, 21 MB peak RSS: what's left per round trip is the guest under
translation. The SDK emulator's own adb path has no row: it doesn't start on this host (below).

The SDK emulator (37.3.10) does not start on this host as first set up: it requires 7.37 GB of
free disk to create userdata whatever the AVD's data size (2.2 GB was free), and warns that
3939 MiB is under its suggested 4096 MiB of RAM. Its `-accel-check` reports `/dev/kvm is not
found`. With the host grown to 8 GiB and a 20 GB disk it starts, and the boot rows below compare
against it.

The renderer on the same host, no VM: the SDK's Linux `libgfxstream_backend.so` (37.3.10, from
`emu -provision-renderer`) on lavapipe, initialized Vulkan-only as emu runs it, then a 720×1280
RGBA color buffer uploaded and read back the way frames are (median of 9 reads per run), 5 runs
each. Before this, `-provision-renderer` fetched Apple silicon's archive on every host, so Linux
had no renderer it could load.

```bash
scripts/bench/host-paths.sh --only renderer --lib64 <lib64>     # on the Linux host
cargo run --release -p simee-emu-gfxstream --example renderer_caps -- -vulkan-only <lib64>
```

| Vulkan driver | Renderer init, median (runs) | 720×1280 readback, median of the runs' medians |
| --- | --- | --- |
| The SDK's lavapipe (`lib64/vulkan`) | 108 ms (108, 112, 140, 104, 91) | 1.26 ms |
| The host's Mesa lavapipe (Ubuntu 22.04, LLVM 15) | 143 ms (105, 155, 143, 140, 146) | 1.21 ms |

emu uses the SDK's: the two are equal here, and the SDK's is the same on every host. Rendering
throughput, where they could differ, needs a booted guest. Booted, the SDK's lavapipe crashed in a
render thread on every boot, so the boots below render on its SwiftShader.

### Boot to `sys.boot_completed` with emu's devices

The same host, grown to 8 GiB of RAM and a 20 GB disk, 2026-11-26. The API 36 `default` x86_64
image, 4 vCPUs and 2 GB, under QEMU 11.1.3 TCG with emu's devices
(`crates/emu-vmm/examples/soft_devices.rs`: vsock, console, net and the GPU over vhost-user, the
goldfish address space and pipe over vfio-user). The renderer is the SDK's gfxstream on its
SwiftShader. Five warm boots after one uncounted first boot. Each boot's time runs from QEMU's
start to `getprop sys.boot_completed` reading 1 on the console. Host CPU is QEMU's plus emu's,
over 60–120 s after boot complete (the window the Mac rows use) and over 240–300 s. Peak RSS is
each process's `VmHWM`.

```bash
scripts/bench/software-mode.sh --qemu <qemu-system-x86_64> --arms "emu stock" --rounds 5
scripts/tcg-bench.py <sysdir> <workdir> --qemu <qemu-system-x86_64> --emu-devices target/release/examples/soft_devices \
  --lib64 <renderer lib64> --icd swiftshader --boots 5
```

| Run | Failed boots | Boot to `sys.boot_completed`, median (runs) | Host CPU 60–120 s after | 240–300 s after | Peak RSS, QEMU + emu |
| --- | --- | --- | --- | --- | --- |
| emu's devices | 0 of 5 | 168 s (165.6, 150.5, 168.0, 183.7, 181.0) | 2.14 cores | 0.75 cores | 3058 + 233 MB |
| Before: goldfish writes posted | 2 of 5 (a guest panic, a hang) | 170 s (180.9, 170.0, 160.8) | 3.94 cores | not measured | 2992 + 173 MB |

The first boot of a fresh userdata took 375.5 s. With QEMU's default posted writes on the
goldfish devices, one boot panicked (`zap_huge_pmd`) and one never completed (SurfaceFlinger
crashed in `init`, zygote restarted). `x-no-posted-writes` fixed both (docs/android.md, "Software
mode"). The "before" CPU column was measured from 60 s after boot complete only; most of that
load is the guest's post-boot work, and host CPU settles at about a third of it by 240 s.
On one interactive boot, about 4 minutes after boot complete, `top -H` showed QEMU's four vCPU
threads at about 16% of a core each, its main loop at 7%, and emu under 1%. The guest's own
`top` showed it 84% idle; the rest was system_server, telephony and logd.

Under emulation, apps can exceed Android's startup timeouts. One interactive boot showed "System
UI isn't responding" after com.android.phone overran its startup (its main thread runnable, not
blocked).

The SDK emulator's software mode on the same host and day: 37.3.10 with the same image in an AVD
of the same shape (4 vCPUs; stock raised its 2 GB to 2560 MB). It runs with `-accel off`, which
it refuses unless `ANDROID_I_WANT_MY_TCG=yes` is set, plus SwiftShader and `-no-snapshot`. One
uncounted first boot, then three, each with a 40-minute budget.

```bash
scripts/tcg-bench.py <sysdir> <workdir> --stock <sdk>/emulator/emulator --avd <x86_64 avd> --boots 3 --budget 2400
```

| Run | Boot to `sys.boot_completed`, median of 3 (runs) | Host CPU 60–120 s after | 240–300 s after | Peak RSS |
| --- | --- | --- | --- | --- |
| emu's devices (above) | 168 s | 2.14 cores | 0.75 cores | 3058 + 233 MB (3.29 GB) |
| The SDK emulator, `-accel off` | 2302 s (over 2400, 1603.3, 2301.9) | 1.08 cores | 1.09 cores | 3116 MB (3.12 GB) |

The SDK emulator's software mode runs every vCPU on one translator thread (`top -H`: one QEMU thread
at 93% of a core, the rest near idle). Its first boot and first counted boot didn't reach
`sys.boot_completed` in 40 minutes. In the guest, `system_server` was killed by its watchdog 4
times, and zygote started 5 times in the first. The two that completed took 27 and 38 minutes,
13.7 times emu's median. Stock idles at about one core because its single translator thread
never goes idle. In this mode it also gives the guest GLES over the pipe (`gltransport=pipe`,
`skiagl`) rather than ANGLE. Builds of emu ran at the lowest priority on 2 of the 4 cores during
some of the counted boots.

### Software mode through `emu -avd`

`emu -avd` booting the same AVD itself (#106), same host and day, three rounds. Each round is a
warm boot, a 60 s settle, three runs of `scripts/android-jank.sh emulator-5554 <emu pid>` (10
launcher swipes up and down, then the launcher's `dumpsys gfxinfo`; host CPU covers emu and its
QEMU), and `scripts/ios-step-bench.py <socket> x86_36 20 360 600` through `simee serve` (20 calls
of each step on an empty spot of the workspace, after a warm-up). Boot times are emu's own `boot
completed` line. Medians of the 3 boots, the 9 jank runs, and the 3 step runs' medians.
Reproduce on the same kind of host, at tag v0.6.0 with `EMU_X86_BOARD=qemu` exported: `scripts/bench/android-frames.sh --image
system-images/android-36/default/x86_64 --arms "emu stock" --runs 3` and `scripts/bench/api-steps.sh
--android --image system-images/android-36/default/x86_64`.

| Measure | emu, software mode in QEMU | The SDK emulator, `-accel off` (one boot) |
| --- | --- | --- |
| Warm boot to `sys.boot_completed` | 161.0 s (156.2, 165.5, 161.0) | 850 s, then unusable (below) |
| Launcher swipes: frame time p50 / p90 / p99 | 150 / 300 / 400 ms | not measurable |
| Launcher swipes: janky frames | 96.7% | not measurable |
| Host CPU while swiping | 2.46 cores | 1.06 cores |
| `tap` (holds 60 ms) | 60.8 ms | no display socket (adb only) |
| `screenshot` to a file / as base64 | 36.9 / 61.1 ms | no display socket |
| `tap`, then `screenshot` to a file | 101.4 ms | no display socket |

The stock emulator's boot set `sys.boot_completed` after 850 s. In the minutes after it, the guest
had no `package`, `window`, `input` or `gfxinfo` service (`cmd: Can't find service`), so every
swipe and frame query failed. It then crashed with SIGSEGV when told `emu kill`. simee's step
bench drives input and frames over emu's display socket, which the stock emulator doesn't have.

The launcher draws at about 7 frames a second in software mode: every frame's guest-side work runs
translated, and SwiftShader (the default then) renders it on the same 4 cores. Taps and screenshots don't depend on
the guest's speed. A tap is the API's 60 ms hold plus under 1 ms, and a screenshot reads the last
frame emu already holds.

`kfence.sample_interval=0` (#106, the `int3` panics) against the image's KFENCE sampling (every
500 ms), through `scripts/tcg-bench.py --emu-devices ... --append`, four alternating rounds, one
boot of each per round (`scripts/bench/software-mode.sh --arms
"emu:--append,kfence.sample_interval=0 emu:--append,kfence.sample_interval=500" --rounds 4`):

| Arm | Boot, median (runs) | Host CPU 60–120 s after | 240–300 s after | Panics |
| --- | --- | --- | --- | --- |
| KFENCE sampling off | 165.4 s (175.9, 160.7, 161.1, 169.6) | 1.82 cores | 0.73 cores | 0 of 4 |
| KFENCE every 500 ms | 167.3 s (167.3, 164.3, 184.6, 167.2) | 1.67 cores | 0.74 cores | 0 of 4 |

Turning sampling off costs nothing measurable. The fix rests on the mechanism, not on a panic
rate, which these 8 boots are too few to show. A warm `emu -avd` boot had panicked with `int3`
in `__kmem_cache_alloc_node` 101 s in, on three CPUs at once. Lowest-priority builds of emu ran
on 2 cores during the 184.6 s run.

The guest display's refresh rate, 30 Hz against 60 (`androidboot.qemu.vsync`, which emu takes
from the AVD's `hw.lcd.vsync`), through `scripts/tcg-bench.py --emu-devices ... --vsync N`, three
alternating rounds, one boot of each per round (`scripts/bench/software-mode.sh --arms
"emu:--vsync,30 emu:--vsync,60"`). The ranchu composer marks its present fences
unreliable, so SurfaceFlinger keeps hardware vsync on even when nothing draws. On an idle
software-mode guest, Perfetto showed 60 composer callbacks a second, each a binder call that
SurfaceFlinger handles: 3.2 s of guest CPU per 14.5 s.

| Refresh rate | Boot, median (runs) | Host CPU 60–120 s after | 240–300 s after |
| --- | --- | --- | --- |
| 30 Hz | 169.0 s (154.4, 175.8, 169.0) | 1.94 cores | 0.61 cores (0.61, 0.69, 0.61) |
| 60 Hz (the default) | 175.7 s (169.2, 175.7, 177.6) | 2.12 cores | 0.73 cores (0.72, 0.74, 0.73) |

30 Hz settles 0.12 cores lower, and it was lower in every round. Software mode draws about 7
frames a second, so a 30 Hz display costs no frames. But apps see a 30 Hz display, so 60 stays the
default, and an AVD opts in with `hw.lcd.vsync=30`.

On GitHub's `ubuntu-latest` (4 vCPUs, v0.6.0's `.github/workflows/software-mode.yml`), the first boot of
a fresh userdata reached `sys.boot_completed` in 243.9 s (one run). This host's first boot took
381.4 s. The CI number is that workflow's own run; it has no other script.

Where software mode spends its time, phase by phase, with its own reproduction steps:
[research/software-mode-profile.md](research/software-mode-profile.md) (a profile on a
Firecracker VM, 2026-11-27, not a comparison).

### Software mode: a smaller screen and 30 Hz

The `software-lite` profile (`emu -create-avd NAME -sysdir … -profile software-lite`: 540x960 at
240 dpi and `hw.lcd.vsync=30`) against the default 720x1280 at 320 dpi and 60 Hz, and each half
alone. Five arms on one 4-vCPU Intel Xeon 2.2 GHz Firecracker VM, no `/dev/kvm`, 2026-11-28 (the
run started 00:33 UTC and took 2 h 45 min); QEMU 11.1.3, emu from `39359d6`, API 36 `default`
x86_64 r2, 4 vCPUs and 1.5 GB for the guest. The first four arms are one AVD whose `config.ini` the
script rewrites between boots (the same userdata, animations on); the fifth, `shipped`, is an AVD
made with `emu -create-avd … -profile software-lite` and never rewritten, so it boots from the
golden user data built for 540x960. Three rounds, each booting the five arms warm in turn (the
order alternating between rounds), after one uncounted first boot per AVD: 15 boots, the median
with the three runs in round order in parentheses. Idle is emu's and QEMU's CPU time over the 60 s
that start 240 s after `sys.boot_completed` (the same offset for every arm); the swipes are
`scripts/android-jank.sh` (10 up and 10 down launcher swipes over adb, about 46 s), twice per
boot, the first run being the coldest; frames per second is the launcher's frames over the run's
wall time; memory is the emu and QEMU processes' proportional set size after the swipes (shared
guest RAM counted once) and the peak sum of their resident sizes sampled during the boot. Host load
(1-minute average at the end of each idle window) was 0.4 to 1.9: the guest's own, with nothing
else running.

```bash
scripts/bench/software-profile.sh --qemu <qemu-system-x86_64> --rounds 3 --arms "default lcd540 vsync30 lite shipped"
```

| Measure | default | 540x960 only | 30 Hz only | software-lite, `config.ini` rewritten | software-lite, made by `-create-avd` |
| --- | --- | --- | --- | --- | --- |
| Warm boot to `sys.boot_completed` | 169.8 s (182.5, 169.8, 169.8) | 156.9 s (156.4, 182.7, 156.9) | 165.7 s (166.6, 165.7, 163.5) | 156.4 s (194.8, 156.4, 154.9) | 181.9 s (175.2, 186.6, 181.9) |
| Warm boot to the launcher | 225.7 s (240.5, 225.7, 216.0) | 201.2 s (201.2, 228.0, 195.2) | 206.4 s (206.4, 220.7, 203.7) | 188.4 s (241.1, 188.4, 188.2) | 219.5 s (219.5, 229.8, 214.6) |
| Idle host CPU (cores) | 0.59 (0.68, 0.59, 0.58) | 0.59 (0.63, 0.59, 0.50) | 0.49 (0.49, 0.52, 0.45) | 0.53 (0.53, 0.55, 0.51) | 0.53 (0.53, 0.53, 0.54) |
| Swipes, second run: frames in 20 swipes | 185 (177, 194, 185) | 198 (204, 193, 198) | 174 (165, 174, 176) | 182 (168, 184, 182) | 185 (180, 185, 192) |
| Swipes, second run: frames per second | 4.07 (3.82, 4.08, 4.07) | 4.49 (4.54, 4.27, 4.49) | 3.55 (3.31, 3.55, 3.79) | 3.92 (3.63, 4.03, 3.92) | 4.17 (3.81, 4.17, 4.37) |
| Swipes, second run: frame time p50 / p90 | 200 / 300 ms | 150 / 250 ms | 200 / 350 ms | 150 / 250 ms | 129 / 200 ms |
| Swipes, second run: janky frames | 97.2% (97.2, 97.4, 96.8) | 96.5% (95.6, 97.4, 96.5) | 93.1% (94.5, 93.1, 86.4) | 85.1% (85.1, 83.7, 87.4) | 80.7% (87.2, 79.5, 80.7) |
| Swipes, second run: host CPU (cores) | 2.43 (2.43, 2.52, 2.35) | 2.15 (2.22, 2.14, 2.15) | 2.46 (2.46, 2.48, 2.18) | 2.11 (2.11, 2.08, 2.15) | 2.01 (2.13, 2.01, 1.93) |
| Swipes, first run: frames in 20 swipes | 121 (112, 129, 121) | 128 (127, 128, 130) | 112 (80, 112, 118) | 118 (110, 125, 118) | 118 (110, 138, 118) |
| Swipes, first run: frames per second | 2.70 (2.40, 2.86, 2.70) | 2.85 (2.82, 2.85, 2.94) | 2.39 (1.56, 2.39, 2.57) | 2.63 (2.49, 2.80, 2.63) | 2.68 (2.36, 3.16, 2.68) |
| Swipes, first run: frame time p50 / p90 | 150 / 350 ms | 150 / 250 ms | 150 / 350 ms | 150 / 250 ms | 133 / 250 ms |
| Swipes, first run: janky frames | 95.5% (95.5, 95.3, 96.7) | 94.5% (96.8, 94.5, 90.8) | 84.8% (90.0, 84.8, 83.9) | 78.4% (76.4, 78.4, 81.4) | 74.6% (83.6, 71.7, 74.6) |
| Swipes, first run: host CPU (cores) | 3.21 (3.24, 3.21, 2.96) | 2.95 (2.94, 2.95, 3.02) | 3.23 (3.44, 3.23, 2.96) | 2.91 (3.00, 2.89, 2.91) | 2.78 (3.13, 2.78, 2.73) |
| Memory, PSS after the swipes (MB) | 2868 (2868, 2834, 2868) | 2824 (2845, 2824, 2810) | 2846 (2846, 2827, 2856) | 2804 (2804, 2843, 2795) | 2828 (2847, 2820, 2828) |
| Memory, peak resident sum in the boot (MB) | 2634 (2658, 2630, 2634) | 2632 (2622, 2661, 2632) | 2630 (2630, 2562, 2643) | 2620 (2655, 2620, 2617) | 2650 (2632, 2650, 2652) |

What it says, comparing arms within this one run:

- **Idle: 30 Hz is the part that helps, and the two halves do not add.** The default settles at
  0.59 cores (0.58 to 0.68 over three boots), the screen alone at 0.59, 30 Hz alone at 0.49 and the
  profile at 0.53 both ways it was made (0.51 to 0.55). That is 0.06 lower than the default, 10%,
  and 0.04 higher than 30 Hz alone; with three boots per arm and the default's own 0.10 spread, the
  profile's idle saving is a small one, and the 30 Hz arm's is the clearest.
- **Swiping: the screen is the part that helps.** Host CPU in the second run is 2.43 cores for the
  default, 2.15 for the screen alone, 2.46 for 30 Hz alone, 2.11 for the profile with `config.ini`
  rewritten and 2.01 as shipped: 13% and 17% lower. The p90 frame time falls from 300 ms to 250
  and 200 ms (350 ms for 30 Hz alone).
- **Frames: no gain together.** A warm launcher drew 185 frames in 20 swipes by default, 198 with
  the screen alone (+7%), 174 with 30 Hz alone (-6%), 182 and 185 with the profile: the same as
  the default. The janky-frame share falls from 97% to 85% and 81%, mostly because a 30 Hz
  deadline is 33 ms (30 Hz alone: 93%; the screen alone: 96%), so read the frame times.
- **Boot and memory are not results.** The default's three warm boots ran 169.8 to 182.5 s, the
  profile's 154.9 to 194.8 s, and the shipped AVD's 175.2 to 186.6 s: the spreads overlap. PSS and
  peak resident size are within 2% in every arm; the guest's 1.5 GB and QEMU's translation cache
  dominate them.
- **`shipped` against `lite`:** the AVD made by `-create-avd` was 0.10 cores lower while swiping
  (2.01 against 2.11) and 4 points less janky, with the same idle cost; both are inside this run's
  spread, so it shows the shipped path boots and behaves like the rewritten one, not that it is
  faster.

An earlier run of this script on 2026-11-27 (12 boots, four arms) measured the profile's idle cost
at 0.46 against 0.68 and its swipes at 1.99 against 2.41 cores, with an idle window that started
relative to the launcher and not to `sys.boot_completed`. It is superseded by this table, which
uses the script that ships; its numbers are not used anywhere. The host also reported 3.8 GiB of RAM
when the run started (00:33 UTC) and 7.8 GiB when it ended (03:18 UTC); its 4 CPUs did not change.
The script records RAM only at those two points, so when it changed is not known and neither is
which boots ran on each side. Across the 15 boots PSS stays between 2795 and 2868 MB and peak
resident size between 2562 and 2661 MB in every round, with no step, but that does not show the RAM
was constant. The PSS here (about 2.8 GB) is higher than the first run's (2.3 GB), so do not compare
memory across the two runs, and read the arms' differences as the ones within each round, where all
five arms booted back to back.

## Cloud agent hosts

The VMs agents run simee in: a Claude Code cloud session and a Hive worker, both x86_64 with no
`/dev/kvm` and no GPU, so Android ran in software mode (QEMU's TCG with emu's devices,
`-accel off`). The command is for tag v0.6.0, the last with QEMU; later ones have no `--build-qemu` and boot on simee's own x86-64 CPU. These rows are kept apart from the M3 Max and GitHub-runner sections: each column is
one VM on one day, and a cloud VM's neighbors are invisible to it. One command produces a host's
fingerprint and its numbers ([#454](https://github.com/auto-mobile-oss/simee/issues/454)):

```bash
scripts/bench/cloud-host.sh -- --build-qemu   # host-profile.sh, soft-host.sh --build-qemu, encode-linux.sh; summary.md
```

Start it as one background command and leave the VM alone until it exits: the agent's own work is
the load the quiet-host gate refuses.

| Fingerprint (`scripts/bench/host-profile.sh`) | Claude Code cloud session | Hive worker (by hand) |
| --- | --- | --- |
| Date, simee | 2026-11-30, f9a5f75 and f79ff0c | 2026-11-28, 9f53227 |
| CPU | 4 vCPUs, Intel Xeon at 2.3 GHz (`avx512f`; no `vmx`/`svm`) | 4 vCPUs, Intel Xeon at 2.4 GHz (`avx512f`; no `vmx`/`svm`) |
| VM | kernel 6.18.44-fc-v880, a container (`systemd-detect-virt`: `docker`), Ubuntu 24.04 | Firecracker guest, Ubuntu 22.04, kernel 6.1.189 |
| Memory | 15.7 GB, no swap; cgroup v1 limit 13.35 GB, no CPU quota | 3.8 GiB, no swap; cgroup limit 3.47 GiB |
| Disk | 270.6 GB virtio-blk, ext4, 64 GB free | 10.5 GB virtio-blk, ext4, 4.2 GB free |
| `/dev/kvm`, GPU | absent; software rendering only | absent; software rendering only |
| Container backend (#210) | overlayfs, user namespaces, memfd; no binder, cgroup v1: can't run | cgroup v2, overlayfs, user namespaces; no binder: can't run |

The Claude column is `host-profile.sh`'s output from the `cloud-host.sh` runs. The Hive column
was read by hand on 2026-11-28, before the script existed, so it carries no host record. Network
speed and session length are not rows here: a single download is not a gated measure, and neither
number is quoted anywhere (they are in [research/cloud-hosts.md](research/cloud-hosts.md), marked
unpublishable).

Building and testing the workspace on the Hive worker, from `scripts/bench/cargo-host.sh` (4 vCPU
Xeon VM, Ubuntu 22.04, 7.8 GiB, simee c8260143, 2026-12-04; `summarize.py check` passes: gate passed, 3 rounds, no
measure over its budget). A different machine from the M3 Max rows ("Build times (local)" is Apple
silicon and a different rebuild): compare nothing across them.

| Measure (median of 3) | Hive worker VM | Command |
| --- | --- | --- |
| Cold build, wall (CPU) | 178.6 s (630.4 s) | `scripts/bench/cargo-host.sh --rounds 3` (`cargo test --no-run`, empty target dir) |
| Incremental after touching `sim-core`'s `lib.rs`, wall (CPU) | 95.5 s (134.7 s) | the same script |
| `cargo test`, warm, wall (CPU) | 172.8 s (269.1 s) | the same script |

The Claude Code cloud session was not run through this script; see "Not yet measured". Details and
the VM's mid-day resize: [research/cloud-hosts.md](research/cloud-hosts.md).

**No software-mode number from either host is publishable yet.** The Claude session ran the
script twice (3 rounds, then 5), both under the quiet gate with the agent idle, and
`summarize.py check` refused both results as noisy: in the soft-host result, measures that are
short or decided inside the guest (`adb exec-out screencap` at IQR/p50 0.36 and 0.40, the
few-millisecond `simee screenshot`, the 0.3 s rebuild, the first idle window after boot); in the
encode result, two to five of 72 encoder measures at 0.10 to 0.25 against budgets of 0.10. The Hive run predates
the protocol. Every number, with its rounds and the measures over budget, is in
[research/cloud-hosts.md](research/cloud-hosts.md); none is quoted elsewhere. What would make them
publishable is under "Not yet measured".

## Android farm

Clones of one settled golden AVD booted together, each until it is settled (boot complete and
idle), same host and day. `scripts/farm-bench-android.sh`. The host and date weren't recorded
with this table; it predates emu's network device (#29, 2026-11-24). Reproduce, with a golden it
creates and deletes: `scripts/bench/android-farm.sh --sizes "1 4 8"`. More farm numbers, with
their commands: [farm-android.md](farm-android.md).

| Devices | All settled | Failures | Host memory used per device (undated, see above) |
| --- | --- | --- | --- |
| 1 | 72 s | 0 | 3.1 GB |
| 4 | 223 s | 0 | 2.8 GB |
| 8 | 266 s | 0 | 2.8 GB |

Most of the settle time is the guest's telephony retrying mobile data, since emu has no network
device yet ([#29](https://github.com/auto-mobile-oss/simee/issues/29)).

## Android: memory balloon target (#2719)

One API 36 `google_apis` arm64 clone per arm and round (4 vCPUs, 2 GB, `emu -no-window`), booted one at a
time, arms rotated by round; `footprint` of the emu process 300 s after `sys.boot_completed`. Arms: `off`
(no `-balloon`), `reporting` (`-balloon`, free page reporting alone) and a target in MiB set once the device
settles. Apple M3 Max (16 CPUs, 128 GB), macOS 26.6.2, 2026-12-11, medians of 3 rounds, quiet gate passed
(1-minute load 1.4 at the start, 19.3 at the end: the load rose after the gate; `summarize.py check` calls the
run publishable). No stock emulator column: the stock emulator has no balloon target.
Reproduce: `scripts/bench/android-balloon.sh`.

| Arm | Footprint, MB | lowmemorykiller kills after inflate | First app launch after inflate, ms | Guest available, MB |
| --- | --- | --- | --- | --- |
| off | 1940 | 0 | 77 | not measured |
| reporting | 1808 | 0 | 76 | 843 |
| 256 | 1773 | 0 | 109 | 608 |
| 512 | 1789 | 15 | 93 | 433 |
| 768 | 1676 | 38 | 96 | 309 |
| 1024 | 1519 | 54 | 115 | 157 |

Targets of 512 MiB and up killed guest processes (kills per boot varied widely across rounds, 3 to 27 at 512);
256 MiB cost no kills and 163 MB of footprint against `off`.

## Android: Google Messages off in a golden clone (#2720)

Clones of the image's golden (API 36 `google_apis` arm64, 4 vCPUs, 2 GB, `emu -no-window`, a private AVD home),
each booted once, one at a time, the order of the two arms alternating by round; `settle` is called the moment
`sys.boot_completed` holds. `messages-off` is the clone as the golden leaves it (the golden's last boot turns
Messages off); `messages-on` is the same clone with `pm enable --user 0 com.google.android.apps.messaging` right
after `sys.boot_completed`, standing in for a golden built before the change. Apple M3 Max (Mac15,9, 16 CPUs,
128 GB), macOS 26.6.2, 2026-12-11, simee 97d9d1d8a, release `emu`, medians of 8 rounds, quiet gate passed after
341 s (1-minute load 2.2 at the start, 17.7 at the end: other lanes' work resumed; `summarize.py check` calls the
run publishable). No stock emulator column: the stock emulator has no golden and builds none. Reproduce:
`BENCH_QUIET_WAIT=1800 scripts/bench/android-messages.sh --rounds 8`.

| Measure | messages-on | messages-off |
| --- | --- | --- |
| `sys.boot_completed` until settled (processes under 10% of one core for 10 s), s | 44.05 | 42.5 |
| Guest CPU-seconds until settled | 21.75 | 19.3 |
| First `sms`, ms (turns Messages on, makes it the SMS app, waits for its process) | | 581 |
| Second `sms`, ms | | 18.5 |

Messages off saves 2.5 CPU-seconds of guest work per boot and about 1.5 s of settle time, less than the
3-round run of the same day suggested (6.3 s). Two of the 16 boots settled early (26.9 s on, 28.0 s off), once in
each arm; the others sit within 1.2 s of the median. The first `sms` to a messages-off clone turned Messages on in
all 8 rounds; one round took 68 ms and the other seven 575 to 590 ms. Host record:
`android-messages-20261211-135557.host.json`.

## Prototypes on host ART: from a spec to the first frame (#5729)

The time from a [prototype](prototype.md) spec's arrival at simee to the first frame that shows it, rendered by
[host ART](host-app.md): Android's runtime on the Mac, no emulator. Three specs of the benchmark's own: a small app (a few buttons, a
bottom sheet), a team chat and a professional network. Each is stamped into the prototype template with R8 (as shipped) and into the
same template built without `proguard_specs`. Apple M3 Max (Mac15,9, 16 CPUs, 128 GB), macOS 27.3.1, 2027-01-01, medians with the best
run in brackets, 9 rounds (5 cold ones), the order turning with the round. Quiet gate passed (1-minute load 4.4 at the start, 1.9 at the
end), 150 values judged and all within their noise budgets; `summarize.py check` calls the run publishable. simee and both templates
were built at 61987cfab. No stock column: no stock tool runs an Android app without a device.

- *Validate*: the JSON, the contract, limits and capability gates.
- *Send*: the app stamped, signed and copied, the sandbox checked, its process started.
- *Load*: the runtime, the framework, the APK, the activity, the spec read in the app.
- *Render*: composition, layout, drawing, pixels.
- *Settled* is the last frame before the screen is at rest, *answered* the end of the call. A little time between the phases belongs to none.

**A new spec**, as an agent's next one arrives, simee's caches filled. Among them is what simee compiles once of Android and of
the template, on the user's own Mac (making it isn't timed here):

| ms, median (best) | Small, R8 | Small, no R8 | Team chat, R8 | Team chat, no R8 | Network, R8 | Network, no R8 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Validate | 1.9 (1.7) | 1.9 (1.7) | 21.8 (20.1) | 21.1 (18.5) | 23.5 (21.5) | 23.3 (22.2) |
| Send | 58.1 (57.0) | 247.9 (241.9) | 58.5 (53.6) | 250.1 (237.7) | 57.7 (54.7) | 248.6 (242.0) |
| Load | 130.3 (129.2) | 131.0 (130.1) | 142.4 (139.4) | 147.7 (145.4) | 144.3 (142.7) | 151.1 (149.2) |
| Render | 33.2 (32.1) | 44.2 (43.1) | 62.0 (61.4) | 77.8 (76.7) | 63.3 (62.6) | 80.3 (79.2) |
| **First frame** | 234.8 (232.8) | 438.2 (430.1) | 295.3 (292.8) | 509.5 (494.7) | 299.6 (296.7) | 517.2 (508.7) |
| Settled | 279.8 (273.5) | 521.0 (486.4) | 360.3 (358.4) | 570.1 (558.0) | 356.3 (349.6) | 573.5 (564.1) |
| Answered | 308.8 (296.7) | 551.1 (512.1) | 395.1 (375.8) | 596.3 (578.7) | 386.6 (369.8) | 605.5 (589.2) |

**The same app again**, in a new process (nothing is validated or stamped):

| ms, median (best) | Small, R8 | Small, no R8 | Team chat, R8 | Team chat, no R8 | Network, R8 | Network, no R8 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Send | 7.0 (6.7) | 19.7 (18.3) | 6.8 (6.0) | 18.6 (16.6) | 6.8 (6.4) | 18.8 (18.1) |
| Load | 131.5 (128.4) | 132.5 (130.6) | 143.1 (140.8) | 148.0 (146.6) | 146.8 (143.6) | 152.6 (150.2) |
| Render | 33.1 (32.0) | 43.6 (42.4) | 62.2 (60.8) | 77.5 (76.6) | 63.7 (62.8) | 79.9 (79.0) |
| **First frame** | 183.9 (179.8) | 209.7 (207.5) | 224.5 (221.0) | 257.2 (254.7) | 230.7 (225.6) | 265.0 (261.1) |
| Settled | 224.5 (212.3) | 298.4 (259.9) | 287.1 (276.8) | 319.5 (317.1) | 288.0 (281.5) | 322.0 (318.1) |
| Answered | 245.1 (240.7) | 322.5 (284.5) | 318.9 (295.6) | 350.5 (338.8) | 322.0 (298.7) | 355.5 (336.4) |

**Cold**, with none of simee's caches. The first start with a new Android runtime or a new simee build pays this once:

| ms, median (best) | Small, R8 | Small, no R8 | Team chat, R8 | Team chat, no R8 | Network, R8 | Network, no R8 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Validate | 6.8 (6.6) | 6.8 (6.7) | 25.2 (24.8) | 24.7 (24.5) | 27.3 (27.0) | 27.0 (27.0) |
| Send | 2395.5 (2366.3) | 2575.8 (2547.9) | 2341.6 (2320.3) | 2562.5 (2496.8) | 2378.4 (2336.0) | 2532.5 (2516.3) |
| Load | 530.8 (514.1) | 648.0 (635.6) | 602.2 (592.9) | 753.1 (740.4) | 600.9 (596.9) | 743.5 (740.9) |
| Render | 132.6 (126.6) | 204.7 (199.7) | 236.0 (233.4) | 372.4 (368.2) | 224.4 (219.9) | 325.5 (323.4) |
| **First frame** | 3049.0 (3037.2) | 3441.8 (3413.4) | 3208.9 (3178.1) | 3715.7 (3655.5) | 3262.9 (3190.0) | 3641.5 (3617.8) |
| Settled | 3097.9 (3086.2) | 3663.7 (3491.1) | 3373.4 (3335.2) | 3861.4 (3812.7) | 3430.9 (3364.9) | 3828.2 (3804.6) |
| Answered | 3137.7 (3122.6) | 3708.5 (3526.4) | 3405.2 (3363.9) | 3909.8 (3850.2) | 3460.2 (3407.3) | 3870.6 (3856.3) |

**A patch to the running app**, one text on the first screen: the third patch after the app starts, the first
of them a second after the start, once what the app does only then is over.

| ms, median (best) | Small, R8 | Small, no R8 | Team chat, R8 | Team chat, no R8 | Network, R8 | Network, no R8 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| **First frame with the change** | 6.4 (5.4) | 5.9 (5.5) | 45.3 (44.3) | 49.0 (48.2) | 50.5 (49.6) | 52.4 (51.5) |
| Last frame with the change | 6.4 (5.4) | 5.9 (5.5) | 52.1 (50.5) | 54.9 (54.0) | 59.8 (58.9) | 60.9 (60.2) |
| Patch checked in simee | 1.0 (0.8) | 1.0 (0.9) | 10.1 (9.8) | 10.0 (9.7) | 11.6 (11.3) | 11.4 (10.7) |
| The app's answer | 4.1 (3.7) | 6.2 (4.3) | 25.8 (25.2) | 27.7 (27.2) | 28.5 (28.0) | 29.8 (29.3) |
| Whole call, the screen at rest | 21.6 (21.0) | 21.6 (20.4) | 81.0 (77.3) | 83.7 (81.5) | 87.6 (85.7) | 88.6 (86.7) |

Since the run of 2026-12-28 (first frame of a new spec with R8: 729.5, 944.1 and 939.1 ms), simee starts from code it compiled before, so a
new spec and the same app again are faster. A cold start has none of that code and is no faster (then 2955.9, 3195.4 and 3178.2 ms).
The comparison is not exact: images bound to a repeated row's data weren't drawn then
([#6261](https://github.com/auto-mobile-oss/simee/pull/6261)), and the third patch came without the wait.

Reproduce, with an SDK that has host ART's runtime:

```bash
python3 -I scripts/bench/prototype-frame.py --rounds 9 --cold-rounds 5 --patch \
  --template r8=<template.apk> --template unshrunk=<template without proguard_specs.apk>
```

## Android: device bundles

`simee export` / `simee import` ([#170](https://github.com/auto-mobile-oss/simee/issues/170)) on an API 36
`google_apis` arm64 AVD (4 GB data partition) after its first boot under emu, 100 s of uptime and a file
written to `/data/local/tmp`. M3 Max (Mac15,9), macOS 27.3.1, simee 0.7.1 (e8f466be5; the binaries were built from the
same content as 6dfcc8a36, the script was 3fcd11b25), 2026-12-30, quiet gate passed (1-minute load 4.9 at the start,
4.0 at the end), AC power. 3 rounds, each with a new AVD: one export and import right after the emulator stopped, then five
more of both. No stock tool exports an AVD, so there is no comparison with one.

| Measure | simee | Runs |
| --- | --- | --- |
| Disks' logical size (userdata, cache, encryptionkey) | 4383 MB | 3 |
| Disks' allocated size on the host | 1170 MB | 3 |
| Bundle (tar) | 1156 MB | 3 |
| Export, wall, median | 1.31 s (middle half 1.26 to 1.40 s) | 15 |
| Import from the tar (streamed, every hash checked), wall, median | 1.37 s (middle half 1.28 to 1.44 s) | 15 |
| Import, peak RSS, median | 87.5 MB | 18 |
| First export after the emulator stopped, wall (a range: 3 runs, too far apart for a median) | 1.43 to 2.36 s | 3 |
| First import, wall, median | 1.85 s (1.53 to 1.97 s) | 3 |

In two quiet runs the night before and that morning, which timed only the first export and import of a round, one import of six
took 4.9 s; why is not known. Both runs were refused as noisy. Reproduce:

```bash
scripts/bench/android-bundle.sh          # then summarize.py check <result.json> (publishable)
scripts/bench/android-bundle.sh --verify # also boots the last import and looks for the file
simee export <avd> <dir-or-file.tar>
simee import <file>.tar <new-name>       # then boot it: the file and settings are there
```

The choice of LZ4 rests on an older comparison (one run each, 2026-11-27, M3 Max, macOS 26.6.2, host load 5–50, before
bundles were hashed, read and compressed on several threads, #5395), so its times are not today's. Chunks are LZ4 (`lz4_flex`, pure
Rust). The zstd column is the same recipe on another fresh AVD the same day, with zstd's C library at level 3 (level 19 gave
1193 MB, no smaller, in 16.4 s).

The zstd column was a build with zstd's C library, not shipped; it has no script. The two-clone
chunk sharing rows were measured by hand on two clones' exports.

| Measure | LZ4 (shipped) | zstd 3 |
| --- | --- | --- |
| Disks' logical size (userdata, cache, encryptionkey) | 4383 MB | 4383 MB |
| Disks' allocated size on the host | 1243 MB | 1219 MB |
| Bundle (tar) | 1225 MB (98.5% of allocated) | 1192 MB (97.8%) |
| userdata in stored 1 MiB chunks / compressed | 1202 MiB / 1166 MiB (97.0%) | 1178 MiB / 1137 MiB (96.5%) |
| Export (8 threads), wall | 7.2 s | 7.6 s |
| Import from the tar (streamed, every hash checked), wall | 6.7 s, 15 MB peak RSS | 7.0 s, 18 MB peak RSS |
| `/data` used, as the guest's `df` reports it | | 861 MB |
| Two clones of one golden, each booted once for 100 s: chunks shared | | 981 of ~1210 (81%) |
| The second clone's new chunks, given the first's, compressed | | 200 MiB |

User data is ciphertext (`/data` sits on dm-default-key, keyed from `encryptionkey.img`), so its
chunks don't compress: either codec's gain is the zero 4 KiB blocks inside 1 MiB chunks, and LZ4
gives up half a point for no zstd dependency. Hashing (BLAKE3 of the disks and of the 4.4 GB system
image) dominated both directions then, so the codec didn't move the times. The bundle stores ~1.14 GB
of non-zero user data for 861 MB of files, which suggests freed blocks that were never discarded
still hold ciphertext. Between clones of one golden, a boot dirties about 200 MiB of chunks.
Shrinking bundles (deltas against the golden, discarding freed blocks before export) is
[#171](https://github.com/auto-mobile-oss/simee/issues/171). An import leaves zero ranges as holes, but
APFS fills a hole shorter than ~16 MiB between written blocks with zeros (measured), so an
imported userdata takes ~4% more host space than its source (1260 MB against 1228 MB).

## iOS: simee against `simctl`

One new iPhone per run under each tool, same host, 2026-11-24, 3 runs each; the
boot returns once the device has finished booting (`simctl bootstatus` for `simctl`). Load on
this host varied during these runs, so treat them as a rough comparison. Reproduce:
`scripts/bench/ios-boot.sh`.

| Measure | simee | `simctl` |
| --- | --- | --- |
| First boot of a new device, median | 15.5 s | 18.9 s |
| Later boot, median | 2.3 s | 2.3 s |

`scripts/farm-bench-ios.sh`, 8 clones booted 4 at a time, same day (`scripts/bench/ios-farm.sh
--n 8 --k 4`, which makes and deletes the template):

| Profile | Settled | Footprint per device | Processes per device |
| --- | --- | --- | --- |
| default | 5 of 8 within 600 s | 2176 MB | 235 |
| `slim` | 8 of 8 in 392 s | 1158 MB | 148 |

Time to usable devices: fresh clones of one booted-once iPhone 17 (iOS 27.2) template, first boot
through `simee boot-many <clones> -j K --profile slim --json`, 2026-11-26, M3 Max, 16 CPUs, macOS
26.6, 3 interleaved runs of each with other work on the host (1-minute load 25-550: read the
ranges). "Before" is the same build with the slim disables applied after the boot and settle
judged on all CPU (`--settle-cpu all`), as until this change; the mechanism is in
[farm.md](farm.md#the-slim-profile). Reproduce: `scripts/bench/ios-farm.sh --n 4 --k 4 --profiles
slim` with this checkout and with the build before #60 (run from its checkout); one clone at a
time: `scripts/bench/ios-settle.sh --baseline <before build> --settle-cpu all`.

| Measure | before | after |
| --- | --- | --- |
| 1 clone: booted until settled, median (runs) | 95.0 s (97.2, 95.0, 52.7) | 33.3 s (44.2, 33.3, 28.3) |
| 4 clones at once (K=4): all settled, median (runs) | 229 s (229, 170, 238) | 43 s (35, 43, 71) |
| 4 clones at once: CPU-s each device used until settled, median (not like for like: "before" waited on all CPU, "after" on foreground CPU only, so its wait ends earlier and background work keeps running after it; docs/farm.md) | 167 | 76 |
| The slim profile's own time in that, 4 at once, median of 12 | 42.9 s | 5.4 s |

The slim profile with the disables also passed as the boot's `disabled_jobs` and read back from
launchd's own overrides file instead of `launchctl` ([farm.md](farm.md#the-slim-profile)): one
fresh clone at a time of a booted-once template, `simee boot <clone> --profile slim --settle`,
2026-11-27, M3 Max, 16 CPUs, macOS 26.6, CoreSimulator 1174.21, median of 3 interleaved runs,
1-minute load 11-29. "Before" is origin/main (690cd99) built the same way. Reproduce:
`scripts/bench/ios-settle.sh --baseline <690cd99 build>` (and `--runtime
com.apple.CoreSimulator.SimRuntime.iOS-18-0 --device-type "iPhone 16 Pro"`).

| Measure | before | after |
| --- | --- | --- |
| iPhone 17 Pro, iOS 27.2: the slim profile's own time (runs) | 1.2 s (1.1, 1.3, 1.2) | 0.0 s (0.0, 0.0, 0.0) |
| iPhone 17 Pro, iOS 27.2: booted until settled (runs) | 21.2 s (20.2, 22.4, 21.2) | 22.6 s (22.6, 21.1, 31.3) |
| iPhone 16 Pro, iOS 18.0: the slim profile's own time (runs) | 13.7 s (14.1, 13.7, 13.6) | 0.0 s (0.0, 0.0, 0.0) |
| iPhone 16 Pro, iOS 18.0: booted until settled (runs) | 27.5 s (28.0, 27.5, 27.3) | 22.6 s (20.9, 22.7, 22.6) |
| iPhone 16 Pro, iOS 18.0: CPU-s until settled, processes at settle | 47.8, 103-107 | 38.6, 95 |

On iOS 27.2 the 1.2 s was 5 `launchctl` spawns (the preset already kept every job off), and one
device's settle time doesn't show it: the runs spread more than that. On iOS 18.0, whose launchd
ignores the preset's file, "before" ran ~127 spawns to disable and stop all 62 jobs after they
had started, and left one running in 2 of 3 runs; "after" they never start.

Time per automation step on one booted iPhone 17 (iOS 27.2) through `simee serve`, one persistent
connection, `python3 scripts/ios-step-bench.py <socket> <udid> 20` (medians of 20 calls; the
median of 3 interleaved runs), 2026-11-26, same host, 48 AVDs and 100 simulators on it, 1-minute
load 21-32. "Before" routed every call by listing both platforms' devices. Reproduce:
`scripts/bench/api-steps.sh --baseline <before build>` (it makes its own device; the published
host also held 48 AVDs and 100 simulators):

| Measure | before | after |
| --- | --- | --- |
| tap (holds 60 ms, the default then; [iOS input defaults](#ios-input-defaults) has the later ones) | 137.5 ms | 63.4 ms |
| screenshot, PNG written to a file | 99.7 ms | 24.5 ms |
| screenshot, base64 in the reply | 107.8 ms | 34.8 ms |
| tap, then screenshot to a file | 241.2 ms | 88.9 ms |

### Screenshot and tap as a command, iOS

One screenshot or tap as a command (a new process per call, timed from spawn to exit, the picture written to a file) on one
new iPhone 17 (iOS 27.2, Xcode 27.2), booted headless and given 120 s to settle. M3 Max (Mac15,9), macOS 27.3.1,
simee 0.7.1 (e8f466be5; the run used its content as 6dfcc8a36, before the squash merge), 2026-12-30, quiet gate passed after
31 s (1-minute load 7.8 at the start, 4.0 at the end), AC power. Median of 5 rounds of 60 calls after an unrecorded
round. `simctl` has no tap:

| Command | through `simee serve` | simee in its own process | `xcrun simctl io` |
| --- | --- | --- | --- |
| screenshot, PNG | 13.9 ms | 96.1 ms | 479.0 ms |
| screenshot, PNG, right after the screen changed | 14.1 ms | | |
| screenshot, half-scale JPEG | 10.4 ms | 93.3 ms | |
| half-scale JPEG, right after the screen changed | 11.9 ms | | |
| tap (40 ms of it the finger's [default hold](#ios-input-defaults)) | 57.4 ms | 143.0 ms | |
| screenshot after 1 s idle (12 calls a round) | 25.1 ms | 129.4 ms | 516.1 ms |
| tap after 1 s idle (12 calls a round) | 72.0 ms | 175.2 ms | |

The PNG is 3,178 KB from simee and 3,580 KB from `simctl`; the half-scale JPEG is 85 KB. `simee serve` keeps the last
picture of an unchanged screen, hence the "right after the screen changed" rows. The run before this one (36, 173 and 601 ms,
2026-11-26) was on an earlier macOS under a load of 13 to 69, so the two don't show how much simee changed. Reproduce:
`scripts/bench/ios-command.sh`, then `python3 -I scripts/bench/summarize.py check <result.json>` (publishable).

### Screenshot as a command, Android

One screenshot as a command (a new process per call, timed from spawn to exit with the picture written
to a file) on one API 36 `google_apis` AVD (1080x2400@420, created fresh with `-no-golden`), warm-booted
under each tool in turn and given 60 s to settle and 20 calls that don't count. M3 Max (Mac15,9),
macOS 27.3.1, simee 0.7.1 (e8f466be5; the run used its content as 6dfcc8a36, before the squash merge), SDK emulator 37.2.13.0,
night of 2026-12-29, quiet gate passed (1-minute load 5.2 at the start, 2.5 at the end), AC power. Median of 5 rounds of 60 calls.
The SDK emulator ran both ways: as it starts by default, on software graphics (lavapipe and SwANGLE in its
log), and with `-gpu host` on the Mac's GPU. emu used the Mac's GPU and simee's own renderer build:

| Command | Median | Middle half of the calls | File |
| --- | --- | --- | --- |
| `simee screenshot` forwarded to `simee serve` (emu) | 11.2 ms | 10.8 to 11.7 ms | 1,675 KB |
| `simee screenshot` in its own process, `SIMEE_IN_PROCESS=1` (emu) | 11.0 ms | 10.7 to 11.6 ms | 1,675 KB |
| the same picture as a half-scale JPEG, forwarded (emu) | 10.8 ms | 10.5 to 11.1 ms | 39 KB |
| the same picture as a half-scale JPEG, own process (emu) | 9.2 ms | 8.9 to 9.6 ms | 39 KB |
| `adb exec-out screencap -p` (emu) | 495.4 ms | 490.5 to 508.7 ms | 1,378 KB |
| `adb exec-out screencap -p` (SDK emulator, software graphics) | 536.6 ms | 529.5 to 550.4 ms | 1,381 KB |
| `adb exec-out screencap -p` (SDK emulator, `-gpu host`) | 537.0 ms | 524.1 to 548.3 ms | 1,381 KB |

The calls above follow each other at once. After a second of idling a call takes 10 to 40 ms
longer, with every tool; the script gives those as a range (12 calls a round), not a median: the middle half
took 29.0 to 35.1 ms through `simee serve`, 23.2 to 27.1 ms in its own process, 519.8 to 537.1 ms with
`adb screencap` on emu, and 555.6 to 572.0 ms (software) and 556.5 to 579.5 ms (`-gpu host`) on the SDK emulator.

simee reads emu's display socket, which the SDK emulator doesn't have, so the SDK emulator's only
command is `adb screencap`. simee's PNG is about a fifth larger than `screencap`'s. The run before this one (2026-12-07) was on macOS 26.6.2
with other settings, so the two don't show how much simee changed. Reproduce: `scripts/bench/android-command.sh`,
then `python3 -I scripts/bench/summarize.py check <result.json>` (publishable).

### Android app lifecycle against adb

The same test app installed, started, brought to the front, opened by URL, stopped and removed, through `simee serve` on one
open connection and through `adb install` and `am`/`pm`, one process per step. API 36 `google_apis` (userdebug) on emu,
median of 3 cycles a round, 3 rounds, 2026-12-31, M3 Max (16 CPUs, 128 GB), macOS 27.3.1, simee f6a16d4f6, quiet-host
protocol. An earlier run the same day was over its noise budget for install and uninstall and isn't used.

| ms | simee | adb |
| --- | ---: | ---: |
| install | 98.1 | 83.8 |
| launch (cold) | 395 | 383 |
| front (`restart: false` on the running app) | 31.6 | 28.0 |
| open_url | 22.5 | 27.0 |
| terminate | 19.9 | 30.4 |
| uninstall | 25.5 | 41.8 |

simee is slower at install, launch and front, and faster at open_url, terminate and uninstall.

`python3 -I scripts/bench/android-lifecycle.py --device <avd> --serial emulator-<port>`

### Frame pacing, iOS

Launcher jank on a simulator booted by simee: the home button, then 10 swipes up and down the
home screen (250 ms each, 1 s apart), counted by simee's frame monitor (`frames`, the framebuffer's
frame callback). A janky frame is an interval over 1.5 vsyncs (25 ms) while the screen kept
changing. One iPhone 17 (1206x2622) on iOS 27.2 (24B8117), shut down and warm-booted each round
with `simee boot`, 60 s to settle, 3 swipe runs per round. M3 Max (Mac15,9), macOS 26.6.2, simee
ac2a535b, 2026-12-07, quiet gate passed after 249 s, AC power. Median of 15 runs (5 rounds):

| Measure | simee |
| --- | --- |
| janky frames | 7.5% (one outlier run at 20.8%; the other 14 between 7.1% and 8.6%) |
| long frames per run | 110 |
| frames presented per run | 1493 |
| frame interval p95 | 30.8 ms |
| still screen | 0 fps (iOS 27.2 presents no frames on a still screen) |

There is no stock counterpart: Xcode 27 ships no Simulator.app, and its DeviceHub exposes no frame
stats. Reproduce: `scripts/bench/ios-frames.sh --rounds 5 --runs 3 --runtime
com.apple.CoreSimulator.SimRuntime.iOS-27-2` (`--runtime` is needed here because the newest runtime
is an iPhone19,4-only build that `simctl create` refuses for an iPhone 17), then
`python3 -I scripts/bench/summarize.py check <result.json>` (publishable).

### HTTPS inspection, per request

What inspecting HTTPS adds per request ([#712](https://github.com/auto-mobile-oss/simee/issues/712)), on
loopback in one process (no device): a TLS origin with its own CA, the shaping proxy (default
profile, no limits) and a client, reached direct, through the proxy as a CONNECT tunnel
(inspection off) and with inspection on (the proxy ends the client's TLS with a leaf from the
simee CA and starts its own to the origin). Medians of 5 rounds, 200 new connections per name
case, 2000 requests on an open connection, one 64 MiB response per round. M3 Max (Mac15,9), macOS
26.6.2, simee ac2a535b, 2026-12-07, quiet gate passed after 149 s (1-minute load 7.6 to 7.8), AC
power. Tunnel minus direct is the proxy without inspection; inspected minus tunnel is what
inspection adds.

| Measure | direct | tunnel | inspected |
| --- | --- | --- | --- |
| new connection to a host the proxy hasn't seen (a leaf is made), to the first byte, p50 | 0.312 ms | 0.423 ms | 0.711 ms |
| the same, p95 | 0.420 ms | 0.452 ms | 0.748 ms |
| new connection to a host it has seen (leaf cached), to the first byte, p50 | 0.301 ms | 0.420 ms | 0.657 ms |
| the same, p95 | 0.317 ms | 0.446 ms | 0.687 ms |
| a 1 KiB request on an open connection, p50 | 19.3 us | 33.0 us | 40.3 us |
| the same, p95 | 23.0 us | 39.8 us | 46.9 us |
| 64 MiB response, total | 15.1 ms | 17.6 ms | 49.3 ms |
| 64 MiB response, throughput | 4236 MB/s | 3643 MB/s | 1299 MB/s |
| 64 MiB response, process CPU per MB (client and origin included) | 0.469 ms | 0.781 ms | 1.562 ms |

The 1 KiB response time equals the first-byte time in every row (the response fits one segment).
Reproduce: `scripts/bench/proxy-tls.sh --rounds 5`, then `python3 -I scripts/bench/summarize.py check
<result.json>` (publishable). This is not the MCP server's TLS cost ([#338](https://github.com/auto-mobile-oss/simee/issues/338)),
which is `docs/mcp.md`'s "TLS cost" test and has no quiet-gate result file yet.

## Emulator internals

These explain the table above. Each is a before and after of emu itself, with the mechanism
in [android.md](android.md#performance-notes). Reproducing them:

- Device-free rows (the screenshot's convert and encode, the frame store, vsock and adb
  throughput, the renderer's warm init and readback): `scripts/bench/host-paths.sh` runs them on
  this host. The vsock, adb and display-stream rows were measured on a 4-core Linux VM; a Mac
  gives other absolute numbers.
- Interrupt kicks (`EMU_VCPU_WAKE`): `scripts/bench/android-boot.sh --arms
  "emu:EMU_VCPU_WAKE=targeted emu:EMU_VCPU_WAKE=none"` (its cold rows are the first boots;
  `vcpu0_runs` and `cpu_s` are in android-bench.sh's per-boot lines in `bench/`).
- Resets: `scripts/bench/android-reset.sh --baseline <before emu>`.
- Launcher swipes after a change: `scripts/bench/android-frames.sh --arms emu` with each build's
  checkout.
- Metal's shader cache cold: no script. A cold run needs the bundle's Metal cache removed (or a
  new bundle id per run), which a script shouldn't do to the host's caches unasked.
- The Vulkan-only renderer rows need `EMU_RENDERER_GL`, which emu no longer has.
- No recorded method: first-boot `/data` encryption with kicks (22 to 8 s), `fsync` and APEX
  decompression (270 to 70 s) and whole-disk FITRIM (90 ms), all "an M-series Mac" on an earlier
  macOS; and the display stream's CPU per frame (12.8 / 7.1 to 2.0 / 0 ms). They stay as
  history; rerun them before quoting them.

| Change | Before | After | Measured on |
| --- | --- | --- | --- |
| Kick the target vCPU on an interrupt: first-boot `/data` encryption | 22 s | 8 s | M-series Mac, an earlier macOS |
| No kicks on an interrupt (`EMU_VCPU_WAKE` default `targeted` → `none` on macOS 26 and later): first boot (`-wipe-data`) of a 720×1280 API 36 phone, median (runs). A tie: the arms differ by less than the run-to-run spread | 11.4 s (11.4, 11.5, 11.4) | 11.6 s (11.8, 11.4; a third low-load run is owed) | M3 Max, macOS 26.6.2, 2026-11-26, runs at 1-minute load 7.7 to 8.1 (16 CPUs), arms interleaved, `EMU_VCPU_WAKE=targeted\|none scripts/android-bench.sh <label> <avd> emu -wipe-data` |
| Same runs, vCPU0 guest entries / emu CPU-seconds to `sys.boot_completed`, first boot, median | 348k / 21.7 | 257k / 22.1 | same runs (`vcpu0_runs`, `cpu_s`) |
| Same change, warm boot, median of 6 | 4.2 s (3.5 to 4.7) | 3.7 s (3.7 to 5.2) | same AVD and hour, host load 9.6 to 13.2 |
| Same change, vCPU0 guest entries to `sys.boot_completed`, first / warm boot, median | 338k / 59.7k | 249k / 41.4k | same runs (`vcpu0_runs`) |
| Same change, emu CPU-seconds to `sys.boot_completed`, first / warm boot, median | 25.0 / 9.3 | 23.4 / 8.7 | same runs (`cpu_s`) |
| Same change, launcher swipes a minute after boot: janky frames, median of 6 (2 boots × 3 runs) / emu CPU | 0.40% / 28% of a core | 0.20% / 25% | same AVD, host load 5 to 11, `scripts/android-jank.sh emulator-5600 <pid>` |
| Renderer init with Metal's shader cache cold / warm (mostly ANGLE's Metal shader library) | 4.5 and 5.1 s (2 of 20 launches) | 0.33 s (median of the other 18) | M3 Max, 2026-11-26, `emu -verbose` (`renderer initialized in`) |
| Same init without a guest, as an API 36 boot makes it: cold (an empty cache) / warm, median of 3 | 4.36 s (4.31, 4.36, 4.39) | 0.08 s (70 to 96 ms, 6 runs) | M3 Max, 2026-11-26, host load 23 to 27, `cargo run --release -p simee-emu-gfxstream --example renderer_caps -- -emu <lib64>`, each cold run under a new bundle id |
| emu with its own Metal cache (bundle `dev.simee.emu`): repeat boots of one binary at one path, renderer init / launch to `sys.boot_completed`, median (runs) | 1.01 s (4.69, 1.01, 0.35) / 11.7 s (20.0, 11.7, 8.3): the shared cache missed in 2 of 3 boots | 0.34 s (0.33 to 0.36) / 7.8 s (7.8, 7.8, 7.8, 9.8, then 7.8, 8.4, 8.0 in a third interleaved round), 7 boots (2 with the ring-yield experiment of android.md "Ring polling", since dropped); the third round's before arm, run the same minute, was warm too (init 0.32 to 0.36 s, boot 7.8, 7.8, 9.4 s, median 7.8), so that round did not reproduce the shared cache's misses | API 36 phone 720×1280, 4 vCPUs, M3 Max, 2026-11-26, arms interleaved, both binaries warmed first; host load 8 to 33 (before) and 9 to 22 (after), 15 to 17 in the third round (2026-11-26, 08:57 to 08:59); `emu -verbose` (`renderer initialized in`), `adb shell getprop sys.boot_completed` polled every 0.25 s from launch |
| Same boots, launcher swipes 30 s after `sys.boot_completed`: janky frames / emu CPU, median (runs). Not a difference: both arms swung run to run on a host other work was loading (the 1-minute load reached 114 during the run) | 3.1% (3.1, 1.1, 27.0) / 30% (28, 30, 55) | 1.1% (0, 20.4, 0, 2.3) / 34% (28, 38, 30, 38) | same runs, `scripts/android-jank.sh emulator-5600 <pid>` |
| A fresh install path: the boot-shaped renderer init (`emu -warm-renderer <lib64>`, timed) without / after `emu -provision-renderer` from that path, 3 interleaved rounds | 5.42, 0.83, 0.73 s (cold once: later fresh copies were warm) | 0.78, 1.00, 0.78 s | M3 Max, 2026-11-26, host load 180 to 210 (every number slow), a new copy of one emu build per run |
| Host ANGLE on SwiftShader when the renderer runs without GL (was Metal): the boot-shaped renderer init without a guest, Metal's shader cache cold / warm, median of 5 (range) | 4.59 s (4.51 to 4.64) / 0.35 s (0.34 to 0.38) | 1.54 s (1.52 to 1.65) / 0.35 s (0.35 to 0.38) | M3 Max, macOS 26.6.2, 2026-11-26, host load 8.3 to 9.3, SDK renderer 37.2.13, 5 interleaved rounds, `emu -warm-renderer <lib64>` timed; each binary under its own bundle id, cold = that bundle's cache removed |
| Same change, API 36 phone (720×1280, 4 vCPUs) boots with Metal's cache cold: renderer init / boot waited for it / launch to `sys.boot_completed`, median of 5 | 4.51 / 4.49 / 15.06 s (15.04 to 15.62) | 1.48 / 1.47 / 12.10 s (12.07 to 12.11) | same host and renderer, 2026-11-27, host load 4.4 to 20, rounds interleaved, `emu -verbose` (`renderer initialized in`, `boot waited`), `adb shell getprop sys.boot_completed` polled every 0.25 s from launch. The rest of a cold boot's 4.6 s over a warm one isn't the renderer's init; not attributed, likely the guest's own pipelines compiling through MoltenVK |
| Same boots, Metal's cache warm: renderer init / boot waited / launch to `sys.boot_completed`, median of 5 | 0.325 / 0.313 / 7.44 s | 0.333 / 0.319 / 7.45 s | same runs |
| Same change, launcher swipes 30 s after `sys.boot_completed` on a warm boot: janky frames / p99 / emu CPU, median of 3 | 0% / 8 ms / 26% of a core | 0.13% / 9 ms / 25% | same AVD and host, load 5.1 to 6.9, arms alternated with each boot after one that ran swipes, `scripts/android-jank.sh emulator-5650 <pid>`; a first set where each before boot followed a boot stopped at `boot_completed` drew 324 to 526 frames in 3 of 5 before runs and isn't used |
| Same change, emu RSS after those swipes, median of 8 | 3819 MB | 3835 MB (SwiftShader's library and idle workers) | same runs |
| Ring polling on the warm boots: render-thread samples yielding in `RingStream::readRaw` (`swtch_pri`), in fractions of a core during swipes, median of 3 | 0.57% (0.53 to 0.68) | 0.48% (0.47, 0.48, 3.79) | same runs, `sample <pid> 20 1` during a second `scripts/android-jank.sh` run |
| Plain `fsync` for guest flushes: first-boot APEX decompression | over 270 s | about 70 s | M-series Mac |
| Screenshot of a 2480×1740 screen (convert and encode) | 86 ms | 19 ms | `cargo run --release -p simee-core --example frame_bench` |
| Display stream: emulator CPU per frame besides the readback, tablet / phone | 12.8 / 7.1 ms | 2.0 / 0 ms | 4-core Linux VM |
| vsock host to guest | 474 MiB/s | 597 MiB/s | 4-core Linux VM, `vsock_throughput` |
| adb client to guest, end to end | 498 MiB/s | 870 MiB/s | 4-core Linux VM, `adb_throughput_to_guest` |
| Whole-disk FITRIM | | 90 ms | M-series Mac |
| Vulkan-only renderer: warm boot of a 1080×2400 phone, median (runs) | 3.7 s (3.7, 3.5, 3.7) | 3.3 s (3.3, 3.3, 3.3) | M3 Max, 2026-11-25, `EMU_RENDERER_GL=1 scripts/android-bench.sh` against without |
| Vulkan-only renderer: peak RSS of that boot | 3262 MB (3279, 1939, 3262) | 2014 MB (2044, 2014, 1945) | same runs |
| GPU state released on reset: hard guest reset of a 720×1280 API 36 phone, trigger to the next boot's first host frame, median (runs) | never (boot not complete in 120 s) | 3.26 s (3.36, 3.12, 3.26) | M3 Max, 2026-11-25, host load 7 to 9, `scripts/android-reset-bench.sh <avd> hard 3` |
| Same, trigger to `sys.boot_completed` | never | 2.96 s (3.13, 2.96, 2.94) | same runs |
| Same change, `adb reboot`: trigger to first host frame / to `sys.boot_completed`, median of 8 (two processes, 4 reboots each) | 3.92 / 3.74 s (3.72 to 4.12 / 3.61 to 3.99) | 4.06 / 3.88 s (3.65 to 4.18 / 3.61 to 4.08) | same AVD and hour, builds interleaved, host load 6 to 10, `scripts/android-reset-bench.sh <avd> reboot 4` |
| Same, a second interleaved set at host load 13 to 66 | 4.07 / 3.97 s (3.78 to 4.74 / 3.78 to 4.58) | 4.07 / 3.91 s (3.84 to 4.23 / 3.78 to 4.06) | same AVD and hour |
| Same change, `kill -INT` to process exit (exit status) | 0.13 s (0.14, 0.12, 0.13; all 0) | 0.13 s (0.13, 0.14, 0.13; all 0) | same AVD and hour, host load 6 to 8, `scripts/android-reset-bench.sh <avd> exit 3` |

The reset rows come from `scripts/android-reset-bench.sh` with `EMU` set to each build (the
change's parent and the change, release builds, 16 cores). A hard reset is
`echo b > /proc/sysrq-trigger` under `adb root`. Every time is from the trigger, so it includes
what emu does between the old boot's last instruction and the new boot's first (with this change,
the GPU teardown and the black frame); for `adb reboot` it also includes the guest's orderly
shutdown, about 1.0 s on both builds. The first host frame is the first `adb emu screenshot`
after emu's `-verbose` log prints `stopped after …: Reset` (polled every 0.1 s) that is neither
the frame taken just before the trigger nor all black: the next boot's first content, by the
same test on both builds (before the change the screen kept the last boot's final frame until
then, after it black). `sys.boot_completed` is polled beside it. Before the change a hard reset
never booted; a frame that differed did show (0.60 s), but not the next boot's. For
`adb reboot` the two sets disagree in sign (+0.14 / +0.13 s, then 0.00 / -0.06 s), within
the spread between rounds of one build (0.18 s): no cost is measured. These rows replace runs
that timed from the Reset line, which this change prints after its own teardown, ran the
0.3 s all-black test on every poll of a black screen (so only the build that shows black
polled slowly), and timed `sys.boot_completed` only after the first frame; those runs had
`adb reboot` about 0.3 s slower with the change.

The `--ignored` benches run on any host:

```bash
cargo test --release -p simee-emu-vmm vsock_throughput -- --ignored --nocapture
cargo test --release -p simee-emu-vmm present_cost -- --ignored --nocapture
CASE=2480,1080,true cargo test --release -p simee-emu frame_path_latency -- --ignored --nocapture
```

## iOS

The injected network shaper's cost per call is measured in
[research/netshape-overhead.md](research/netshape-overhead.md).

### `launch`, with and without `restart`

iPhone 17 Pro, iOS 27.2 (24B8117), `com.apple.Preferences`, through a release `simee serve`,
median of 10, host load 9–18 (2026-11-27, M3 Max). Reproduce:
`python3 -I scripts/bench/ios-api.py --suite launch`.

| Case | ms |
| --- | --- |
| Not running (1 s after `terminate`), `restart` true or false | 32 |
| Right after `terminate` | 122 |
| Right after `terminate`, after waiting for the old PID to exit | 121 |
| Running, `restart: true` (killed and cold-started, new PID) | 136 |
| Running in the background, `restart: false` (same PID, brought forward) | 29 |
| Running in front and settled, `restart: false` | 17 |
| 1 s after a cold launch, `restart: false` | 2120 |

The old process has already exited when `terminate` returns, so waiting on its PID saves
nothing. The service instead holds a launch for about 100 ms after a terminate (129 ms at a 0 ms
gap, 73 ms at 50 ms, 32 ms from 100 ms on). `restart: false` waits for a launch or activation
still in progress: about 3.15 s after a cold launch began, up to ~0.8 s after one brought the app
forward.

### Per-call device lookup on a crowded host

iPhone 17 Pro, iOS 27.2 (24B8117), booted, on a host with 90 simulators and 112 AVDs, through a
release `simee serve`, one persistent connection, median of 20 round trips over the socket (the
median of 3 runs, the builds before and after #120 interleaved against the same device), 1-minute
load 10-23 (2026-11-26, M3 Max, macOS 26.6). "Before" sorted every simulator
(`-[SimDeviceSet devices]`) to find one by UDID, listed the AVD home to route each call, and read
the framebuffer size through a remote proxy on every `screen` and tap; "after" looks the UDID up
in the set's dictionary (`devicesByUDID`), stats one `<name>.ini`, and keeps the size per boot
until a rotation or fold. Reproduce: `python3 -I scripts/bench/ios-api.py --suite lookup --calls 20
--baseline <before build>` (the crowded host's 90 simulators and 112 AVDs are not created for you).

| Method | before (ms) | after (ms) |
| --- | --- | --- |
| `location` | 1.54 | 0.66 |
| `screen` | 0.34 | 0.04 |

What `location` has left is the service's own round trip (`host_support_mig_set_location_lat_lon`,
~95% of its samples).

### Android device resolution

How long a call spends finding its device (#256), with 44 AVDs (phones, tablets, watches, TVs and
cars, each with the `config.ini` avdmanager writes) and, in the second half of the table, two
stand-ins for the stock emulator running (a process with a qemu's command line, `-port` from 5900,
holding the AVD's `hardware-qemu.ini.lock`). Linux, 4-vCPU Xeon @ 2.20 GHz VM, 7.8 GB, Ubuntu
22.04, 1-minute load under 3 (2026-11-28). **Not measured on macOS or with a real emulator.**
Medians over 5 rounds of the p50 and p95 of 100 calls, the build before and after alternating.
"Kept" is one connection to a `simee serve` that has been up a second; "one-shot" is a fresh
`simee` process with no server on the socket, so it includes the process's start (`--version` is
the floor: 4.7 ms). The calls fail, and the failure is what is timed, at different points:
`tap` of an exact name fails after the device is resolved and before any network I/O (a stopped
AVD isn't running, and a stand-in is a stock emulator, which refuses input over the display
socket); `booted` fails inside resolution, with no running device ("no device matches `booted`")
or, with 2 running, because it "matches several devices", so no device is picked and nothing
after the lookup runs (`info booted` and `tap booted` in the 2-running column). Reproduce:
`python3 -I scripts/bench/android-resolve.py --baseline <before build>`.

| Call | none running, before → after (ms) | 2 running, before → after (ms) |
| --- | --- | --- |
| kept: `info` of an exact AVD name, p50 / p95 | 0.33 → 0.13 / 0.37 → 0.17 | 0.25 → 0.14 / 0.31 → 0.19 |
| kept: `info` of `booted`, p50 / p95 | 2.10 → 0.36 / 2.39 → 0.40 | 2.02 → 0.39 / 2.23 → 0.52 |
| kept: `devices` with `booted`, p50 / p95 | 2.20 → 0.80 / 2.36 → 1.90 | 2.07 → 0.85 / 2.30 → 1.49 |
| kept: `devices`, p50 / p95 | 3.25 → 2.40 / 5.87 → 2.83 | 3.30 → 2.43 / 5.90 → 2.78 |
| one-shot: `tap` of an exact name, p50 / p95 | 6.89 → 6.54 / 7.42 → 6.71 | 21.2 → 6.7 / 22.3 → 6.9 |
| one-shot: `tap booted`, p50 / p95 | 11.7 → 7.9 / 12.0 → 8.4 | 32.7 → 8.2 / 36.4 → 8.7 |
| one-shot: `list --booted`, p50 / p95 | 11.6 → 11.0 / 12.7 → 11.2 | 32.3 → 11.2 / 34.9 → 11.8 |
| one-shot: `list`, p50 / p95 | 12.1 → 11.5 / 13.3 → 11.7 | 33.1 → 11.7 / 35.8 → 12.3 |

What changed: the stock emulator's process facts (command line, listening ports) are read for the
one PID a lock names, from `/proc/<pid>` on Linux and libproc on macOS, instead of a host-wide
`ps -axo` and `lsof` (~60 ms each on a macOS host with ~1300 processes; `ps` here, with a few
hundred processes, is ~20 ms). A kept server remembers them by (PID, start time). Each AVD's pointer
and `config.ini` are parsed once and then validated by one `stat` (path, mtime, ctime, size, inode); an
exact name is one `stat` of its pointer instead of listing the home; `booted` loads only the
running AVDs' configs.

What is left, measured. Kept `devices` is still about 2 ms (p50 2.01 ms with nothing running and
1.93 with 2 running, p95 2.4 and 2.6; 2.01 and 2.20 on the build before the listing work below,
which is no difference at this sample size: the per-round p50s of the same build range over
0.5–2.3 ms, so none of the kept-connection rows moved by more than noise). Where the time goes in
the server process on the same VM, p50 over 1000 calls, from the `listing_cost` test
(`python3 -I scripts/bench/android-resolve.py --make-home DIR`, wait 3 s, then
`SIMEE_BENCH_SDK=DIR/sdk SIMEE_BENCH_AVD_HOME=DIR/avd cargo test --release -p simee-android
listing_cost -- --ignored --nocapture`): listing the home 0.005 ms, resolving each of the 44 AVDs'
pointer and directory 0.11 ms, each one's lock 0.07 ms, describing each (config `stat`, image
`stat`, the profile and the `DeviceInfo`) 0.23 ms, the whole `devices` 0.44 ms. The same test cut
to `list_avds` and `devices` on the build before (`main` at #383, a copy of the test) gives 0.05–0.10
and 0.59–0.62 ms, so the listing work is worth about 0.15 ms in the server. The rest of the 2 ms
is the 10.7 KB reply: a call that does the same work and returns `[]` (`devices` with `booted`)
takes 0.6–0.7 ms over the socket, and `help`, which computes in 0.1 ms, takes ~0.9 ms to arrive on
this VM. So the listing is under 1 ms of server work and the call is not; getting the call under
1 ms here is a matter of the connection's reply path (`crates/sim-api/src/lib.rs`), which was not
changed. The listing's floor with exact validation is 5 system calls per AVD (pointer, directory,
config, image, lock). The remembered listing of the home is not used when a pointer is a link or
any read failed. `devices` with `booted` is 0.63 / 0.74 ms (none / 2 running) and `info` of
`booted` 0.44 / 0.35 ms, also within noise of the build before.

Each device's `links` in `devices` (#427) cost 0.16 ms of server work with these 44 AVDs, none in a
link: `devices` p50 0.678 → 0.837 ms in the server process (medians of 5 rounds of 1000 calls, the
build before and after alternating; same VM, 2026-12-02, 1-minute load 2.0). `devices` reads each
AVD's `simee/links.json` (absent: one failed open each) from the listing it made already. Without
that reuse, linking the records to their members took a second listing and was 2.9 ms. Reproduce:
the home above, then `SIMEE_BENCH_SDK=DIR/sdk SIMEE_BENCH_AVD_HOME=DIR/avd cargo test --release
-p simee-api devices_links_cost -- --ignored --nocapture`.
A cold one-shot `list` or fuzzy name
reads every AVD's two files (about 700 system calls for 44 AVDs, ~5 ms over the floor); an on-disk
cache would still `stat` each file, and wasn't built. With nothing running, the one-shot exact-name
`tap` is within 1.7 ms of `--version`.

### Introspection: `processes`, `connections`, `kill`, `network_state`

iPhone 17 Pro, iOS 27.2 (24B8117), freshly booted (~205 device processes, ~1200 on the host),
through a release `simee serve`, median of 10 round trips over the socket, the build before and
after #118 against the same device back to back, host load 19–34 (2026-11-27, M3 Max, macOS
26.6.2). `kill` is of a just-launched `com.apple.Preferences`. Host children counted by polling
the server's `proc_listchildpids` every 0.2 ms over 5 calls. Reproduce the times:
`python3 -I scripts/bench/ios-api.py --suite introspection --baseline <before build>`; the spawn
counts were polled by hand and have no script.

| Method | `ps`/`lsof`/`kill` (ms) | libproc (ms) | Host spawns per call, before → after |
| --- | --- | --- | --- |
| `processes` | 141.6 | 3.5 | 2 → 0 |
| `connections` | 190.7 | 2.5 | 3 → 0 |
| `kill` | 126.3 | 2.5 | 2 → 0 |
| `network_state` | 385.4 | 198.6 | 3 → 0 |

For scale, `crash_reports` (a device lookup and a directory listing) takes 1.5 ms on the same
server; the libproc reads themselves take 0.9 ms (`processes`) and 0.5 ms (`connections`) in
process. `network_state`'s remaining
time is its in-device `launchctl getenv` (for `injected`), which runs under the device's
`launchd_sim`, not the server.

### iPad `pointer` click

iPad Pro 13-inch (M5), iOS 27.2 (24B8117), the InputProbe test app (it logs where each click
lands), `pointer` `action: click` through a release `simee serve`, one persistent connection,
20 targets spread over the screen; a fresh server for each of 10 runs (its first click homes),
the first run clicking all 20 targets and the other 9 three. Before and after #122 built from the
same tree into separate target dirs, against the same device back to back (2026-11-27, M3 Max,
macOS 26.6.2). Quiet is host load 9-37 from other work; loaded adds 32 `yes` processes (load
14-96). Before #122 every call homed the pointer; now a server moves on from where its last call
left it, in steps of up to 120 pt instead of 10 pt, and homes on its first call, after a failure
or rotation, and every 100 calls. Reproduce the times: `python3 -I scripts/bench/ios-api.py --suite
pointer --baseline <before build>` (targets spread over the screen with Settings in front). The
placement column needs the InputProbe test app, which isn't in the repository: no script.

| Case | before (ms) | after (ms) |
| --- | --- | --- |
| First click (homes), quiet, median of 10 | 3493 | 1839 |
| Later click, quiet, median of 37 | 3641 | 408 |
| First click (homes), loaded, median of 10 | 3638 | 1849 |
| Later click, loaded, median of 37 | 3803 | 412 |

All 20 clicks landed on their targets in every case: within 0.36 pt (median 0.28) before and
0.10 pt (median 0.00) after, quiet and loaded, read back from the app's log. 120 later clicks to
random points after one homing stayed within 0.32 pt. A later click is now the move (23
reports at most, 16 ms apart, sent against deadlines), 64 ms for the move to land and the 80 ms
press.

### iOS input defaults

iPhone 17 Pro, iOS 27.2 (24B8117), through a release `simee serve`, 2026-11-27, M3 Max (16
CPUs), macOS 26.6. The test app has a UIKit button, a SwiftUI button, a link in a WKWebView, a
UITableView and a UITextField; it logs each one that fires, every touch its window sees (with the
touch's timestamp) and when it goes to the background. "Loaded" adds `yes` processes: 32 for
recognition (1-minute load 20-78), 48 for the timings (load 94-117, above 3x the CPUs); quiet
is load 5-60 from other work while the load average decayed. The recognition and typing tables
need that test app (not in the repository): no script. The per-call timings:
`python3 -I scripts/bench/ios-api.py --suite input --baseline <before build>` (tap, `button
home`, `key`, `type` and `swipe`, with Settings in front instead of the test app).

Recognition, 20 taps or presses per cell, every cell the same quiet and loaded:

| Hold | UIKit button | SwiftUI button | WKWebView link | table row | `home` | `lock` |
| --- | --- | --- | --- | --- | --- | --- |
| 0 ms (down and up back to back) | 20/20 | 20/20 | 20/20 | 20/20 | 20/20 | 20/20 |
| 5, 10, 16 and 30 ms | 20/20 | 20/20 | 20/20 | 20/20 | 20/20 | 20/20 |

Typing a 41-character string with capitals, digits and punctuation (`Teh quick, Brown FOX's 42
jumps: ok? Yes!`) and Return into the text field, 10 times per gap; autocorrect turns it into
`The quick, Brown FOX’s …` every time at 30 ms a key (before) and at every gap below from 1 ms:

| Gap between key reports | quiet | loaded (32) |
| --- | --- | --- |
| 0 ms | 9/10 (one run lost its keys) | 10/10 |
| 1, 2, 3 and 5 ms | 10/10 | 10/10 |

Repeated keys at the 3 ms gap (a key goes up and the same key down again 3 ms later), into a
field that corrects nothing (no autocorrect, capitals, spelling or smart punctuation), 10 runs
each, compared exactly; once at 1-minute load 20-22 and once at 123-167 (other lanes' devices
booting):

| String | load 20-22 | load 123-167 |
| --- | --- | --- |
| `hello` | 10/10 | 10/10 |
| `1000` | 10/10 | 10/10 |
| `pass11` | 10/10 | 10/10 |
| `aaabbb` | 10/10 | 10/10 |
| `Mississippi` | 10/10 | 10/10 |

A `UISwitch` was not in that app, and it ignores a touch that begins and ends within one display
frame. Taps on a `UISwitch` in a UIKit test app that logs its touches and value changes (iPhone 17,
iOS 27.2, 2026-12-24, M3 Max, macOS 26.6; two runs with the holds taken in turn, at 1-minute load
256 and 221 from other work; the app is not in the repository, so no script):

| Hold | switch flipped, first run | second run |
| --- | --- | --- |
| 0 ms | 0/25 | |
| 10 ms (the default until then) | 14/25 | |
| 17 ms | 21/25 | |
| 20 ms | 20/25 | |
| 25 ms | 23/25 | 60/60 |
| 34 ms | 25/25 | 60/60 |
| 40 ms | | 60/60 |
| 50 ms | 25/25 | |

So `tap` holds 40 ms by default since 2026-12-24, two frames and a margin; `hold_ms: 10` still
gives the shorter tap. The timings below are from the 10 ms hold.

The defaults chosen on 2026-11-27 were a 10 ms `tap` hold, a 10 ms hold for `button` `home` and `lock` on an iPhone
or iPad (every other button, Apple TV and Apple Watch keep 80 ms: not measured), and a key report
every 3 ms for `type` and `key`,
sent against deadlines from the first. 10 ms and 3 ms leave a margin over the shortest holds and
gaps that passed everywhere (0 ms and 1 ms). Every iOS touch gesture (`tap`, `swipe`, `touch`,
`stylus`, `remote_swipe`, CarPlay touches) and the Digital Crown now send their samples against
deadlines too ([`sim_core::gesture::pace`](../crates/sim-core/src/gesture.rs)). An explicit
`hold_ms` or `duration_ms` works as before. Per call, median of 10 over one persistent
connection, timed as `scripts/ios-step-bench.py` times its calls, the build before (in its own
target dir) and after against the same device back to back:

| Call | before, quiet | after, quiet | before, loaded | after, loaded |
| --- | --- | --- | --- | --- |
| `tap` (default hold, then 10 ms) | 64.5 ms | 12.6 ms | 65.0 ms | 12.9 ms |
| `button home` (default hold) | 84.1 ms | 13.6 ms | 89.0 ms | 13.9 ms |
| `key` | 37.0 ms | 6.9 ms | 38.3 ms | 8.0 ms |
| `type`, 10 characters | 375.8 ms | 61.2 ms | 395.0 ms | 61.4 ms |
| `type`, 20 characters | 749.4 ms | 121.2 ms | 782.9 ms | 121.2 ms |
| `type`, 20 with capitals and punctuation | 883.4 ms | 151.2 ms | 919.7 ms | 151.4 ms |
| `swipe`, `duration_ms` 300 | 375.8 ms | 320.6 ms | 422.0 ms | 320.7 ms |
| `swipe` 300, touch down to last move as the app saw it | 355.4 ms | 302.1 ms | 397.9 ms | 302.7 ms |

A 300 ms swipe's motion now takes 300 ms within 1% quiet and loaded (it took 18% and 33% longer);
the call ends one sample step (17 ms) after the last move, when the finger lifts, as planned.

### `host_test` on host ART against `bazel test`

A module's unit tests through `simee host-test`, on host ART (the native backend) and through `bazel test` (the stock one):
the whole command's wall time, warm, median of 3 runs a round, 3 rounds. The same tests passed on both. 2026-12-31, M3 Max
(16 CPUs, 128 GB), macOS 27.3.1, simee f6a16d4f6, quiet-host protocol.

| Module of `ondevice/android` | Tests | Processes | host ART, s | `bazel test`, s |
| --- | ---: | ---: | ---: | ---: |
| `:playground:demos` | 19 | 1 | 0.41 | 0.74 |
| `:test-plan-validation` | 126 | 1 | 0.83 | 1.09 |
| `:protocol` | 17,073 | 1 | 11.20 | 6.21 |
| `:protocol` | 17,073 | 2 | 8.29 | 5.87 |

host ART is faster on the two small modules and slower on `:protocol`.

`scripts/bench/host-test.sh`

### iOS gestures

One call each through a release `simee serve`, iPhone 17 Pro on iOS 27.2, median of 10 calls a round, 3 rounds,
2026-12-31, M3 Max (16 CPUs, 128 GB), macOS 27.3.1, simee f6a16d4f6, quiet-host protocol. A call takes as long as the
gesture it plays plus simee's own time. `simctl` has no touch input, so there is no stock value.

| Call | Planned gesture, ms | Call, ms |
| --- | ---: | ---: |
| `tap` (default hold) | 40 | 49.1 |
| `swipe` | 300 | 324 |
| `pinch` | 300 | 323 |
| `multi_touch` tap, 2 / 5 fingers | 50 | 58.3 / 59.6 |
| `multi_touch` swipe, 2 fingers | 300 | 325 |
| `drag_path`, 3 points | 400 | 408 |
| `drag_and_drop` (defaults) | 1300 | 1309 |

`python3 -I scripts/bench/ios-api.py --suite gestures`

## Desktop: Rune's native Metal backend against wgpu

What the desktop window cost on wgpu's Metal backend against Rune's native Metal backend, the
default. Rune has since retired wgpu, so the comparison can't be run again (#3613). Both drew the 3D device view since anomalyco/rune#2563 (#193);
its headless cost on each is in [desktop.md](desktop.md#3d-device-view). The flat view is the same in
both. Apple M3 Max (Mac15,9, 16 CPUs), macOS 26.6.2, Rune `f6f6e04`, 2026-11-27. Each value is the
median of 5 runs per backend, run alternately (metal then wgpu, then wgpu then metal). The 1-minute
load average at the start of the runs was 5 to 11 for iOS and 8 to 22 for Android. Two Android
pairs that started at load 48 to 140 were run again. CPU and GPU are percentages of one core and of
the GPU. GPU time is the process's `accumulatedGPUTime` from `ioreg -c AGXDeviceUserClient`.

| Measure | iOS: Metal | iOS: wgpu | Android: Metal | Android: wgpu |
| --- | --- | --- | --- | --- |
| Launch to first presented frame | 111 ms | 106 ms | 117 ms | 119 ms |
| Idle CPU (static screen, 20 s) | 1.00% | 1.10% | 0.65% | 0.60% |
| Idle GPU | 0.63% | 0.66% | 0.00% | 0.00% |
| CPU during swipes (20 swipes, 20 s) | 10.0% | 11.6% | 20.5% | 18.8% |
| GPU during swipes | 8.4% | 9.2% | 11.3% | 10.8% |
| Frames drawn during swipes | 1,277 | 1,265 | 1,363 | 1,364 |
| Frame time (start to present), p50 / p95 | 1.24 / 1.51 ms | 1.34 / 1.58 ms | 1.45 / 2.47 ms | 1.26 / 1.89 ms |
| Gap between frames during swipes, p50 / p95 | 9.3 / 18.4 ms | 9.4 / 20.5 ms | 9.8 / 24.0 ms | 9.9 / 23.9 ms |
| Resident memory after the swipes | 126 MiB | 134 MiB | 164 MiB | 176 MiB |

Devices: an iPhone 17 Pro on iOS 27.2 (simulator), and an API 36 `google_apis` phone at
1080x2400 on emu. The iOS window draws about 3 frames a second while idle and the Android one
none, on both backends. In window screenshots (`screencapture -l`), all 10 iOS idle shots are
byte-identical across backends, and so are the Android shots taken in the same device state. Shots
after a swipe, Home, Rotate (portrait to landscape and back, Safari and Android Settings) and the
bezel match byte for byte, except where the device's own content changed between runs (Safari's
favicons loading, a notification's age). Input through the window works the same on both backends.

The measuring build is `cargo build --release --features tooling,rune/frame-profile` (Rune's
per-frame log, `RUNE_FRAME_LOG`; `--window-script` replays the swipes as window drags). Each run
starts the window with `RUNE_GPU_BACKEND=<metal|wgpu> SIMEE_DEVICE=<device>`. Run times are counted
from the first frame: idle from 10 to 30 s, a screenshot at 31 s, then swipes from 32 to 52 s, one
drag on `device-screen` a second (iOS left and right, Android up and down). The shipped build
without `frame-profile` was not measured.

No script: the runs open the desktop window on the host's display with a device booted, drive it
with a Rune `--window-script` file and read Rune's per-frame log and `ioreg`; the script files and
the log parser used weren't checked in. The setup above is what to rebuild.

## Video encode (H.264, VideoToolbox)

`simee-encode` turning a device's frames into H.264 for the WebRTC publisher: 10 s per run with a
swipe every 0.7 s, medians of 3 rounds, defaults (Constrained Baseline, 4 Mbit/s average, IDR every
2 s), 2026-11-27, Apple M3 Max (Mac15,9), macOS 26.6.2, hardware encoder. Reproduce:
`scripts/bench/encode.sh --udid <booted iPhone>` or `--avd <running AVD>`. The method, the full
tables (latency p95, picture step, output rate, IDR sizes) and what the numbers say are in
[streaming.md](streaming.md#encode-cost); the tablet and iPad rows are not measured yet.

| Device, size, fps cap | Encoded, fps | Encode latency p50, ms | Encoding process CPU, % of a core |
| --- | --- | --- | --- |
| iPhone 17 Pro, 1206x2622, 30 | 26.8 | 17.28 | 2.7 |
| iPhone 17 Pro, 1206x2622, 60 | 46.4 | 17.20 | 4.0 |
| iPhone 17 Pro, 588x1280, 30 | 26.9 | 6.07 | 2.8 |
| iPhone 17 Pro, 588x1280, 60 | 46.8 | 6.06 | 4.2 |
| Android API 36, 1080x2400, 30 | 26.9 | 14.51 | 8.5 |
| Android API 36, 1080x2400, 60 | 45.7 | 14.45 | 9.8 |
| Android API 36, 576x1280, 30 | 22.1 | 5.80 | 6.9 |
| Android API 36, 576x1280, 60 | 37.3 | 5.77 | 8.1 |

## Video encode (H.264, OpenH264 on Linux)

`simee-encode`'s Linux encoder (OpenH264 built from source, `--features openh264`) on synthetic
phone screens, no device: an app drawer scrolling on a 1080x2400 screen presented at 60 fps,
encoded through the real loop, 10 s per run, medians of 3 rounds, defaults (Constrained Baseline,
4 Mbit/s average, IDR every 2 s), OpenH264 built with `nasm`, 2026-11-27. Host: a Linux VM,
Intel Xeon @ 2.20 GHz, 4 vCPUs, 3.8 GB, Ubuntu 22.04, kernel 6.1.189. Reproduce:
`scripts/bench/encode-linux.sh` (`OPENH264_NO_ASM=1` for the no-`nasm` row). Latency includes the
color conversion and scaling. The method, PSNR, bitrate and IDR sizes, and what the numbers say
are in [streaming.md](streaming.md#encode-cost-on-linux). Synthetic screens, so a real device's
bitrate will differ; this VM's numbers are not comparable with the Apple M3 Max rows above, and
aarch64 speed is not measured.

| Screen, size, fps cap | Encoded, fps | Encode latency p50, ms | Process CPU, % of a core |
| --- | --- | --- | --- |
| 1080x2400, 30 | 28.8 | 26.12 | 82 |
| 1080x2400, 60 | 28.4 | 36.54 | 99 |
| 1080x2400 capped at 1280 (576x1280), 30 | 29.8 | 22.39 | 68 |
| 1080x2400 capped at 1280 (576x1280), 60 | 58.7 | 14.17 | 86 |
| 1080x2400, 30, built without `nasm` | 13.6 | 61.82 | 100 |
| 1080x2400 capped at 1280, 30, built without `nasm` | 24.6 | 35.00 | 98 |

## CLI cold start

What one `simee` process costs a script step besides the device (#3017). Linux VM (cloud): a 4-vCPU
Xeon @ 2.10 GHz, 15.7 GB, Ubuntu 24.04.5 (kernel 6.18), not a Mac. A run on this kind of host is
publishable only when `summarize.py check` passes it (the quiet gate included); a run without the
gate, or one it rejects, doesn't replace these numbers. Release builds of simee d811722 (before) and
d811722 with the clap fast path (after), 2026-12-10, quiet gate passed (1-minute load 0.73 to 0.85).
Medians of 5 rounds, each the median of 30 runs after 5 warm-ups (hyperfine `-N`), the builds
alternating. The screenshot is forwarded to that build's `simee serve` on a private socket, with a
fake emu console behind it that writes a 2x1 PNG at once, so the row is the CLI process and one
socket round trip, not a device:

| Command | simee | simee before |
| --- | --- | --- |
| `simee screenshot <avd> <file>`, forwarded | 4.66 ms | 6.62 ms |
| `simee --version` | 3.48 ms | 3.56 ms |
| `simee help` | 4.39 ms | 4.22 ms |
| `/bin/true` (starting any process) | 1.32 ms | |

Before the change, every command built clap's whole tree (every subcommand's arguments) before
looking at one: `perf stat` on the forwarded screenshot counted 4.68 ms of task clock and 855
page faults; with the hot commands (`screenshot`, `tap`, `swipe`, `button`, `type`, `key`,
`open-url`, `launch`, `terminate`) parsed without the tree when they carry only positional
arguments, 2.73 ms and 366. `--version`, `help` and any command with a flag still build it, so
their rows don't move. Reproduce: `scripts/bench/cli-start.sh --rounds 5 --runs 30 --baseline
<before>/simee`, then `python3 -I scripts/bench/summarize.py check <result.json>` (publishable).

## Prototypes: stamping an app

The time `prototype_stamp` takes to turn a spec into a signed Android app (#4050). Apple M3 Max, 16 CPUs,
128 GB, macOS 27.3.1, 2026-12-28, release build of simee f014ba054, quiet gate passed (1-minute load 7.79 to
6.98). Medians of 3 rounds, each the median of 20 runs after 3 warm-ups (hyperfine `-N`), forwarded to a
`simee serve`. A run is one CLI process: the spec's checks, the app written with its icon, signed and saved over
the last one. The spec is one small screen without images. No device is used, so installing isn't included.

| Template | Its APK | `prototype_stamp` | Rounds |
| --- | ---: | ---: | --- |
| `base` | 5,532,170 B | 20.2 ms | 20.2, 19.9, 20.2 |
| `map` | 23,896,342 B | 47.3 ms | 47.3, 47.5, 47.2 |
| none: `simee call help`, the process and the socket alone | | 7.0 ms | 7.1, 7.0, 7.0 |

The stock tools have no such command. The signing key was made before the first run. Reproduce:
`scripts/bench/prototype-stamp.sh --template <base.apk> --map-template <map.apk>`, then
`python3 -I scripts/bench/summarize.py check <result.json>`.

## MCP server

What the MCP server's protocol layer costs to build, against the official Rust SDK. Linux VM,
4 vCPUs, 2026-11-26, `CARGO_BUILD_JOBS=2`, rustc 1.99.1.

| Measure | `sim-mcp` (hand-written, on `serde_json`) | `rmcp` 3.11 |
| --- | --- | --- |
| Crates added to `Cargo.lock` | 1 (`sim-mcp`) | 75 in the normal dependency tree |
| Clean dev build of a program that depends on it, empty `main` | not measured alone: 0 new dependencies to build | 41 s wall (62 s user, 11 s system) |

`rmcp` was built from a scratch package with `rmcp = { version = "3.11", default-features = false,
features = ["server", "transport-io"] }` and `tokio` with `rt`, `macros` and `io-std`; the crate
count is `cargo tree --prefix none -e normal | sort -u | wc -l` in it (145 with its dev
dependencies). `Cargo.lock` has 140 packages in all. Reproduce: `scripts/bench/mcp-build.sh`
(it downloads `rmcp` into cargo's cache; nothing is added to this repository). Why this decides the protocol layer:
[mcp.md](mcp.md#why-the-protocol-layer-is-hand-written).

### MCP tools/list

**Not publishable:** this run didn't pass the quiet-host gate, so it isn't in the summary table above; a gated run replaces it.

What one `tools/list` costs through the server (`Server::handle_line`, parse to the reply's line
written), against the real method table and the `sim-api` backend. Linux VM (cloud), 4 vCPUs
(Xeon @ 2.30 GHz, Linux 6.18), 2026-12-10, release build; each figure is the median of 200 calls,
and the table gives the median of 3 runs. Not run through the quiet-host gate (an ad hoc
`cargo test`, load average under 2). "Before" is `main` at d811722, which built every tool's
description, input schema, annotations and output schema on each call and looked a `tools/call`
name up by scanning the table; "after" builds each list once per toolsets, era and output-schema
flag and keeps the names in a set ([#3016](https://github.com/auto-mobile-oss/simee/issues/3016)).

| Measure | before | after |
| --- | ---: | ---: |
| `tools/list`, all toolsets (275 tools) | 22.3 ms | 10.9 ms |
| `tools/list`, `core` (22 tools) | 1.09 ms | 0.51 ms |
| `is_tool`, per name | 0.075 µs | 0.016 µs |

What is left is copying and writing the reply: the all-toolsets list is 565 KB of JSON, about
3 ms to copy for the client's policy and 1.4 ms to serialize. A test checks the cached list is
byte-identical to a built one for every toolset and revision. Reproduce:
`cargo test --release -p simee-mcp --lib tools_list_overhead -- --ignored --nocapture`.

## MCP idle subscription

What a subscribed resource costs while nothing changes: the watch thread's own wake-ups and CPU
(`/proc/self/task/<tid>`), over 10 s after a 0.5 s settle, against a fake backend that answers at
once, so it is the watcher and not the device. Linux VM, 4 vCPUs (Xeon @ 2.2 GHz, Linux 6.1),
2026-11-27, release build, one run each (the numbers are counts, not timings). "Before" is
`main` at 6ad2666, whose watcher slept in 10 ms steps and compared the clock, with the same test
body copied in (the old `spawn` took one interval, 1 s).

| Subscribed to | Wake-ups a second, before | after | CPU in 10 s, before | after | Reads in 10 s |
| --- | ---: | ---: | ---: | ---: | ---: |
| one screen | 98.5 | 1.0 | 40 ms | 0 ms (under the 10 ms tick) | 11 |
| the resource list | 98.2 | 1.0 | 40 ms | 0 ms | 11 |
| one screen and the list | 98.5 | 1.0 | 40 ms | 0 ms | 22 |

The reads are the real cost on a device: a subscribed screen is one `screenshot` a second at the
default pace (`SIMEE_MCP_SCREEN_FPS` raises or lowers it), and each is the call timed in
[Time per automation step](#ios-simee-against-simctl). The host CPU of a subscribed screen on a
device is [not yet measured](#not-yet-measured). A resource nobody subscribed to costs nothing:
the server has no thread and makes no read (a test counts the backend's calls).

## Desktop: Android frame hand-off

Linux VM (4 vCPU, 3.8 GiB, Mesa lavapipe Vulkan), not the Mac the other sections use, 2026-11-28.
[research/frame-bench](research/frame-bench) streams 1080x2400 RGBA frames through Rune's `Pixels`
exactly as `desktop/src/android.rs` does: each frame is read into the spare buffer that
`Pixels::replace` handed back, then the window's frame (layout, upload, draw, submit, wait into a
108x240 target). Rune `e08594ce` is main's pin and `e9233e38` the new one (Rune #2688, which drops
the CPU page buffers from the image atlas and uploads rows straight from the `Pixels` frame). Both
columns were built and run for this table. 300 frames after 20 warm-up, three interleaved runs each.

| Per changed frame | Rune `e08594ce` | Rune `e9233e38` |
|---|---|---|
| Atlas page copy (`rt.frame`), median | 3.0 / 3.2 / 3.0 ms | **0.12 / 0.11 / 0.11 ms** |
| Whole frame, median | 19.0 / 19.2 / 19.0 ms | **16.3 / 16.1 / 15.9 ms** |
| Process CPU | 37.7 / 36.9 / 37.2 ms | **34.9 / 34.4 / 34.1 ms** |
| Peak RSS | 191 / 191 / 191 MB | **181 / 181 / 181 MB** |
| Frames that needed a fresh 10 MB buffer | 0 of 300 | 0 of 300 |

Only the atlas-copy row is Rune #2688's doing; the other rows also include whatever else changed in
`render/upload.rs` between the two revs.

**Buffer recycling under contention.** At the new rev the atlas holds a frame's buffer until its
upload finishes, so a frame that arrives in that window gets no spare back and `android.rs` allocates
a fresh one (`newest_frame_into` with an empty `spare`). `frame-bench contend 600` runs a producer at
60 fps against back-to-back window frames, the app's two threads: it needed a fresh buffer 2, 2 and 2
times at `e08594ce` and 3, 3 and 3 times at `e9233e38` (the first frames, which start with an empty
spare, count in both). That is one extra allocation per run of 312 to 324 frames, so recycling still
holds and the app is unchanged. `Pixels::replace` stayed under 0.05 ms at both revs.

```bash
cd docs/research/frame-bench && cargo run --release -- render 300   # per-phase times
cd docs/research/frame-bench && cargo run --release -- contend 600  # producer against the window
```

The upload (13 ms) is unchanged and lavapipe always stages it; a Mac's Metal backend may take the
in-place path and is not measured here.

## Build times (local)

Apple silicon Mac, 16 CPUs, macOS 26.6, 2026-11-26. The host was heavily loaded by other builds
the whole time (load average 50 to 700), so wall-clock time is not comparable between runs; the
rows give CPU seconds (user plus system of the build and its children, from `getrusage`), which
load does not inflate. Each is a clean build into an empty target directory; "before" and
"after" were run alternately, twice, and the range is both runs. Wall-clock times under that load
were 20 to 34 s before and 10 to 14 s after for the workspace, 114 s before and 37 to 42 s after for the desktop.

| Build | Before | After | Command |
|---|---|---|---|
| Workspace test build, clean | 131 to 136 CPU s | 74 to 77 CPU s | `cargo test --no-run` |
| Desktop test build, clean | 614 CPU s | 147 CPU s | `cd desktop && cargo test --no-run` |
| Workspace test run, warm | 12.5 to 13.7 s | 13.0 to 13.9 s | `cargo test --workspace` |
| Desktop test run, warm | 0.55 to 0.99 s | 1.06 to 1.41 s | `cd desktop && cargo test` |

Reproduce the clean builds: `scripts/bench/build-times.sh --only "workspace desktop"` ("before" is
#57's parent, from its own checkout). The same script measures the incremental and `check.sh`
rows owed (`--only "leaf core check"`).

What changed: the workspace's `dev` profile built every dependency at opt-level 2; it now builds
them at 0 and keeps 2 or 3 only for the ones on a runtime path (zlib-rs and flate2 for the kernel's
gunzip, smoltcp, crc32fast, adler2, base64, cpal, and the PNG crates that already had it). The
desktop's `test` profile builds its dependencies (Rune's GPU stack) at 0: its view tests run in
about a second either way. `cargo build` and `cargo run` in the desktop keep opt-level 2, since a
debug window has to stay smooth.

Measured and left alone:

| Build | Result | Command |
|---|---|---|
| Release `emu`, clean | 13 s wall (57 CPU s) at load 17; release settings unchanged | `cargo build --release -p simee-emu` |

Incremental rebuilds and `scripts/check.sh` are not rows here: the 2026-11-26 run above did not
measure them under the quiet-host protocol, and [build.md](build.md) (#258) found that
`codegen-units = 16` shortens the `sim-core` rebuild, which the earlier "no profile change helps
it" did not allow for. They are under [Not yet measured](benchmarks-pending.md) until a quiet-host
run publishes them. The clean-build wins are what a fresh checkout, a CI cache miss or a Rune bump
pays; the incremental loop is what an edit pays.

### One integration-test binary for `simee-prototype` (#1656)

A Linux VM (Hive worker: 4 vCPU Xeon @ 2.2 GHz, 15.8 GB, kernel 6.1), rustc 1.99.1, 2026-12-20, each run
through the quiet-host gate (`summarize.py check`: publishable). The crate's 28 `tests/*.rs` files
linked 28 binaries; they are modules of one `tests/it` binary now (the same 388 tests pass). The row
is `scripts/bench/build-times.sh --only inc-prototype --rounds 3` (a warm `cargo test --workspace
--no-run`, then one timed after a one-line change to `crates/sim-prototype/src/lib.rs`: five crates
rebuild, and the others' time is in the number), run on `main` (`e03a126`), on the change and on
`main` again, one after another, not alternated within a run.

| Build | Before | After | Command |
|---|---|---|---|
| Workspace test build after a `sim-prototype` edit | 33.7 s (40.3, 33.7, 33.1); again 34.9 s (36.9, 34.9, 32.5) | 30.6 s (34.1, 28.3, 30.6) | `scripts/bench/build-times.sh --only inc-prototype --rounds 3` |

The six runs before range from 32.5 to 40.3 s (median 34.3 s), the three after from 28.3 to 34.1 s:
11% under the median, with ranges that overlap at the top. The crate alone shows the mechanism
more plainly ([build.md](build.md#one-test-binary-per-crate-1656): 4.95 s to 3.65 s, and half the
`target/debug`).

### Shared sccache across worktrees (internal)

An internal measurement of a local dev build, not a published comparison and not quiet-gated:
the shared lane Mac (Apple M3 Max, 16 CPUs, 128 GB, macOS 26.6.2) on 2026-12-08, with other
lanes building throughout (1-minute load average 6 to 21), rustc 1.99.1, sccache 0.21.0 with
a local-disk cache. Each row is `cargo build -q -p simee-core -p simee-api`, `hyperfine --runs 3`,
median, with `--prepare` emptying the target dir (`--prepare` also emptied the cache for the cold
rows). How to opt in and the recommendation: [development.md](development.md#shared-sccache).
It stays under [Not yet measured](benchmarks-pending.md) for a quiet-host run.

| Build | Wall (median of 3) | sccache hits | Environment |
|---|---|---|---|
| Empty target, no sccache | 30.3 s and 31.6 s (two sets) | | `RUSTC_WRAPPER=` |
| Empty target, no sccache, incremental off | 21.8 s | | `CARGO_INCREMENTAL=0` |
| Empty target, cold cache | 26.4 s | 0 of 151 | `RUSTC_WRAPPER=sccache` |
| Empty target, cold cache, incremental off | 25.1 s | 0 of 169 | `scripts/sccache-env.sh --lane` |
| Empty target, warm cache | 22.8 s | 150 of 151 (54 not cacheable, 18 of them incremental) | `RUSTC_WRAPPER=sccache` |
| Empty target, warm cache, incremental off | 3.7 s | 168 of 169 | `--lane` |
| Another checkout path, its own target, warm cache, incremental off | 5.2 s (one run) | 168 of 169 | `--lane` |
| The same without `SCCACHE_BASEDIRS` | 24.3 s (one run) | 141 of 169 | `--lane`, `SCCACHE_BASEDIRS=` |
| Seeded target (APFS clone, workspace units stripped as `worktree-init.sh` does), no sccache | 22.4 s | | `RUSTC_WRAPPER=` |
| Seeded, no sccache, incremental off | 18.8 s | | `CARGO_INCREMENTAL=0` |
| Seeded, warm cache | 21.4 s | none requested (dependencies fresh) | `RUSTC_WRAPPER=sccache` |
| Seeded, warm cache, incremental off | 2.0 s (first run 20.0 s) | 18 of 18 | `--lane` |
| Edit loop: a comment appended to `sim-core`'s `lib.rs`, warm target | 4.0 s | | no sccache |
| The same with sccache | 3.7 s | | `RUSTC_WRAPPER=sccache` |
| The same, incremental off | 20.2 s | | `CARGO_INCREMENTAL=0` |

Disk: one build of this set stores 113 MiB in the cache with incremental kept and 179 MiB with it
off; the target dir is 1.8 GB and 964 MB. Reproduce a row with
`hyperfine --runs 3 --prepare 'rm -rf $T' "scripts/sccache-env.sh --lane run -- env CARGO_TARGET_DIR=$T cargo build -q -p simee-core -p simee-api"`
(drop `--lane` or the script for the other rows; `sccache --zero-stats` in `--prepare` and
`sccache --show-stats` after give the hits).

## iOS: the slim profile's jobs (62 against 74)

Moved from [farm.md](farm.md#the-slim-profile), which explains which jobs and why.
`boot --profile slim --settle`, fresh clones of a booted-once template, the 62-job profile against
the 74-job one (#222), 3 interleaved rounds each, 2026-11-27, M3 Max (16 CPUs, macOS 26.6), 1-minute
load 8-21, median (runs):

| runtime, settle judged on | | settled | CPU-s to settle | background CPU-s | processes |
| --- | --- | --- | --- | --- | --- |
| iOS 27.2, foreground (default) | 62 jobs | 33.2 s (40.3, 32.2, 33.2) | 112.0 | 25.1 | 114 |
| | 74 jobs | 20.1 s (20.1, 20.1, 22.3) | 82.3 | 8.6 | 95-96 |
| iOS 27.2, all CPU | 62 jobs | 38.9 s (38.9, 26.2, 39.5) | 114.6 | 26.2 | 108-113 |
| | 74 jobs | 30.2 s (20.0, 30.3, 30.2) | 82.0 | 10.3 | 93-94 |
| iOS 18.6, foreground (default) | 62 jobs | 25.5 s (20.8, 30.6, 25.5) | 42.1 | 13.3 | 91-97 |
| | 74 jobs | 19.7 s (29.3, 19.7, 17.5) | 36.6 | 9.4 | 79-84 |
| iOS 18.6, all CPU | 62 jobs | 31.5 s (30.7, 31.5, 31.6) | 44.0 | 14.5 | 97-102 |
| | 74 jobs | 19.4 s (19.4, 19.6, 18.5) | 33.2 | 8.2 | 79 |

```bash
scripts/bench/ios-settle.sh --baseline <62-job build> --settle-cpu foreground   # and --settle-cpu all
scripts/bench/ios-settle.sh --baseline <62-job build> --runtime com.apple.CoreSimulator.SimRuntime.iOS-18-6
```

The settle tables of [farm.md](farm.md) (fresh devices and clones at N = 1 to 8, the K sweep,
warm reboots) were measured with `scripts/farm-bench-ios.sh` as farm.md's "Benchmark" section
gives; `scripts/bench/ios-farm.sh` runs its clone mode with a template it creates.

## iOS: app preferences

Moved from [ios.md](ios.md#app-preferences) (#178), which describes the backend. iPhone 17
Pro, iOS 27.2, M3 Max, 2026-11-27, a test app reading and writing an app-group suite, through
`simee serve`, round trips over the socket:

| Call | Median |
| --- | --- |
| `prefs_read` of one store | 0.11 ms (n=20) |
| `prefs_read` of every store (3) | 0.27 ms (n=10) |
| `prefs_stores`, warm | 0.13 ms (n=10) |
| `prefs_stores`, first call in a process | 133 ms (n=1) |
| `prefs_read {fresh: true}` (one in-device spawn) | 182 ms (n=5) |
| A 10-key write batch | 180-187 ms; the running app had every key 1.7 ms after the call returned |
| Feed through the files (its fallback): cfprefsd writes the file to the feed's event | 1.0 ms (0.8–1.1, n=6) |
| Feed through the files (its fallback): an in-app write to the event | 1.5 s from the newest write a flush covers, 8.5 s from the oldest (n=6): cfprefsd flushes about every 10 s |
| Feed end after `simctl shutdown` begins | 3.5 s |

The feed rows are the file path the feed falls back to; since #235 it hears in-app writes through
an in-device observer of cfprefsd, whose latency is under "Not yet measured".

Reproduce the reads: `python3 -I scripts/bench/ios-api.py --suite prefs --bundle <app>` (default
Settings, whose stores differ from the test app's). `python3 -I scripts/bench/ios-api.py --suite
prefs-app` (it builds and installs the test app in `scripts/bench/ios-prefs-app/`) measures single
writes of each type and a delete to the running app having them, and the feed through its in-device
observer (the "Not yet measured" entry); it reproduces neither the 10-key batch row nor the
file-fallback feed rows, which have no script.

## iOS: memory tools

Moved from [api.md](api.md) (#183). Apple M3 Max, 16 CPUs, macOS 26.6.2, iOS 26.5 iPhone 17
simulator, 2026-11-27; a small test app with 20 leaks, 13 k heap nodes and 1.8 MB malloced,
launched with stack logging; median of 3 warm-server calls; wall from `/usr/bin/time` on `simee
call`, CPU the server's user and system time including the tool it reaped:

| Method | Wall | CPU |
| --- | --- | --- |
| `mem_leaks` | 2.30 s | 2.28 s |
| `mem_heap` | 1.75 s | 1.73 s |
| `mem_vmmap` | 0.60 s | 0.58 s |
| `mem_history` | 0.73 s | 0.71 s |

The time grows with the app's heap. Reproduce on Settings (a bigger heap than the test app, so
slower): `python3 -I scripts/bench/ios-api.py --suite mem`; `mem_history` needs a leaked address
from the test app and has no script.

## iOS: an app without a simulator (experimental)

`simee host-app` ([host-app.md](host-app.md)) starts an app built for the simulator on the installed iOS runtime's libraries, in a
sandbox, with no simulator booted. It is experimental. Beside it, the same app started with `simctl launch` on a simulator that is
already booted and calm. Apple M3 Max, 16 CPUs, 128 GB, macOS 27.3.1 with System Integrity Protection off, iOS 27.2, iPhone 17 Pro,
2026-12-29, simee ad2c03a66; quiet gate passed; medians of 5 rounds, with the lowest and highest:

| Measure | `simee host-app` | Simulator, already booted |
| --- | --- | --- |
| Command to the app's first frame | 0.526 s (0.496–0.557) | 0.448 s (0.429–0.467) |
| App process to its first frame | 0.358 s (0.340–0.370) | 0.335 s (0.322–0.353) |
| Command to a picture of the app on the disk | 2.709 s (2.667–2.830) | 0.853 s (0.838–0.924) |
| Memory of the app's process | 21 MB | 13 MB |
| Memory of all it runs on | 58 MB | 2,745 MB (2,744–2,745) |
| Processes | 4 | 313 |

**The simulator's boot is in none of its times.** Its first boot took 15.6 s, and it was calm (under 25% of a core) another 90 s later,
both seen once. host-app has no boot. On a simulator that is already running, the app shows its first frame sooner and a picture of it
is there three times as fast.

host-app's picture comes late because it waits until the screen stands still and until iOS has loaded the libraries that list the
screen's elements, which every step answers with. `simctl io screenshot` does neither. Those libraries are also in the memory of
host-app's app: the simulator's app hasn't loaded them, as nothing asked for its elements.

The app is `scripts/bench/ios-first-frame-app`: one screen with a Metal layer and labels. The simulator stays booted during host-app's
rounds. Memory is each process's `footprint` 4 s after the command; the Mac's services that simulators share aren't in it. The first
`host-app` after an install or an Xcode change also builds a small library, which isn't in these times.

Reproduce: `scripts/bench/ios-first-frame.sh --rounds 5`.

## Methods: app-start timing

`startup_time` (#166) times `runs` starts of one kind and reports the median and the p90
(nearest rank). The two platforms measure different things, because only Android reports its own
launch time:

- **Android: `am start -W` `TotalTime`.** It equals the `Displayed` line the activity manager logs
  (`Displayed <activity>: +522ms`), measured on API 36 for a cold, a warm and a hot start; a hot
  start draws nothing again and logs no `Displayed` line, but `am start -W` still reports it.
  Cold is `am start -W -S` (the app is stopped first). Warm is Back, then a start: the activity is
  gone and the process lives. Hot is Home, then a start. Each key gets 0.7 s to settle before the
  timed start. `LaunchState` (`COLD`, `WARM`, `HOT`) is checked against the kind asked for, and a
  start that was another kind is dropped, not averaged in. `fully_drawn: true` adds the time to the app's
  `reportFullyDrawn()`, from ActivityManager's `Fully drawn` line, which only an app that calls it logs.
  `compilation` runs `cmd package compile -m <filter> -f` first, and `drop_caches` writes
  `/proc/sys/vm/drop_caches` as root after stopping the app: without it a repeated cold start reads the APK from memory.
- **iOS: content ready, not the screen.** The time from the `launch` call to FrontBoard's
  `scene content state changed: ready` for the app's scene, which SpringBoard logs once the app
  has committed its first frame to it. An in-device `log stream` (ndjson) carries the line; its
  `machTimestamp` and the launch's moment are both read on the host's continuous clock. The screen
  can't tell the app's frame apart: on iOS 27.2 the system's launch animation changes it about
  every 33 ms from about 85 ms to about 580 ms on every kind of start, and SpringBoard shows the
  app's saved snapshot while it runs, so a screen-based time was about 590 ms for cold, warm and hot
  alike for Settings (issue #2968) while its first Core Animation commit came 2.5 s in. The screen is still
  read: its first change is `os_transition_median_ms` and its last change before it held still for
  `settle_ms` is `screen_settled_median_ms`, which becomes the answer (the `method` says so) on a
  runtime that logs no content state. Cold never reboots the device: before each start it
  terminates the app if it runs and waits until the app's process has left the device, so the timed
  launch starts it. Warm does the same after one untimed launch in the call, and that is the only
  difference: cold's first start is the call's first launch of the app, warm's follows the untimed
  one (the app's files in the host's page cache), and every later start of either kind follows the
  previous start's launch and terminate. A simulator keeps no cache of one app that can be dropped
  short of a reboot (the daemons it warmed, SpringBoard's and RunningBoard's state), and the host's
  file cache, which every simulator shares, can't be dropped without root. Hot starts it once, then
  presses Home before each start and fronts it with `launch {restart: false}`; a start that finds a
  new process (the system ended the backgrounded app) fails rather than being counted as hot. The
  number is not comparable with Android's `TotalTime`: it includes the `launch` call's own time.

The measured rows are under "Not yet measured".

## Research measurements

These have their own methods in their own pages and aren't comparisons with the stock tools:
[research/software-mode-profile.md](research/software-mode-profile.md) (where software mode's
time goes, §2 reproduces it) and [research/netshape-overhead.md](research/netshape-overhead.md)
(the injected shaper's cost per call, its "Reproduce with" block). The mechanism numbers in
[android.md](android.md#performance-notes) are measured where they are stated.

## Numbers only in pull requests

Measured in a pull request and not carried into the docs; none is quoted anywhere. Each is the
PR's own before/after, with no script unless named:

- [#1689](https://github.com/auto-mobile-oss/simee/pull/1689): an iOS kept log stream's 16 MiB ring full of
  120-byte lines held 31.5 MB of heap (1.88x its budget) before and 16.4 MB (0.98x) after, counted
  by `allocation-counter` on a Linux VM (2026-12-02). `cargo test -p simee-core --lib log_stream
  -- --nocapture a_full_ring` prints the after.
- [#143](https://github.com/auto-mobile-oss/simee/pull/143): a screenshot through the socket as base64,
  binary and a `path` the server writes (8.8, 3.9, 1.5 ms). `scripts/ios-step-bench.py` times the
  base64 and `path` forms.
- [#138](https://github.com/auto-mobile-oss/simee/pull/138): `logs` with `stream: true`, 1.3 ms after the
  first call against ~760 ms.
- [#134](https://github.com/auto-mobile-oss/simee/pull/134): an in-process `simee tap` / `key` (307.5 /
  291.6 to 199.6 / 190.4 ms). `scripts/bench/ios-command.sh` times the in-process tap.
- [#132](https://github.com/auto-mobile-oss/simee/pull/132): `encode_png` before and after (6.26 to 2.91 ms
  at 2480x1740). `scripts/bench/host-paths.sh --only frame` prints both encoders.
- The first performance rounds, #9 to #16 and #26 to #28 (2026-11-23 and 24): superseded by the
  tables above where they overlap.

## Desktop: environment effects

The cost of the glass layer over the live screen in the 3D view ([desktop.md](desktop.md#environment-effects),
#1378). **Not publishable and not the 60 fps claim:** it is a headless software-rasterizer run on a
Linux VM, with no quiet-host gate (`scripts/bench/quiet.sh`) and no Apple GPU. The hard requirement
(60 fps or more at the default window on an M1 with one device) is under "Not yet measured" below.

Linux 6.1 VM, 4 vCPU (Intel Xeon @ 2.4 GHz), Mesa 23.2.1 lavapipe (CPU Vulkan), 2026-12-01,
`cargo build --release --features tooling`. Rune's per-frame "frame cpu" for 20 forced frames of
the default 1340x870-point window, 3D view, the iPhone 17 scene; each frame is forced, so it is
the cost of drawing the scene, not of a still window. The median of 3 runs of each scene's p50 and
p95, with the shader before and after #1440 (the quality levels shed work, below), on an idle host.

| Scene | What it draws | p50 before / after | p95 before / after |
| --- | --- | --- | --- |
| `hud-3d` | the 3D view, no environment (the studio's glass) | 1.3 / 1.8 ms | 8.4 / 8.9 ms |
| `environment-low` | daylight, glossy glass, quality low | 1.3 / 1.6 ms | 8.2 / 9.5 ms |
| `environment-medium` | the same at quality medium | 1.4 / 1.6 ms | 7.4 / 8.5 ms |
| `environment` | daylight, quality high | 1.3 / 1.9 ms | 7.8 / 8.9 ms |
| `environment-rain` | daylight in rain (drops on the glass), quality high | 1.6 / 1.4 ms | 8.6 / 7.7 ms |

**What this does and does not show.** On lavapipe "frame cpu" is the time to encode and submit the
frame, not the software rasterizer's run of the shader, so it can't tell the quality levels, or the
glass layer from the studio's, apart: every row is inside the spread of its three runs (the
`hud-3d` row, with no environment at all, moved as much between the two builds as the others did),
and the earlier row's 7 ms of glass cost did not reproduce on a re-run of the same command. The wall time of the 20 frames (19.1 to 20.0 s, the same for all four scenes) is the
window's readback and PNG writes. So the claim that `low` is cheaper than `high` rests on what the
shader no longer runs (a plain sky gradient, no viewer silhouette and no blur of the sky; see
[desktop.md](desktop.md#environment-effects)), not on a measured time. Measuring it needs the GPU's
own time on the M1 (#1384, below).

Reproduce, in `desktop/`: `cargo build --release --features tooling`, then for each scene
`SIMEE_VIEW=3d target/release/simee-desktop --snap /tmp/a.png --scene <scene> --frames 20 --out /tmp/frames`
and read the "frames at 60 fps" line (delete `/tmp/frames` after: it holds a PNG per frame).

### The environment benchmark (#1384)

`scripts/bench/environment.sh` measures what the table above could not: the GPU's own time for
the scene, per environment and quality level. It renders the desktop's headless
`environment-bench` scene with the frame log on (`SIMEE_FRAME_LOG`,
[desktop.md](desktop.md#environment-effects)) for every environment the desktop knows, `off` (the
studio's glass, the baseline) and each of `low`, `medium`, `high` and `auto` (the governor's
choice), and records per arm: the scene passes' GPU time p50 and p95 from timestamp queries (what
the governor meters; summed over the panes with more than one device), the frame's CPU time, the
frame interval, the share of frames whose GPU time is over the 60 fps budget, the governor's steps
and the quality it ended at. It follows the quiet-host protocol (`scripts/bench/quiet.sh`, a host
record, `summarize.py check`), and keeps every run's frame log beside the result
(`python3 -I scripts/bench/environment.py steps <log>` lists the governor's steps). A new
environment (#1380-#1383) is picked up with no change to the script.

**The publishable row** is an Apple silicon Mac's (the requirement is an M1, one device, the
default window). On the Mac, with the desktop's other windows closed, no simulator booted, no
build running and the Mac on power:

```bash
(cd desktop && cargo build --release --features tooling)   # the build before the gate
scripts/bench/environment.sh --bin desktop/target/release/simee-desktop            # 3 rounds, 600 frames
scripts/bench/environment.sh --bin desktop/target/release/simee-desktop --devices "4 9"   # more devices
python3 -I scripts/bench/summarize.py check bench/results/environment-*.host.json
```

Run it as root or with passwordless `sudo` so the gate can read `powermetrics` (bench-protocol.md).
Check the note under the table: it names the adapter, and must say `timestamps` (without timestamp
queries there is no GPU time). The desktop's macOS backend is native Metal. A publishable result's GPU time
p50 and p95 per quality level replace "Environment effects at 60 fps or more" under "Not yet
measured", with the date, the Mac and the command.

**A software rasterizer's run is a smoke run.** On the Linux VM above (Mesa 23.2.1 lavapipe,
2026-12-02, `--no-quiet-gate --rounds 3 --frames 40 --warmup 5 --devices "1 4"`) the script runs
end to end, and `summarize.py check` calls the result not publishable: the gate did not run, and
the rounds disagree by more than any level differs (the scene pass took 186 to 202 ms a frame for
every daylight level and `off` in the first round, and 287 to 407 ms in the third, with nothing
else running on the VM; the GPU time p50's IQR/p50 reached 0.35 against a budget of 0.10). The quality levels cost
almost nothing next to lavapipe's rasterizing of the 3D scene itself, and frames there are about a
second apart, so the interval is empty and the governor is never fed (#1520). That is why no row
comes from it.

## Shared hosted machines

These numbers come from GitHub's hosted runners: virtual machines that share their host with other work and are never quiet, so none
of them passed the [quiet-host protocol](research/bench-protocol.md). They are kept in this section only. Compare the two columns of a
row with each other, never with another row or section: absolute times move between runners. What a run needs to be listed here is in
[Shared hosted machines](research/bench-protocol.md#shared-hosted-machines).

"Change" is the mean of the paired changes, with its 95% interval; the values are medians, so the two can differ a little.

### Linux with KVM: lavapipe before and after its drawing patches

simee's lavapipe release `lavapipe-26.2.8-3` against `lavapipe-26.2.8-12`, under one build of emu (7144ef000) on its own x86 board. This compares
simee with an earlier simee; the SDK emulator was not in the run. API 36 `default` x86_64, 720x1280@320, 4 vCPUs and 2 GB, warm boots, 2026-12-26.
18 pairs: 3 on each of 6 `ubuntu-24.04` runners (4 vCPUs; 4 with an EPYC 7763, 1 EPYC 9V45, 1 Xeon 6975P-C), the order alternating.
[Run 51879110256](https://github.com/auto-mobile-oss/simee/actions/runs/51879110256), by `scripts/bench/hot-shaders.sh --rounds 3 --no-quiet-gate`
on branch `bench/hot-shaders-native`, which is not merged.

| Measure | `-3` | `-12` | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: emu CPU per frame, without the guest, ms | 14.43 | 5.11 | -64% (-65 to -62) | 18 |
| Settings scroll: all cores | 1.16 | 0.58 | -49% (-51 to -47) | 18 |
| Settings scroll: frame time p90, ms | 8 | 5 | -31% (-41 to -19) | 18 |
| Settings: start, ms | 422 | 389 | -11% (-15 to -8) | 18 |
| Launcher swipes: emu CPU per frame, without the guest, ms | 25.1 | 8.09 | -65% (-68 to -63) | 18 |
| Launcher swipes: all cores | 0.87 | 0.50 | -41% (-43 to -39) | 18 |
| Launcher swipes: frame time p90, ms | 48 | 9 | -79% (-81 to -75) | 18 |
| Warm boot, s | 7.36 | 7.36 | no clear change (-3 to +1) | 18 |
| RSS of the process tree, MB | 2406 | 2398 | -0.3% (-0.5 to -0.2) | 18 |

### Linux with KVM: the guest's log through a port (#2720)

One build of emu (9cc65a896) on its own x86 board: the guest's log through its terminal, as the image has it (`EMU_GUEST_LOG=stock`), against the default, a
virtio port. What the default changes: [android.md](android.md#what-emu-changes-in-the-android-image). The SDK emulator was not in the run. API 36
`google_apis` x86_64, 720x1280@320, 4 vCPUs and 2 GB, no GPU, each boot the first of a new clone of a golden, 2026-12-29 UTC. 92 pairs: 15 or 16 on each of 6
`ubuntu-24.04` runners (4 vCPUs; 3 with an EPYC 7763, 2 Xeon 6975P-C, 1 EPYC 9V74), the order rotating with a third arm that keeps no log. No boot failed and no
pair was dropped. "Quiet" is when emu uses under half a core over the next 4 s.
[Run 52421030032](https://github.com/auto-mobile-oss/simee/actions/runs/52421030032), by `scripts/ci/post-boot-arms.sh` on branch `bench/log-port`, which is not
merged.

| Measure | Terminal, mean | Port, mean | Change (95% interval) | Medians | Pairs |
| --- | --- | --- | --- | --- | --- |
| Start to `boot_completed`, s | 6.82 | 6.69 | -1.8% (-2.2 to -1.4) | 6.20, 6.10 | 92 |
| `boot_completed` to quiet, s | 15.46 | 14.30 | -7.4% (-9.1 to -5.8) | 16.55, 13.96 | 92 |
| emu's CPU, first 40 s after the boot, CPU-s | 63.5 | 59.0 | -7.0% (-8.3 to -5.7) | 61.4, 54.6 | 92 |
| The guest's processes, same 40 s, CPU-s | 50.1 | 45.9 | -8.3% (-9.7 to -6.8) | 48.1, 43.2 | 92 |
| The guest's `logcat`, same 40 s, CPU-s | 3.78 | 0.22 | -94% (-94.3 to -93.9) | 3.60, 0.22 | 92 |
| lavapipe's drawing threads, same 40 s, CPU-s | 6.77 | 6.81 | no clear change (-2.0 to +6.5) | 6.04, 5.80 | 92 |

The change is the mean of the 92 changes, each between two boots of the same round on the same runner. Don't work it out from the medians, which are each
column's own: the runners are of a slower and a faster kind (quiet after about 17 to 18 s or 12 to 13 s), and a median over both falls in the gap between them,
where a small change moves it far. The means don't have that problem and agree with the change. On each runner alone, the port was quiet sooner by 0.6 to 2.0 s
on average, and used 3.4 to 5.8 CPU-s less.

With no log at all, by the same calculation, the time to quiet changed by -8.8% (-10.4 to -7.3; means 15.46 and 14.09 s) and emu's CPU by -7.9% (-9.0 to -6.8;
63.5 and 58.4 CPU-s).

### Linux with KVM: Android's graphics driver sleeps while it waits (#5470)

The sleeps aren't the default since 2026-12-31: apps crashed more with them ([#6310](https://github.com/auto-mobile-oss/simee/issues/6310)). A boot has them only with `EMU_GUEST_WAITS=sleep`, and a default boot now waits as the image ships. In the text and tables below, "default" and the longer sleeps mean a boot with the change, as emu booted when they were measured.

One build of emu (dd99aad09) on its own x86 board: the driver's waits as the image ships them (`EMU_GUEST_WAITS=stock`), against the default. What the
default changes: [android.md](android.md#what-emu-changes-in-the-android-image). The SDK emulator was not in the run. API 36 `default` x86_64,
720x1280@320, 4 vCPUs and 2 GB, `lavapipe-26.2.8-12`, warm boots, 2026-12-26. 36 pairs: 6 on each of 6 `ubuntu-24.04` runners (4 vCPUs; 3 with a Xeon
6975P-C, 1 EPYC 7763, 1 EPYC 9V45, 1 EPYC 9V74), the order alternating. No boot failed and no pair was dropped.
[Run 52031366510](https://github.com/auto-mobile-oss/simee/actions/runs/52031366510), by `scripts/bench/hot-shaders.sh --rounds 6 --no-quiet-gate` on
branch `bench/hot-shaders-waits`, which is not merged.

| Measure | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.532 | 0.451 | -13% (-15 to -10) | 36 |
| Settings scroll: the guest's cores | 0.339 | 0.250 | -23% (-25 to -20) | 36 |
| Settings scroll: emu CPU per frame, without the guest, ms | 4.73 | 4.93 | +5% (+2 to +8) | 36 |
| Settings scroll: frames per second | 41.30 | 41.14 | -0.3% (-0.6 to -0.0) | 36 |
| Settings: start, ms | 312 | 298 | -3% (-6 to -0.3) | 36 |
| Launcher swipes: all cores | 0.456 | 0.385 | -14% (-17 to -11) | 36 |
| Launcher swipes: the guest's cores | 0.307 | 0.230 | -24% (-27 to -21) | 36 |
| Launcher swipes: emu CPU per frame, without the guest, ms | 7.71 | 8.09 | +7% (+3 to +11) | 36 |
| Launcher swipes: frame time p90, ms | 8.5 | 7 | -18% (-24 to -13) | 36 |
| Idle: all cores | 0.044 | 0.042 | -4% (-8 to -0.8) | 36 |
| Warm boot, s | 4.95 | 4.96 | no clear change (-1.5 to +1.4) | 36 |
| RSS of the process tree, MB | 2397 | 2400 | no clear change (-0.1 to +0.2) | 36 |

**API 35**, the same comparison and settings, with its own builds of the driver (acb2a78b2, 2026-12-27 UTC). `default`: 36 pairs, 6 on each of 6
`ubuntu-24.04` runners (4 with a Xeon 6975P-C, 1 Xeon 8573C, 1 EPYC 9V74, so AMD is one runner of the six),
[run 52031420228](https://github.com/auto-mobile-oss/simee/actions/runs/52031420228), branch `bench/hot-shaders-api35`, which is not merged. No boot
failed and no pair was dropped.

| Measure, API 35 `default` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.677 | 0.617 | -8% (-11 to -5) | 36 |
| Settings scroll: the guest's cores | 0.390 | 0.311 | -18% (-20 to -15) | 36 |
| Settings scroll: emu CPU per frame, without the guest, ms | 6.59 | 6.83 | +4% (+2 to +7) | 36 |
| Settings scroll: frames per second | 43.70 | 43.61 | no clear change (-0.9 to +2.1) | 36 |
| Settings: start, ms | 385 | 346 | -6% (-9 to -2) | 36 |
| Launcher swipes: all cores | 0.705 | 0.635 | -9% (-11 to -7) | 36 |
| Launcher swipes: the guest's cores | 0.386 | 0.294 | -22% (-25 to -19) | 36 |
| Launcher swipes: emu CPU per frame, without the guest, ms | 14.05 | 14.54 | +3% (+1 to +5) | 36 |
| Launcher swipes: frame time p90, ms | 23 | 17 | -25% (-30 to -19) | 36 |
| Idle: all cores | 0.043 | 0.042 | no clear change (-9.1 to +1.5) | 36 |
| Warm boot, s | 5.20 | 5.18 | -2% (-4 to -0.6) | 36 |
| RSS of the process tree, MB | 2528 | 2528 | no clear change (-0.3 to +0.3) | 36 |

`google_apis`: the same settings, 36 pairs on 6 other runners (1 with a Xeon 8370C, 1 Xeon 8573C, 1 EPYC 9V45, 1 EPYC 9V74, 2 EPYC 7763), 2026-12-27 UTC,
[run 52041552915](https://github.com/auto-mobile-oss/simee/actions/runs/52041552915), same branch. No boot failed and no pair was dropped.

| Measure, API 35 `google_apis` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.899 | 0.846 | -8% (-10 to -5) | 36 |
| Settings scroll: the guest's cores | 0.549 | 0.479 | -14% (-18 to -11) | 36 |
| Settings scroll: emu CPU per frame, without the guest, ms | 7.64 | 7.94 | +4% (+2 to +6) | 36 |
| Settings scroll: frames per second | 43.84 | 43.70 | no clear change (-1.8 to +1.0) | 36 |
| Settings: start, ms | 535 | 547 | no clear change (-3.0 to +4.9) | 36 |
| Launcher swipes: all cores | 1.043 | 0.974 | -9% (-12 to -5) | 36 |
| Launcher swipes: the guest's cores | 0.593 | 0.483 | -21% (-26 to -15) | 36 |
| Launcher swipes: emu CPU per frame, without the guest, ms | 17.92 | 18.42 | +3% (+0.5 to +5) | 36 |
| Launcher swipes: frame time p90, ms | 44 | 36 | -22% (-27 to -17) | 36 |
| Idle: all cores | 0.077 | 0.078 | no clear change (-11.2 to +16.3) | 36 |
| Warm boot, s | 7.51 | 7.29 | no clear change (-2.4 to +0.8) | 36 |
| RSS of the process tree, MB | 2758 | 2757 | no clear change (-0.2 to +0.1) | 36 |

**API 34**, the same comparison and settings, with its own build of the driver. `default`: 36 pairs, 6 on each of 6 `ubuntu-24.04` runners (1 with an
EPYC 9V74, 2 EPYC 7763, 2 EPYC 9V45, 1 Xeon 8573C, so Intel is one runner of the six), 2026-12-27 UTC,
[run 52064360194](https://github.com/auto-mobile-oss/simee/actions/runs/52064360194), branch `bench/hot-shaders-api34`, which is not merged. No boot
failed and no pair was dropped.

| Measure, API 34 `default` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.724 | 0.636 | -8% (-12 to -5) | 36 |
| Settings scroll: the guest's cores | 0.421 | 0.325 | -19% (-23 to -15) | 36 |
| Settings scroll: emu CPU per frame, without the guest, ms | 6.84 | 7.25 | +7% (+5 to +11) | 36 |
| Settings scroll: frames per second | 43.51 | 43.48 | no clear change (-1.4 to +2.1) | 36 |
| Settings: start, ms | 403 | 407 | no clear change (-3.4 to +5.2) | 36 |
| Launcher swipes: all cores | 0.742 | 0.661 | -10% (-12 to -7) | 36 |
| Launcher swipes: the guest's cores | 0.386 | 0.277 | -26% (-29 to -23) | 36 |
| Launcher swipes: emu CPU per frame, without the guest, ms | 25.69 | 26.77 | +7% (+4 to +9) | 36 |
| Launcher swipes: frame time p90, ms | 33 | 28 | -15% (-20 to -10) | 36 |
| Idle: all cores | 0.029 | 0.029 | no clear change (-6.3 to +4.4) | 36 |
| Warm boot, s | 6.66 | 6.63 | no clear change (-4.6 to +1.7) | 36 |
| RSS of the process tree, MB | 2348 | 2347 | no clear change (-0.3 to +0.4) | 36 |

`google_apis`: the same settings, 36 pairs on 6 other runners (3 with a Xeon 6975P-C, 1 EPYC 9V74, 1 EPYC 9V45, 1 EPYC 7763), 2026-12-27 UTC,
[run 52068705582](https://github.com/auto-mobile-oss/simee/actions/runs/52068705582), same branch. No boot failed and no pair was dropped.

| Measure, API 34 `google_apis` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.741 | 0.649 | -11% (-14 to -7) | 36 |
| Settings scroll: the guest's cores | 0.460 | 0.364 | -21% (-24 to -17) | 36 |
| Settings scroll: emu CPU per frame, without the guest, ms | 6.39 | 6.85 | +6% (+3 to +9) | 36 |
| Settings scroll: frames per second | 43.33 | 43.00 | no clear change (-1.5 to +1.7) | 36 |
| Settings: start, ms | 620 | 598 | no clear change (-6.9 to +2.7) | 36 |
| Launcher swipes: all cores | 1.312 | 1.173 | -11% (-13 to -8) | 36 |
| Launcher swipes: the guest's cores | 0.804 | 0.616 | -24% (-26 to -21) | 36 |
| Launcher swipes: emu CPU per frame, without the guest, ms | 36.75 | 39.73 | no clear change (-3.9 to +7.9) | 36 |
| Launcher swipes: frame time p90, ms | 32 | 26 | -19% (-22 to -15) | 36 |
| Idle: all cores | 0.058 | 0.053 | no clear change (-21.7 to +6.9) | 36 |
| Warm boot, s | 6.50 | 6.58 | no clear change (-3.7 to +2.8) | 36 |
| RSS of the process tree, MB | 2660 | 2662 | no clear change (-0.6 to +0.2) | 36 |

### Linux with KVM: longer sleeps in the graphics driver's waits (#5582)

The sleeps aren't the default since 2026-12-31: apps crashed more with them ([#6310](https://github.com/auto-mobile-oss/simee/issues/6310)). A boot has them only with `EMU_GUEST_WAITS=sleep`, and a default boot now waits as the image ships. In the text and tables below, "default" and the longer sleeps mean a boot with the change, as emu booted when they were measured.

One build of emu on its own x86 board: the driver's sleeps of 1 and then 2 µs, as [above](#linux-with-kvm-androids-graphics-driver-sleeps-while-it-waits-5470)
(a switch only the bench branch has), against the default of 50 and then 100 µs. These changes come on top of that section's. The SDK emulator was not in the run. x86_64 images, 720x1280@320, 4 vCPUs and 2 GB,
`lavapipe-26.2.8-12`, warm boots, 2026-12-27. 24 pairs an image: 4 on each of 6 `ubuntu-24.04` runners (4 vCPUs), the order alternating. No boot failed and no pair was dropped.
[Run 52110304082](https://github.com/auto-mobile-oss/simee/actions/runs/52110304082), by `scripts/bench/hot-shaders.sh --rounds 4 --no-quiet-gate` on
branch `bench/hot-shaders-waits` (fadf46ae1), which is not merged.

**API 36 `default`**, whose two libraries `google_apis` has too: 2 runners with a Xeon 6975P-C, 1 EPYC 7763, 1 EPYC 9V74, 2 EPYC 9V45.

| Measure, API 36 `default` | 1 and 2 µs | 50 and 100 µs | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.473 | 0.435 | -6.8% (-10.0 to -3.0) | 24 |
| Settings scroll: the guest's cores | 0.2625 | 0.2235 | -13.0% (-16.3 to -9.5) | 24 |
| Settings scroll: emu CPU per frame, without the guest, ms | 5.11 | 5.125 | no clear change (-2.0 to +4.9) | 24 |
| Settings scroll: frames per second | 41.34 | 41.23 | no clear change (-0.6 to +0.2) | 24 |
| Settings: start, ms | 306 | 273.5 | -8.8% (-13.5 to -3.5) | 24 |
| Launcher swipes: all cores | 0.396 | 0.3585 | -9.0% (-11.4 to -6.3) | 24 |
| Launcher swipes: the guest's cores | 0.237 | 0.1985 | -15.9% (-18.3 to -13.1) | 24 |
| Launcher swipes: emu CPU per frame, without the guest, ms | 8.24 | 8.305 | no clear change (-1.5 to +4.3) | 24 |
| Launcher swipes: frame time p90, ms | 7 | 6 | -12.5% (-19.6 to -5.5) | 24 |
| Idle: all cores | 0.041 | 0.042 | no clear change (-2.7 to +7.7) | 24 |
| Warm boot, s | 4.925 | 4.92 | no clear change (-2.8 to +1.0) | 24 |
| RSS of the process tree, MB | 2403 | 2402 | no clear change (-0.2 to +0.1) | 24 |

**API 35 `default`**, which gains the least: 1 runner with a Xeon 6975P-C, 2 Xeon 6973P-C, 2 EPYC 7763, 1 EPYC 9V74.

| Measure, API 35 `default` | 1 and 2 µs | 50 and 100 µs | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.691 | 0.676 | no clear change (-8.2 to +0.2) | 24 |
| Settings scroll: the guest's cores | 0.4 | 0.352 | -10.7% (-15.6 to -5.1) | 24 |
| Settings scroll: emu CPU per frame, without the guest, ms | 6.96 | 7.265 | no clear change (-0.6 to +4.8) | 24 |
| Settings scroll: frames per second | 43.34 | 43.69 | no clear change (-0.9 to +3.6) | 24 |
| Settings: start, ms | 409.5 | 400 | -5.6% (-10.1 to -0.8) | 24 |
| Launcher swipes: all cores | 0.715 | 0.7065 | -2.6% (-4.5 to -0.6) | 24 |
| Launcher swipes: the guest's cores | 0.3575 | 0.3255 | -8.3% (-11.6 to -4.7) | 24 |
| Launcher swipes: emu CPU per frame, without the guest, ms | 15.88 | 16.02 | +2.2% (+0.3 to +4.3) | 24 |
| Launcher swipes: frame time p90, ms | 24 | 24 | no clear change (-7.0 to +6.2) | 24 |
| Idle: all cores | 0.043 | 0.0415 | no clear change (-9.5 to +4.5) | 24 |
| Warm boot, s | 5.825 | 5.815 | no clear change (-3.3 to +0.3) | 24 |
| RSS of the process tree, MB | 2526 | 2529 | no clear change (-0.3 to +0.3) | 24 |

**API 35 `google_apis`**: 2 runners with a Xeon 6975P-C, 1 EPYC 7763, 3 EPYC 9V74.

| Measure, API 35 `google_apis` | 1 and 2 µs | 50 and 100 µs | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.6455 | 0.6015 | -5.6% (-8.1 to -2.8) | 24 |
| Settings scroll: the guest's cores | 0.3575 | 0.3115 | -12.4% (-14.4 to -10.2) | 24 |
| Settings scroll: emu CPU per frame, without the guest, ms | 6.68 | 6.745 | no clear change (-0.3 to +4.1) | 24 |
| Settings scroll: frames per second | 43.06 | 43.58 | no clear change (-0.3 to +2.8) | 24 |
| Settings: start, ms | 472.5 | 463.5 | no clear change (-7.7 to +6.0) | 24 |
| Launcher swipes: all cores | 0.8145 | 0.7745 | -4.6% (-6.6 to -2.8) | 24 |
| Launcher swipes: the guest's cores | 0.372 | 0.334 | -11.1% (-13.8 to -8.5) | 24 |
| Launcher swipes: emu CPU per frame, without the guest, ms | 16.2 | 16.56 | no clear change (-0.2 to +3.4) | 24 |
| Launcher swipes: frame time p90, ms | 24.5 | 23.5 | -5.4% (-9.8 to -0.0) | 24 |
| Idle: all cores | 0.065 | 0.071 | no clear change (-15.7 to +25.6) | 24 |
| Warm boot, s | 6.43 | 6.165 | no clear change (-2.9 to +0.4) | 24 |
| RSS of the process tree, MB | 2759 | 2762 | no clear change (-0.1 to +0.3) | 24 |

**API 34 `default`**: 1 runner with a Xeon 6975P-C, 2 Xeon 8573C, 1 EPYC 9V74, 2 EPYC 7763.

| Measure, API 34 `default` | 1 and 2 µs | 50 and 100 µs | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.68 | 0.6655 | no clear change (-9.7 to +1.7) | 24 |
| Settings scroll: the guest's cores | 0.341 | 0.31 | -11.5% (-17.8 to -5.2) | 24 |
| Settings scroll: emu CPU per frame, without the guest, ms | 7.63 | 7.995 | no clear change (-1.4 to +6.2) | 24 |
| Settings scroll: frames per second | 42.86 | 43.74 | no clear change (-0.2 to +4.0) | 24 |
| Settings: start, ms | 450 | 411 | -7.2% (-12.6 to -2.4) | 24 |
| Launcher swipes: all cores | 0.7065 | 0.6815 | -5.2% (-6.4 to -4.0) | 24 |
| Launcher swipes: the guest's cores | 0.3 | 0.2585 | -12.7% (-15.4 to -10.1) | 24 |
| Launcher swipes: emu CPU per frame, without the guest, ms | 29.62 | 29.26 | no clear change (-1.5 to +1.5) | 24 |
| Launcher swipes: frame time p90, ms | 32 | 30 | -8.7% (-12.9 to -4.7) | 24 |
| Idle: all cores | 0.033 | 0.034 | no clear change (-3.3 to +6.2) | 24 |
| Warm boot, s | 7.51 | 7.425 | no clear change (-2.6 to +0.2) | 24 |
| RSS of the process tree, MB | 2354 | 2344 | no clear change (-0.5 to +0.5) | 24 |

**API 34 `google_apis`**: 3 runners with an EPYC 7763, 1 EPYC 9V74, 2 Xeon 8573C. SystemUI crashed once in two of the 24 boots with the longer sleeps and in none
without them, each time with `subscriptionId 1 is not in the list of valid subscriptions`. The same crash came in boots with the driver as shipped in the runs of the section above.

| Measure, API 34 `google_apis` | 1 and 2 µs | 50 and 100 µs | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.834 | 0.7805 | -6.3% (-10.5 to -2.9) | 24 |
| Settings scroll: the guest's cores | 0.4665 | 0.386 | -12.1% (-17.0 to -7.4) | 24 |
| Settings scroll: emu CPU per frame, without the guest, ms | 7.53 | 7.575 | no clear change (-2.9 to +2.8) | 24 |
| Settings scroll: frames per second | 43.3 | 43.53 | no clear change (-0.8 to +3.0) | 24 |
| Settings: start, ms | 626 | 648 | no clear change (-3.9 to +10.9) | 24 |
| Launcher swipes: all cores | 1.421 | 1.312 | -8.0% (-10.9 to -5.2) | 24 |
| Launcher swipes: the guest's cores | 0.7755 | 0.641 | -14.8% (-18.6 to -10.4) | 24 |
| Launcher swipes: emu CPU per frame, without the guest, ms | 48.81 | 45.76 | no clear change (-9.9 to +0.2) | 24 |
| Launcher swipes: frame time p90, ms | 38 | 34 | -12.5% (-15.9 to -8.9) | 24 |
| Idle: all cores | 0.072 | 0.068 | no clear change (-39.5 to +3.4) | 24 |
| Warm boot, s | 8.005 | 7.935 | no clear change (-2.7 to +9.8) | 24 |
| RSS of the process tree, MB | 2675 | 2680 | -0.4% (-0.8 to -0.1) | 24 |

### Linux with KVM: the graphics driver's sleeps on API 37 and 36.1 (#5623)

The sleeps aren't the default since 2026-12-31: apps crashed more with them ([#6310](https://github.com/auto-mobile-oss/simee/issues/6310)). A boot has them only with `EMU_GUEST_WAITS=sleep`, and a default boot now waits as the image ships. In the text and tables below, "default" and the longer sleeps mean a boot with the change, as emu booted when they were measured.

One build of emu on its own x86 board: the driver's waits as the image ships them (`EMU_GUEST_WAITS=stock`) against the default, which has the 50 and 100 µs sleeps of
[the section above](#linux-with-kvm-longer-sleeps-in-the-graphics-drivers-waits-5582). The SDK emulator was not in the runs. x86_64 images, 720x1280@320, 4 vCPUs and 2 GB,
`lavapipe-26.2.8-12`, warm boots, 2026-12-27. 24 pairs an image: 4 on each of 6 `ubuntu-24.04` runners (4 vCPUs), the order alternating, by
`scripts/bench/hot-shaders.sh --rounds 4 --no-quiet-gate` on branch `bench/hot-shaders-waits`, which is not merged. All devices booted.

The launcher drew about 80 to 200 frames in some boots and 270 to 1350 in others, on both sides, and why is not known. So its rows are CPU over the same swipes, not the same frames, and its
per-frame numbers and frame times are left out.

**API 37.2 `default`**: 2 runners with an EPYC 9V45, 2 Xeon 6975P-C, 1 EPYC 7763, 1 EPYC 9V74,
[run 52164458201](https://github.com/auto-mobile-oss/simee/actions/runs/52164458201). An earlier run
([52149669337](https://github.com/auto-mobile-oss/simee/actions/runs/52149669337)) had only 14 usable Settings pairs, because Settings drew no frames in 16 of its 48 boots, as when Android has no touchscreen (#5643); it said
-7.8% for all cores in the Settings scroll and -6.5% in launcher swipes.

| Measure, API 37.2 `default` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.7895 | 0.704 | -10.0% (-12.0 to -8.3) | 24 |
| Settings scroll: the guest's cores | 0.4415 | 0.3515 | -18.4% (-20.5 to -16.3) | 24 |
| Settings scroll: emu's cores, without the guest | 0.3335 | 0.348 | no clear change (-1.5 to +3.9) | 24 |
| Settings scroll: frames per second | 42.56 | 42.59 | no clear change (-0.7 to +0.7) | 24 |
| Settings scroll: frame time p90, ms | 6 | 5 | -15.9% (-21.9 to -9.8) | 24 |
| Settings: start, ms | 422.5 | 347 | -13.1% (-18.2 to -8.8) | 24 |
| Launcher swipes: all cores | 1.693 | 1.716 | -3.7% (-7.6 to -0.2) | 24 |
| Launcher swipes: the guest's cores | 0.861 | 0.783 | -14.0% (-23.4 to -4.9) | 24 |
| Launcher swipes: emu's cores, without the guest | 0.8615 | 0.932 | +6.0% (+1.9 to +11.1) | 24 |
| Idle: all cores | 0.0765 | 0.068 | no clear change (-25.4 to +10.0) | 24 |
| Warm boot, s | 5.71 | 5.675 | no clear change (-3.0 to +0.1) | 24 |
| The guest's CPUs started, ms | 168 | 181 | +9.3% (+6.1 to +12.0) | 24 |
| CPU to boot, s | 20.7 | 20.54 | -2.2% (-4.0 to -0.5) | 24 |
| RSS of the process tree, MB | 2382 | 2367 | no clear change (-1.1 to +0.1) | 24 |

**API 37.0 `default`**: 3 runners with an EPYC 9V74, 2 Xeon 6975P-C, 1 Xeon 8573C, run 52149669337. The Settings scroll has 21 pairs, as Settings drew no frames in 3 boots (#5643).

| Measure, API 37.0 `default` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.765 | 0.696 | -7.5% (-10.2 to -4.9) | 21 |
| Settings scroll: the guest's cores | 0.413 | 0.334 | -16.3% (-19.6 to -12.2) | 21 |
| Settings scroll: emu's cores, without the guest | 0.352 | 0.361 | +3.0% (+0.6 to +5.9) | 21 |
| Settings scroll: frames per second | 42.44 | 42.71 | no clear change (-0.4 to +1.3) | 21 |
| Settings scroll: frame time p90, ms | 6 | 5 | -11.8% (-17.0 to -5.6) | 21 |
| Settings: start, ms | 425.5 | 372 | -10.8% (-13.9 to -7.5) | 24 |
| Launcher swipes: all cores | 1.86 | 1.625 | -8.9% (-12.6 to -4.6) | 24 |
| Launcher swipes: the guest's cores | 0.9615 | 0.737 | -22.6% (-31.3 to -12.9) | 24 |
| Launcher swipes: emu's cores, without the guest | 0.881 | 0.9245 | +5.3% (+0.9 to +10.0) | 24 |
| Idle: all cores | 0.0525 | 0.0495 | -8.7% (-21.4 to -2.0) | 24 |
| Warm boot, s | 5.945 | 5.945 | no clear change (-1.7 to +0.9) | 24 |
| The guest's CPUs started, ms | 195.5 | 206 | +5.6% (+4.5 to +6.6) | 24 |
| CPU to boot, s | 21.77 | 21.46 | -1.3% (-2.5 to -0.2) | 24 |
| RSS of the process tree, MB | 2327 | 2342 | +0.6% (+0.1 to +1.1) | 24 |

**API 36.1 `google_apis`**: 1 runner with an EPYC 9V45, 1 Xeon 6975P-C, 2 Xeon 8573C, 2 EPYC 9V74, run 52149669337. The Settings scroll has 19 pairs, as Settings drew no frames in 5 boots
(#5643), and the launcher 23, as its script failed once.

| Measure, API 36.1 `google_apis` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.699 | 0.58 | -13.5% (-20.8 to -6.7) | 19 |
| Settings scroll: the guest's cores | 0.446 | 0.29 | -24.3% (-35.3 to -12.2) | 19 |
| Settings scroll: emu's cores, without the guest | 0.262 | 0.279 | no clear change (-2.1 to +9.0) | 19 |
| Settings scroll: frames per second | 42.13 | 42.06 | no clear change (-0.6 to +0.4) | 19 |
| Settings scroll: frame time p90, ms | 5 | 5 | no clear change (-12.0 to +3.7) | 19 |
| Settings: start, ms | 356 | 350.5 | -9.3% (-13.6 to -4.6) | 24 |
| Launcher swipes: all cores | 1.879 | 1.66 | -10.8% (-14.0 to -7.1) | 23 |
| Launcher swipes: the guest's cores | 1.003 | 0.545 | -39.2% (-47.7 to -28.5) | 23 |
| Launcher swipes: emu's cores, without the guest | 0.86 | 1.021 | +21.8% (+17.7 to +27.0) | 23 |
| Idle: all cores | 0.1025 | 0.0975 | no clear change (-14.2 to +0.2) | 24 |
| Warm boot, s | 8.495 | 8.15 | -3.4% (-5.8 to -0.7) | 24 |
| The guest's CPUs started, ms | 191 | 201.5 | +4.7% (+3.3 to +6.1) | 24 |
| CPU to boot, s | 24.58 | 23.31 | -5.6% (-8.3 to -2.6) | 24 |
| RSS of the process tree, MB | 2518 | 2513 | no clear change (-0.5 to +0.1) | 24 |

### Linux with KVM: the graphics driver's sleeps with 16 KiB pages (#5623)

The sleeps aren't the default since 2026-12-31: apps crashed more with them ([#6310](https://github.com/auto-mobile-oss/simee/issues/6310)). A boot has them only with `EMU_GUEST_WAITS=sleep`, and a default boot now waits as the image ships. In the text and tables below, "default" and the longer sleeps mean a boot with the change, as emu booted when they were measured.

[The section above](#linux-with-kvm-the-graphics-drivers-sleeps-on-api-37-and-361-5623)'s comparison and method on the `google_apis_ps16k` images, whose guests have 16 KiB pages: 24 pairs an image, 4 on each of 6 `ubuntu-24.04`
runners, 2026-12-27 to 28 (UTC), [run 52186037237](https://github.com/auto-mobile-oss/simee/actions/runs/52186037237). All devices booted and no pair was dropped. The SDK emulator was not in the run.
On API 35 the launcher drew nearly the same number of frames in every boot (medians 748 and 758.5). On the other three the number changed a lot from boot to boot, on both sides, as in the section above,
so their launcher rows are CPU over the same swipes, not the same frames.

**API 37.2 `google_apis_ps16k`**: 3 runners with an EPYC 9V74, 1 Xeon 6973P-C, 1 Xeon 6975P-C, 1 Xeon 8370C.

| Measure, API 37.2 `google_apis_ps16k` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.782 | 0.7175 | -7.9% (-12.2 to -3.1) | 24 |
| Settings scroll: the guest's cores | 0.5245 | 0.4345 | -13.9% (-19.2 to -7.3) | 24 |
| Settings scroll: emu's cores, without the guest | 0.257 | 0.2705 | +3.7% (+0.1 to +7.4) | 24 |
| Settings scroll: frames per second | 42.03 | 42.17 | no clear change (-0.5 to +0.6) | 24 |
| Settings scroll: frame time p90, ms | 6 | 5 | no clear change (-11.7 to +3.9) | 24 |
| Settings: start, ms | 523 | 483 | -6.7% (-13.6 to -0.6) | 24 |
| Launcher swipes: all cores | 2.061 | 1.793 | -8.9% (-13.5 to -4.6) | 24 |
| Launcher swipes: the guest's cores | 1.116 | 0.9145 | -19.6% (-27.6 to -11.9) | 24 |
| Launcher swipes: emu's cores, without the guest | 0.9125 | 0.93 | +4.2% (+0.4 to +8.0) | 24 |
| Idle: all cores | 0.182 | 0.19 | no clear change (-10.1 to +64.3) | 24 |
| Warm boot, s | 7.645 | 7.455 | no clear change (-3.8 to +0.9) | 24 |
| The guest's CPUs started, ms | 189.5 | 198 | +5.8% (+4.5 to +7.7) | 24 |
| CPU to boot, s | 23.88 | 23.01 | no clear change (-4.7 to +0.8) | 24 |
| RSS of the process tree, MB | 2584 | 2592 | no clear change (-0.9 to +1.1) | 24 |

**API 36.1 `google_apis_ps16k`**: 3 runners with an EPYC 9V45, 2 EPYC 7763, 1 Xeon 6975P-C.

| Measure, API 36.1 `google_apis_ps16k` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.6545 | 0.5555 | -14.1% (-20.1 to -3.3) | 24 |
| Settings scroll: the guest's cores | 0.415 | 0.304 | -26.9% (-33.6 to -12.8) | 24 |
| Settings scroll: emu's cores, without the guest | 0.2455 | 0.254 | +6.9% (+1.9 to +12.1) | 24 |
| Settings scroll: frames per second | 42.02 | 42.07 | no clear change (-0.7 to +0.7) | 24 |
| Settings scroll: frame time p90, ms | 5 | 5 | no clear change (-10.0 to +10.4) | 24 |
| Settings: start, ms | 589.5 | 524.5 | -13.8% (-25.3 to -1.1) | 24 |
| Launcher swipes: all cores | 1.845 | 1.718 | no clear change (-10.3 to +5.4) | 24 |
| Launcher swipes: the guest's cores | 0.9865 | 0.7285 | -27.2% (-39.4 to -10.8) | 24 |
| Launcher swipes: emu's cores, without the guest | 0.8645 | 1.083 | +19.6% (+12.7 to +24.5) | 24 |
| Idle: all cores | 0.0865 | 0.1005 | no clear change (-22.9 to +40.8) | 24 |
| Warm boot, s | 6.98 | 6.71 | -2.8% (-5.7 to -0.1) | 24 |
| The guest's CPUs started, ms | 163.5 | 167 | +2.1% (+0.7 to +3.9) | 24 |
| CPU to boot, s | 21.05 | 19.54 | -5.6% (-8.5 to -2.7) | 24 |
| RSS of the process tree, MB | 2546 | 2546 | no clear change (-0.4 to +1.1) | 24 |

**API 36 `google_apis_ps16k`**: 3 runners with an EPYC 9V74, 3 EPYC 7763.

| Measure, API 36 `google_apis_ps16k` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.6405 | 0.557 | -15.6% (-29.5 to -0.0) | 24 |
| Settings scroll: the guest's cores | 0.42 | 0.3145 | -27.1% (-43.2 to -5.9) | 24 |
| Settings scroll: emu's cores, without the guest | 0.221 | 0.238 | +6.9% (+3.4 to +11.0) | 24 |
| Settings scroll: frames per second | 41.28 | 41.33 | no clear change (-0.8 to +0.5) | 24 |
| Settings scroll: frame time p90, ms | 5 | 5 | no clear change (-11.5 to +7.8) | 24 |
| Settings: start, ms | 447 | 410 | -9.2% (-15.7 to -1.7) | 24 |
| Launcher swipes: all cores | 0.6995 | 0.5845 | -20.6% (-28.8 to -11.9) | 24 |
| Launcher swipes: the guest's cores | 0.4835 | 0.353 | -33.0% (-42.4 to -21.6) | 24 |
| Launcher swipes: emu's cores, without the guest | 0.2115 | 0.2295 | +7.3% (+4.2 to +10.4) | 24 |
| Idle: all cores | 0.1135 | 0.112 | no clear change (-32.9 to +45.8) | 24 |
| Warm boot, s | 7.91 | 8.285 | no clear change (-3.2 to +2.5) | 24 |
| The guest's CPUs started, ms | 242 | 250.5 | +2.3% (+1.2 to +3.3) | 24 |
| CPU to boot, s | 23.06 | 23.64 | no clear change (-5.8 to +2.3) | 24 |
| RSS of the process tree, MB | 2512 | 2500 | no clear change (-0.9 to +0.4) | 24 |

**API 35 `google_apis_ps16k`**: 2 runners with a Xeon 6975P-C, 1 Xeon 8370C, 1 EPYC 9V74, 1 EPYC 7763, 1 EPYC 9V45.

| Measure, API 35 `google_apis_ps16k` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.764 | 0.6285 | -15.8% (-19.7 to -10.8) | 24 |
| Settings scroll: the guest's cores | 0.4715 | 0.3225 | -28.3% (-33.1 to -21.6) | 24 |
| Settings scroll: emu's cores, without the guest | 0.2975 | 0.304 | +4.5% (+0.0 to +9.3) | 24 |
| Settings scroll: frames per second | 43.33 | 43.64 | no clear change (-1.1 to +6.0) | 24 |
| Settings scroll: frame time p90, ms | 5.5 | 5 | no clear change (-13.5 to +1.1) | 24 |
| Settings: start, ms | 518 | 464 | no clear change (-14.0 to +6.3) | 24 |
| Launcher swipes: all cores | 0.9745 | 0.828 | -15.8% (-19.2 to -12.0) | 24 |
| Launcher swipes: the guest's cores | 0.5345 | 0.3575 | -33.0% (-37.4 to -27.5) | 24 |
| Launcher swipes: emu's cores, without the guest | 0.423 | 0.4765 | +6.0% (+3.3 to +8.9) | 24 |
| Idle: all cores | 0.092 | 0.0825 | no clear change (-35.1 to +21.6) | 24 |
| Warm boot, s | 6.13 | 6.085 | -3.7% (-8.8 to -0.7) | 24 |
| The guest's CPUs started, ms | 200 | 210.5 | +4.7% (+3.3 to +5.8) | 24 |
| CPU to boot, s | 24.47 | 23.08 | no clear change (-13.2 to +2.4) | 24 |
| RSS of the process tree, MB | 2768 | 2784 | no clear change (-0.4 to +0.7) | 24 |

### Linux with KVM: the graphics driver's sleeps on watches and TV (#5623)

The sleeps aren't the default since 2026-12-31: apps crashed more with them ([#6310](https://github.com/auto-mobile-oss/simee/issues/6310)). A boot has them only with `EMU_GUEST_WAITS=sleep`, and a default boot now waits as the image ships. In the text and tables below, "default" and the longer sleeps mean a boot with the change, as emu booted when they were measured.

[The sections above](#linux-with-kvm-the-graphics-drivers-sleeps-on-api-37-and-361-5623)' comparison and method, with scenes for these devices: 24 pairs an image, 4 on each of 6 `ubuntu-24.04` runners, 2026-12-28 (UTC). All devices booted and no pair was dropped.
The SDK emulator was not in the runs.

Watches: 454x454@320, off the charger (`power ac off`) and kept awake, [run 52197118771](https://github.com/auto-mobile-oss/simee/actions/runs/52197118771). Each scene is 10 swipes there and back with `adb shell input`:
in the app list, sideways between the tiles, and in Settings. The API 37.2 watch's UWB service aborts every few seconds on both sides (#5676), which is in its numbers.

**API 37.2 `android-wear-signed`**: 2 runners with a Xeon 6975P-C, 1 Xeon 8573C, 2 EPYC 9V74, 1 EPYC 7763.

| Measure, API 37.2 `android-wear-signed` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| App list scroll: all cores | 0.4705 | 0.431 | -7.3% (-9.8 to -4.9) | 24 |
| App list scroll: the guest's cores | 0.3285 | 0.285 | -11.8% (-14.8 to -8.8) | 24 |
| App list scroll: emu's cores, without the guest | 0.142 | 0.1455 | +3.3% (+1.2 to +5.0) | 24 |
| App list scroll: frames per second | 30.57 | 30.6 | no clear change (-0.2 to +0.2) | 24 |
| App list scroll: frame time p90, ms | 6 | 5 | no clear change (-4.5 to +4.0) | 24 |
| Side swipes: all cores | 0.822 | 0.787 | no clear change (-21.1 to +3.3) | 24 |
| Side swipes: the guest's cores | 0.5855 | 0.534 | no clear change (-28.3 to +0.8) | 24 |
| Side swipes: emu's cores, without the guest | 0.2385 | 0.2505 | +3.2% (+0.5 to +6.5) | 24 |
| Side swipes: frames per second | 36.42 | 36.5 | no clear change (-2.2 to +0.7) | 24 |
| Side swipes: frame time p90, ms | 7 | 6 | -16.4% (-22.3 to -10.8) | 24 |
| Settings scroll: all cores | 0.655 | 0.604 | -6.8% (-9.3 to -4.2) | 24 |
| Settings scroll: the guest's cores | 0.437 | 0.373 | -11.8% (-14.9 to -8.2) | 24 |
| Settings scroll: emu's cores, without the guest | 0.2255 | 0.231 | +2.8% (+1.3 to +4.2) | 24 |
| Settings scroll: frames per second | 45.53 | 45.2 | no clear change (-1.6 to +0.5) | 24 |
| Settings scroll: frame time p90, ms | 5 | 5 | no clear change (-2.3 to +6.0) | 24 |
| Settings: start, ms | 237 | 229 | no clear change (-6.3 to +0.6) | 24 |
| Idle: all cores | 0.0725 | 0.066 | -8.6% (-13.1 to -3.9) | 24 |
| Warm boot, s | 6.495 | 6.47 | no clear change (-3.6 to +0.9) | 24 |
| The guest's CPUs started, ms | 180.5 | 188 | +4.9% (+3.4 to +6.4) | 24 |
| CPU to boot, s | 16.8 | 16.42 | no clear change (-4.0 to +0.4) | 24 |
| RSS of the process tree, MB | 2351 | 2356 | no clear change (-0.3 to +0.4) | 24 |

**API 36 `android-wear-signed`**: 2 runners with an EPYC 9V45, 2 Xeon 8573C, 2 EPYC 9V74.

| Measure, API 36 `android-wear-signed` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| App list scroll: all cores | 0.6255 | 0.5105 | -14.2% (-18.3 to -9.9) | 24 |
| App list scroll: the guest's cores | 0.4055 | 0.286 | -24.8% (-31.2 to -18.0) | 24 |
| App list scroll: emu's cores, without the guest | 0.2175 | 0.2235 | +5.9% (+4.0 to +8.3) | 24 |
| App list scroll: frames per second | 39.51 | 39.49 | no clear change (-0.8 to +0.2) | 24 |
| App list scroll: frame time p90, ms | 6 | 5 | no clear change (-7.3 to +4.3) | 24 |
| Side swipes: all cores | 1.304 | 0.9475 | -23.8% (-29.5 to -17.8) | 24 |
| Side swipes: the guest's cores | 0.8465 | 0.4755 | -39.5% (-47.4 to -30.3) | 24 |
| Side swipes: emu's cores, without the guest | 0.457 | 0.472 | +6.5% (+4.2 to +9.4) | 24 |
| Side swipes: frames per second | 36.39 | 36.67 | no clear change (-0.7 to +1.8) | 24 |
| Side swipes: frame time p90, ms | 10 | 7 | -28.5% (-34.1 to -22.4) | 24 |
| Settings scroll: all cores | 0.3245 | 0.257 | -15.3% (-22.7 to -7.6) | 24 |
| Settings scroll: the guest's cores | 0.226 | 0.1525 | -24.9% (-33.4 to -15.3) | 24 |
| Settings scroll: emu's cores, without the guest | 0.0995 | 0.1025 | no clear change (-1.9 to +13.2) | 24 |
| Settings scroll: frames per second | 20.38 | 20.39 | no clear change (-7.1 to +3.9) | 24 |
| Settings scroll: frame time p90, ms | 5 | 5 | no clear change (-1.5 to +4.7) | 24 |
| Settings: start, ms | 236.5 | 215.5 | no clear change (-12.3 to +4.7) | 24 |
| Idle: all cores | 0.027 | 0.0285 | no clear change (-12.5 to +15.8) | 24 |
| Warm boot, s | 6.245 | 6.13 | no clear change (-2.0 to +1.0) | 24 |
| The guest's CPUs started, ms | 214 | 219.5 | +3.8% (+2.6 to +5.5) | 24 |
| CPU to boot, s | 15.54 | 15.37 | no clear change (-2.8 to +0.8) | 24 |
| RSS of the process tree, MB | 2308 | 2306 | no clear change (-0.3 to +0.3) | 24 |

**API 34 `android-wear`**: 1 runner with an EPYC 9V45, 1 EPYC 9V74, 2 EPYC 7763, 1 Xeon 8573C, 1 Xeon 6975P-C.

| Measure, API 34 `android-wear` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| App list scroll: all cores | 0.551 | 0.503 | -11.4% (-15.3 to -8.3) | 24 |
| App list scroll: the guest's cores | 0.3515 | 0.298 | -19.6% (-24.5 to -15.2) | 24 |
| App list scroll: emu's cores, without the guest | 0.195 | 0.202 | no clear change (-2.3 to +7.8) | 24 |
| App list scroll: frames per second | 26.06 | 25.79 | no clear change (-3.2 to +0.6) | 24 |
| App list scroll: frame time p90, ms | 6 | 5 | -11.9% (-17.2 to -6.3) | 24 |
| Side swipes: all cores | 1.24 | 1.11 | -13.8% (-19.8 to -9.0) | 24 |
| Side swipes: the guest's cores | 0.701 | 0.5575 | -25.5% (-32.8 to -18.6) | 24 |
| Side swipes: emu's cores, without the guest | 0.5235 | 0.5285 | no clear change (-1.0 to +5.1) | 24 |
| Side swipes: frames per second | 17.63 | 17.78 | no clear change (-0.4 to +0.5) | 24 |
| Side swipes: frame time p90, ms | 12 | 9 | -27.8% (-33.2 to -22.1) | 24 |
| Settings scroll: all cores | 0.635 | 0.576 | -12.8% (-17.0 to -9.1) | 24 |
| Settings scroll: the guest's cores | 0.395 | 0.314 | -21.4% (-26.0 to -17.3) | 24 |
| Settings scroll: emu's cores, without the guest | 0.2405 | 0.244 | no clear change (-4.7 to +6.2) | 24 |
| Settings scroll: frames per second | 32.45 | 31.22 | no clear change (-7.1 to +2.7) | 24 |
| Settings scroll: frame time p90, ms | 6 | 5 | -10.7% (-16.1 to -4.5) | 24 |
| Settings: start, ms | 400.5 | 365.5 | -10.1% (-13.3 to -6.7) | 24 |
| Idle: all cores | 0.026 | 0.0245 | no clear change (-15.2 to +36.2) | 24 |
| Warm boot, s | 10.16 | 10 | no clear change (-2.1 to +0.3) | 24 |
| The guest's CPUs started, ms | 291 | 306.5 | +3.2% (+1.5 to +5.0) | 24 |
| CPU to boot, s | 22.62 | 21.84 | -1.7% (-3.3 to -0.1) | 24 |
| RSS of the process tree, MB | 2334 | 2340 | no clear change (-0.3 to +0.6) | 24 |

TV: 1920x1080@320, driven by arrow keys (`adb shell input keyevent`), [run 52269821569](https://github.com/auto-mobile-oss/simee/actions/runs/52269821569). Its DNS server was an address that doesn't answer
(`-dns-server 192.0.2.1`), so that the home screen stayed plain. With a network it streams trailers and tips, others in every boot, and an earlier run with them (52197118771) gave no clear change on the home screen and is not used.

**API 36 `android-tv`**, runners: 1 EPYC 9V45, 1 Xeon 8573C, 1 EPYC 7763, 1 EPYC 9V74, 2 Xeon 6975P-C.

| Measure, API 36 `android-tv` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Home screen: all cores | 0.672 | 0.568 | -14.3% (-17.9 to -10.5) | 24 |
| Home screen: the guest's cores | 0.4635 | 0.3215 | -27.5% (-32.1 to -21.6) | 24 |
| Home screen: emu's cores, without the guest | 0.2095 | 0.2495 | +15.6% (+13.0 to +18.0) | 24 |
| Home screen: frames per second | 46.95 | 46.94 | no clear change (-0.1 to +0.1) | 24 |
| Home screen: frame time p90, ms | 5 | 5 | no clear change (-8.7 to +0.0) | 24 |
| Settings scroll: all cores | 0.975 | 0.7415 | -22.1% (-25.0 to -19.0) | 24 |
| Settings scroll: the guest's cores | 0.543 | 0.2855 | -44.7% (-48.7 to -39.8) | 24 |
| Settings scroll: emu's cores, without the guest | 0.432 | 0.4595 | +6.4% (+4.9 to +7.5) | 24 |
| Settings scroll: frames per second | 25.23 | 25.27 | no clear change (-0.4 to +0.3) | 24 |
| Settings scroll: frame time p90, ms | 10 | 7 | -24.9% (-29.0 to -20.5) | 24 |
| Settings: start, ms | 182 | 174.5 | no clear change (-7.1 to +1.0) | 24 |
| Idle: all cores | 0.055 | 0.054 | no clear change (-3.8 to +50.1) | 24 |
| Warm boot, s | 4.96 | 4.95 | no clear change (-1.7 to +2.0) | 24 |
| The guest's CPUs started, ms | 174.5 | 178.5 | +2.1% (+0.1 to +4.1) | 24 |
| CPU to boot, s | 12.62 | 12.65 | no clear change (-2.3 to +2.1) | 24 |
| RSS of the process tree, MB | 2429 | 2428 | no clear change (-0.4 to +0.3) | 24 |

### Linux with KVM: the graphics driver's sleeps on Play Store images (#5968)

The sleeps aren't the default since 2026-12-31: apps crashed more with them ([#6310](https://github.com/auto-mobile-oss/simee/issues/6310)). A boot has them only with `EMU_GUEST_WAITS=sleep`, and a default boot now waits as the image ships. In the text and tables below, "default" and the longer sleeps mean a boot with the change, as emu booted when they were measured.

[The sections above](#linux-with-kvm-the-graphics-drivers-sleeps-on-api-37-and-361-5623)' comparison on the Play Store phones of API 35 and 36, whose driver emu changes in place in the compressed `/vendor`:
one build of emu, the driver's waits as the image ships them (`EMU_GUEST_WAITS=stock`) against the default. The SDK emulator was not in the runs. 720x1280@320, 4 vCPUs and 2 GB, `lavapipe-26.2.8-12`,
warm boots, 2026-12-29, 24 pairs an image: 4 on each of 6 `ubuntu-24.04` runners (shared VMs, 4 vCPUs), the order alternating. simee d537445,
[run 52591075185](https://github.com/auto-mobile-oss/simee/actions/runs/52591075185), by `scripts/bench/hot-shaders.sh --rounds 4 --no-quiet-gate` on branch `bench/hot-shaders-play`, which is not merged;
the changes are from `scripts/bench/paired.py`. All devices booted and no pair was dropped.

These images update their apps after a boot, on 2 to 3 cores for minutes. So each scene waits until the guest has used less than a quarter of a core for 15 s, for 10 minutes at most. An earlier run without that wait
([52580701510](https://github.com/auto-mobile-oss/simee/actions/runs/52580701510)) had no clear change in the API 36 Settings scroll (-19 to +24%) and -13% in launcher swipes, and too few API 35 pairs for a table.

**API 36**: 3 runners with an EPYC 7763, 1 EPYC 9V45, 1 EPYC 9V74, 1 Xeon 6975P-C.

| Measure, API 36 `google_apis_playstore` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.635 | 0.559 | -13% (-17 to -8) | 24 |
| Settings scroll: the guest's cores | 0.414 | 0.31 | -25% (-30 to -20) | 24 |
| Settings scroll: emu's cores, without the guest | 0.219 | 0.242 | +12% (+7 to +17) | 24 |
| Settings scroll: emu CPU per frame, ms | 5.35 | 5.91 | +11% (+7 to +17) | 24 |
| Settings scroll: frames per second | 41.1 | 41.2 | no clear change (-0.5 to +1.0) | 24 |
| Settings scroll: frame time p90, ms | 5 | 5 | no clear change (-3 to +3) | 24 |
| Settings: start, ms | 486 | 446 | -8% (-15 to -2) | 24 |
| Launcher swipes: all cores | 0.625 | 0.541 | -14% (-17 to -11) | 24 |
| Launcher swipes: the guest's cores | 0.44 | 0.332 | -26% (-31 to -20) | 24 |
| Launcher swipes: emu's cores, without the guest | 0.187 | 0.211 | +12% (+8 to +16) | 24 |
| Launcher swipes: emu CPU per frame, ms | 6.96 | 7.73 | +12% (+8 to +16) | 24 |
| Launcher swipes: frames per second | 27.2 | 27.2 | no clear change (-0.3 to +1) | 24 |
| Launcher swipes: frame time p50, ms | 5 | 5 | no clear change (0 to 0) | 24 |
| Launcher swipes: frame time p90, ms | 9 | 7 | -23% (-26 to -20) | 24 |
| Idle: all cores | 0.113 | 0.113 | no clear change (-17 to +35) | 24 |
| Warm boot, s | 8.4 | 8.68 | no clear change (-0.8 to +4) | 24 |
| The guest's CPUs started, ms | 220 | 244 | +13% (+11 to +15) | 24 |
| CPU to boot, s | 23.5 | 23.9 | no clear change (-2 to +5) | 24 |
| emu's CPU to boot, without the guest, s | 2.77 | 3.17 | no clear change (-0.9 to +23) | 24 |
| RSS of the process tree, MB | 2,516 | 2,517 | no clear change (-0.2 to +0.3) | 24 |

**API 35**: 2 runners with an EPYC 7763, 1 EPYC 9V45, 1 EPYC 9V74, 1 Xeon 6973P-C, 1 Xeon 8573C. Google Play services crashed in 3 of the 24 boots on each side.

| Measure, API 35 `google_apis_playstore` | As shipped | Default | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Settings scroll: all cores | 0.819 | 0.777 | -10% (-19 to -1) | 24 |
| Settings scroll: the guest's cores | 0.532 | 0.401 | -20% (-32 to -6) | 24 |
| Settings scroll: emu's cores, without the guest | 0.307 | 0.309 | no clear change (-0.3 to +11) | 24 |
| Settings scroll: emu CPU per frame, ms | 7.01 | 7.21 | +6% (+2 to +10) | 24 |
| Settings scroll: frames per second | 44.2 | 43.7 | no clear change (-3 to +1) | 24 |
| Settings scroll: frame time p90, ms | 6 | 5 | no clear change (-19 to +6) | 24 |
| Settings: start, ms | 568 | 566 | no clear change (-10 to +4) | 24 |
| Launcher swipes: all cores | 0.986 | 0.867 | no clear change (-19 to +6) | 24 |
| Launcher swipes: the guest's cores | 0.557 | 0.407 | -22% (-37 to -3) | 24 |
| Launcher swipes: emu's cores, without the guest | 0.416 | 0.452 | +9% (+6 to +12) | 24 |
| Launcher swipes: emu CPU per frame, ms | 16.3 | 17 | +6% (+2 to +9) | 24 |
| Launcher swipes: frames per second | 25.9 | 27.1 | +3% (+0.1 to +6) | 24 |
| Launcher swipes: frame time p50, ms | 12 | 9.5 | -19% (-27 to -10) | 24 |
| Launcher swipes: frame time p90, ms | 36 | 25.5 | -22% (-28 to -15) | 24 |
| Idle: all cores | 0.102 | 0.126 | no clear change (-16 to +37) | 24 |
| Warm boot, s | 7.14 | 6.99 | no clear change (-4 to +0.2) | 24 |
| The guest's CPUs started, ms | 214 | 267 | +24% (+22 to +25) | 24 |
| CPU to boot, s | 29 | 28.4 | no clear change (-8 to +2) | 24 |
| emu's CPU to boot, without the guest, s | 3.19 | 3.25 | +6% (+3 to +9) | 24 |
| RSS of the process tree, MB | 2,822 | 2,824 | no clear change (-0.5 to +0.7) | 24 |

Worse by default: emu's own CPU, by 9 to 12% in launcher swipes on both images and by 12% in the API 36 Settings scroll; its CPU per frame, by 6 to 12%; its CPU to boot on API 35; and the guest's CPUs
start 24 to 53 ms later, as emu has the driver to look up and pack again. On API 35 the guest saves CPU in launcher swipes too, but all cores together show no clear change there.

### Linux with KVM: simee's x86 board, QEMU and the SDK emulator, one device

emu on its own x86 board (its default), emu with QEMU's board on KVM (`EMU_X86_BOARD=qemu`, QEMU 11.1.3), and the SDK emulator 37.3.10, all with
`-accel on`. simee 54bbeb957. API 36 `default` x86_64, 720x1280@320, 4 vCPUs and 2 GB (the SDK emulator raises its guest to 2560 MB), a new AVD for
every arm and round, 60 s to settle and a 60 s idle window, 2026-12-26. 18 pairs: 3 rounds on each of 6 GitHub-hosted runners (shared VMs, 4 vCPUs,
`ubuntu-latest`, Ubuntu 26.04 image 20261214.36.1): 3 with an EPYC 7763, 1 EPYC 9V74, 1 EPYC 9V45 and 1 Xeon 6975P-C, so Intel is one runner of the
six. The first arm changes with the round and the runner.
[Run 51964939820](https://github.com/auto-mobile-oss/simee/actions/runs/51964939820), by
`gh workflow run bench-linux.yml -f suite=one-device -f runners=6 -f rounds=3`, which runs
at tag v0.6.0 (later ones have no `emu` arm) `scripts/bench/linux-kvm.sh --arms native emu stock --scroll-apk APK --taps 60 --io --rounds 3 --no-quiet-gate`; the changes are from
`scripts/bench/paired.py`. No boot failed and no pair was dropped.

**The frame rows compare two software renderers more than two boards.** These runners have no GPU, so every arm draws on the CPU. The SDK emulator's
own choice is `lavapipe` for Vulkan and `swangle` for GLES, and Android's UI there draws with GLES, so its frames come from ANGLE on SwiftShader. emu's
guest draws its UI with Vulkan, on simee's lavapipe (`lavapipe-26.2.8-12`), on both of its boards. With a GPU the frame rows may look different, and with
both on SwiftShader most of the lead is gone ([below](#both-on-swiftshader)).
The renderers are from the logs of [run 51981992441](https://github.com/auto-mobile-oss/simee/actions/runs/51981992441), with the same releases and
image; this run kept none.

The memory rows aren't like for like against the SDK emulator either: its guest has 512 MB more RAM.

A change is simee's board against the other column: minus is lower on simee's board.

| Measure | simee's board | QEMU | SDK emulator | Against QEMU (95% interval) | Against the SDK emulator (95% interval) | Pairs |
| --- | --- | --- | --- | --- | --- | --- |
| Cold boot: until booted, s | 18.5 | 27.8 | 31.8 | -36% (-40 to -32) | -46% (-54 to -38) | 18 |
| Cold boot: until adb lists the device, s | 10.5 | 17.9 | 20.6 | -42% (-46 to -38) | -52% (-61 to -42) | 18 |
| Cold boot: peak RSS, MB | 2,314 | 2,413 | 3,002 | -4% (-5 to -2) | -23% (-23 to -22) | 18 |
| Warm boot: until booted, s | 8.12 | 13.3 | 20.3 | -41% (-45 to -37) | -64% (-69 to -57) | 18 |
| Warm boot: until adb lists the device, s | 3.67 | 5.89 | 11.5 | -40% (-46 to -32) | -72% (-79 to -62) | 18 |
| Warm boot: peak RSS, MB | 1,831 | 1,978 | 2,024 | -7% (-10 to -4) | -9% (-13 to -6) | 18 |
| Memory: RSS, MB | 2,326 | 2,436 | 2,646 | -4% (-5 to -4) | -12% (-13 to -11) | 18 |
| Memory: PSS, MB | 2,304 | 2,365 | 2,640 | -2% (-3 to -2) | -13% (-13 to -12) | 18 |
| Idle: KVM exits per second, all | 1,086 | 1,071 | 1,180 | no clear change (-6 to +8) | -10% (-15 to -5) | 18 |
| Idle: KVM exits per second, port I/O | 0 | 0 | 13 | +8.0 per second (+2.2 to +14) | -11 per second (-19 to -2.5) | 18 |
| Idle: KVM exits per second, MMIO | 17 | 1 | 32 | +1566% (+1542 to +1591) | -48% (-54 to -42) | 18 |
| Idle: KVM exits per second, halt | 260 | 257 | 298 | no clear change (-3 to +8) | -15% (-18 to -10) | 18 |
| Idle: KVM exits per second, host interrupt | 37 | 39 | 36 | no clear change (-17 to +4) | no clear change (-23 to +4) | 18 |
| Idle host CPU over 60 s, % of one core | 3.65 | 5.4 | 5.7 | -36% (-40 to -31) | -40% (-43 to -36) | 18 |
| Screenshot via simee: p50, ms | 16.5 | 17 | not measured | -2% (-4 to -0.05) | not measured | 18 |
| Screenshot via simee: p95, ms | 18.8 | 19.3 | not measured | no clear change (-35 to +33) | not measured | 18 |
| Screenshot via adb: p50, ms | 481 | 737 | 485 | -35% (-37 to -33) | no clear change (-8 to +1) | 18 |
| Screenshot via adb: p95, ms | 489 | 762 | 491 | -35% (-41 to -29) | no clear change (-7 to +4) | 18 |
| Launcher swipes: janky frames, % | 1.04 | 1.59 | 94.4 | -40% (-58 to -13) | -99% (-100 to -97) | 18 |
| Launcher swipes: frame time p50, ms | 5 | 5 | 99 | no clear change (-14 to +2) | -95% (-96 to -93) | 18 |
| Launcher swipes: frame time p90, ms | 9.5 | 11 | 175 | -13% (-19 to -7) | -95% (-95 to -94) | 18 |
| Launcher swipes: frame time p99, ms | 22 | 29 | 300 | no clear change (-46 to +30) | -91% (-94 to -87) | 18 |
| Launcher swipes: frames rendered | 536 | 532 | 272 | no clear change (-0.9 to +2) | +94% (+77 to +114) | 18 |
| Compose scroll: KVM exits per second, all | 6,638 | 8,093 | 17,420 | -17% (-19 to -15) | -64% (-69 to -58) | 18 |
| Compose scroll: KVM exits per second, port I/O | 0 | 0 | 32 | +8.0 per second (+2.2 to +14) | -30 per second (-38 to -21) | 18 |
| Compose scroll: KVM exits per second, MMIO | 498 | 787 | 12,658 | -35% (-40 to -30) | -96% (-97 to -95) | 18 |
| Compose scroll: KVM exits per second, halt | 1,748 | 1,612 | 1,132 | +8% (+8 to +9) | +46% (+31 to +63) | 18 |
| Compose scroll: KVM exits per second, host interrupt | 802 | 820 | 552 | no clear change (-6 to +1.0) | no clear change (-3 to +81) | 18 |
| Compose scroll: janky frames, % | 0 | 0 | 85.7 | no clear change (-0.02 to +0.03) | -71 points (-104 to -37) | 18 |
| Compose scroll: frame time p50, ms | 5 | 5 | 67 | no change | -91% (-94 to -88) | 18 |
| Compose scroll: frame time p90, ms | 5 | 5 | 79 | no clear change (-11 to +4) | -93% (-94 to -91) | 18 |
| Compose scroll: frame time p99, ms | 7 | 8 | 91 | -12% (-15 to -8) | -93% (-94 to -91) | 18 |
| Compose scroll: frames rendered | 1,204 | 1,210 | 648 | no clear change (-0.9 to +0.6) | +65% (+26 to +117) | 18 |
| Tap to the first changed frame: median, ms | 33.1 | 50 | not measured | -34% (-34 to -34) | not measured | 18 |
| Tap to the first changed frame: p90, ms | 33.5 | 51.7 | not measured | -35% (-35 to -35) | not measured | 18 |
| Taps with no changed frame | 0 | 0 | not measured | no change | not measured | 18 |
| Disk read, MiB/s | 1,016 | 640 | 905 | +51% (+38 to +65) | +20% (+5 to +37) | 18 |
| Disk write with fsync, MiB/s | 798 | 688 | 1,007 | +19% (+14 to +24) | no clear change (-33 to +12) | 18 |
| 4 KiB write and fsync, ms | 7.61 | 9.14 | 6.5 | -15% (-19 to -11) | no clear change (-17 to +35) | 18 |
| Network to the guest, MiB/s | 607 | 229 | 77.3 | +196% (+171 to +225) | +746% (+548 to +1004) | 18 |
| Network from the guest, MiB/s | 138 | 158 | 53.5 | no clear change (-22 to +14) | +141% (+56 to +270) | 18 |

Worse on simee's board: more halt exits during the Compose scroll than either, and a few more port I/O exits than QEMU, both inside a lower total. KVM's
MMIO count leaves out doorbells the kernel completes itself, so the idle MMIO row doesn't compare simee's board with QEMU's; the totals do. Two medians
are better on the SDK emulator without a clear change: writing 256 MiB with fsync, and a 4 KiB write and fsync. The SDK emulator has no row for
simee's screenshots and taps, which need emu's display socket.

#### The SDK emulator with `-gpu lavapipe`

The same comparison with the SDK emulator asked for the renderer nearest to simee's. `-gpu lavapipe` is what it picks by itself: its log names the same
two renderers either way (`vulkan_mode_selected:lavapipe gles_mode_selected:swangle`), so its UI is still drawn by SwiftShader and the two SDK columns
are one configuration measured twice. 2026-12-26, simee 4a5d33d, 18 pairs on 6 other runners of the same image (3 EPYC 7763, 2 EPYC 9V74, 1 Xeon Platinum
8573C), the image, AVD and method above, no failed boot and no dropped pair.
[Run 51981992441](https://github.com/auto-mobile-oss/simee/actions/runs/51981992441), by
`gh workflow run bench-linux.yml -f suite=one-device-lavapipe -f runners=6 -f rounds=3`. Only the frame rows are listed.

| Measure | simee's board | SDK emulator, `-gpu lavapipe` | SDK emulator | Against `-gpu lavapipe` (95% interval) | Against its default (95% interval) | Pairs |
| --- | --- | --- | --- | --- | --- | --- |
| Launcher swipes: janky frames, % | 1.13 | 94.6 | 95.1 | -99% (-99 to -98) | -99% (-99 to -98) | 18 |
| Launcher swipes: frame time p50, ms | 5 | 105 | 109 | -95% (-96 to -95) | -95% (-96 to -95) | 18 |
| Launcher swipes: frame time p90, ms | 11 | 200 | 200 | -94% (-95 to -94) | -94% (-95 to -94) | 18 |
| Launcher swipes: frame time p99, ms | 25.5 | 300 | 300 | -91% (-93 to -88) | -91% (-93 to -88) | 18 |
| Launcher swipes: frames rendered | 532 | 268 | 270 | +97% (+89 to +104) | +96% (+89 to +104) | 18 |
| Compose scroll: janky frames, % | 0 | 91.4 | 90.2 | -87 points (-98 to -77) | -86 points (-97 to -75) | 18 |
| Compose scroll: frame time p50, ms | 5 | 71 | 71 | -93% (-93 to -92) | -93% (-93 to -92) | 18 |
| Compose scroll: frame time p90, ms | 5 | 85 | 81 | -94% (-94 to -93) | -94% (-94 to -93) | 18 |
| Compose scroll: frame time p99, ms | 7 | 121 | 105 | -94% (-95 to -94) | -94% (-95 to -93) | 18 |
| Compose scroll: frames rendered | 1,215 | 630 | 647 | +89% (+70 to +110) | +86% (+65 to +110) | 18 |

Worse on simee's board: about half again as many halt and host interrupt exits during the Compose scroll, inside a total that is 62% lower.

#### Both on SwiftShader

Measured when emu made the guest's graphics driver sleep while it waits by default, which it no longer does (#6310): emu's CPU and exit counts while Android draws, the halt exits among them, aren't those of a default boot now.

The same comparison with both emulators told to draw with SwiftShader (`-gpu swiftshader_indirect`), so that the renderer is no longer what differs most
([#3286](https://github.com/auto-mobile-oss/simee/issues/3286)). simee 0c1837b (main's e056f46dd and this suite) and the SDK emulator 37.3.10, 2026-12-29,
36 pairs: 3 rounds on each of 12 other runners of the same image (shared VMs, 4 vCPUs): 5 EPYC 9V45, 2 EPYC 9V74, 2 EPYC 7763, 2 Xeon Platinum 8370C and
1 Xeon Platinum 8573C. The Android image, AVD and method are those above. No boot failed. In two rounds the SDK emulator's app drew no frame in the Compose
scroll, so those two pairs are dropped from its rows. The second run was started because the first had only 17 pairs for them; the table is both together.
Runs [52571015959](https://github.com/auto-mobile-oss/simee/actions/runs/52571015959) and
[52579133962](https://github.com/auto-mobile-oss/simee/actions/runs/52579133962), each by
`gh workflow run bench-linux.yml -f suite=one-device-swiftshader -f runners=6 -f rounds=3`; the changes are from `scripts/bench/paired.py`.

**On one renderer simee's large lead in frame times is gone**, so it came from the renderer, simee's lavapipe, and not from the board. What is left goes both
ways: a shorter median frame in the Compose scroll, a longer 90th percentile frame in the launcher. Boot times, memory and idle CPU stay lower on simee's
board. Two differences remain. Android's UI still draws with Vulkan on simee's board and with GLES on the SDK emulator, as each sets its guest up, so
SwiftShader's Vulkan driver is compared with its GLES one. And the SDK emulator raises its guest to 2560 MB, 512 MB more, which its memory rows include.

| Measure | simee's board | SDK emulator | Against the SDK emulator (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| Cold boot: until booted, s | 15.4 | 37.9 | -64% (-66 to -60) | 36 |
| Cold boot: until adb lists the device, s | 8.88 | 18.9 | -59% (-64 to -54) | 36 |
| Cold boot: peak RSS, MB | 2,182 | 3,185 | -32% (-33 to -32) | 36 |
| Warm boot: until booted, s | 8.12 | 30 | -76% (-78 to -74) | 36 |
| Warm boot: until adb lists the device, s | 2.96 | 11.4 | -76% (-80 to -72) | 36 |
| Warm boot: peak RSS, MB | 1,744 | 2,289 | -25% (-26 to -24) | 36 |
| Memory: RSS, MB | 2,212 | 2,927 | -24% (-25 to -24) | 36 |
| Memory: PSS, MB | 2,189 | 2,921 | -25% (-25 to -25) | 36 |
| Idle: KVM exits per second, all | 1,088 | 1,220 | -12% (-15 to -9) | 36 |
| Idle: KVM exits per second, port I/O | 0 | 13 | -12 per second (-16 to -9.1) | 36 |
| Idle: KVM exits per second, MMIO | 17 | 36 | -55% (-57 to -52) | 36 |
| Idle: KVM exits per second, halt | 266 | 308 | -15% (-18 to -12) | 36 |
| Idle: KVM exits per second, host interrupt | 33.5 | 35.5 | -19% (-27 to -9) | 36 |
| Idle host CPU over 60 s, % of one core | 3.1 | 4.8 | -40% (-45 to -35) | 36 |
| Screenshot via adb: p50, ms | 454 | 393 | no clear change (-2 to +23) | 36 |
| Screenshot via adb: p95, ms | 467 | 408 | no clear change (-2 to +23) | 36 |
| Launcher swipes: janky frames, % | 63.2 | 57 | +7% (+3 to +11) | 36 |
| Launcher swipes: frame time p50, ms | 50.5 | 44 | no clear change (-2 to +38) | 36 |
| Launcher swipes: frame time p90, ms | 113 | 95 | +22% (+10 to +35) | 36 |
| Launcher swipes: frame time p99, ms | 150 | 175 | -17% (-23 to -10) | 36 |
| Launcher swipes: frames rendered | 338 | 344 | no clear change (-10 to +17) | 36 |
| Compose scroll: KVM exits per second, all | 20,453 | 19,158 | +9% (+0.04 to +20) | 34 |
| Compose scroll: KVM exits per second, port I/O | 0 | 32.5 | -32 per second (-35 to -28) | 34 |
| Compose scroll: KVM exits per second, MMIO | 792 | 13,483 | -94% (-95 to -94) | 34 |
| Compose scroll: KVM exits per second, halt | 5,524 | 1,565 | +259% (+240 to +282) | 34 |
| Compose scroll: KVM exits per second, host interrupt | 952 | 642 | +39% (+31 to +48) | 34 |
| Compose scroll: janky frames, % | 1.33 | 3.42 | no clear change (-82 to +58) | 34 |
| Compose scroll: frame time p50, ms | 11 | 16 | -26% (-40 to -5) | 34 |
| Compose scroll: frame time p90, ms | 13 | 16 | no clear change (-29 to +39) | 34 |
| Compose scroll: frame time p99, ms | 35 | 30 | no clear change (-17 to +46) | 34 |
| Compose scroll: frames rendered | 1,198 | 1,198 | no clear change (-10 to +2) | 34 |

Worse on simee's board: more janky frames and a longer 90th percentile frame in the launcher, and during the Compose scroll 9% more KVM exits, with about 3.6
times the halt exits and 39% more host interrupt exits. The median screenshot through adb is slower too, without a clear change.

### Linux with KVM: simee's x86 board, QEMU and the SDK emulator, two devices at once

The same arms, AVDs and method as for one device, but two of each arm's devices start together and share the runner's 4 vCPUs; each value is for both
devices. The SDK emulator's guests have 512 MB more RAM each. simee a00b66a22, 2026-12-26, 18 pairs: 3 rounds on each of 6 GitHub-hosted runners
(shared VMs, 4 vCPUs, `ubuntu-latest`, Ubuntu 26.04 image 20261214.36.1): 3 with a Xeon 6975P-C, 1 Xeon Platinum 8573C and 2 EPYC 9V45.
[Run 51989766911](https://github.com/auto-mobile-oss/simee/actions/runs/51989766911), by
`gh workflow run bench-linux.yml -f suite=two-devices -f runners=6 -f rounds=3`, which runs
at tag v0.6.0 `scripts/bench/linux-kvm.sh --arms native emu stock --devices 2 --rounds 3 --no-quiet-gate`. No boot failed and no pair was dropped.

| Measure | simee's board | QEMU | SDK emulator | Against QEMU (95% interval) | Against the SDK emulator (95% interval) | Pairs |
| --- | --- | --- | --- | --- | --- | --- |
| Cold boot: launch until all booted, s | 25.9 | 37 | 50.3 | -39% (-51 to -22) | -48% (-58 to -36) | 18 |
| Cold boot: launch until the median device booted, s | 25 | 36.4 | 49.2 | -39% (-52 to -23) | -49% (-58 to -38) | 18 |
| Warm boot: launch until all booted, s | 14.1 | 21.3 | 32.8 | -42% (-53 to -29) | -60% (-67 to -51) | 18 |
| Warm boot: launch until the median device booted, s | 13.6 | 20.6 | 32.4 | -42% (-54 to -28) | -60% (-68 to -52) | 18 |
| Memory: RSS of all, MB | 4,674 | 4,822 | 5,108 | -3% (-4 to -3) | -8% (-9 to -7) | 18 |
| Memory: PSS of all, MB | 4,574 | 4,618 | 4,985 | -1.0% (-2 to -0.4) | -8% (-9 to -7) | 18 |
| Idle: KVM exits per second, all | 2,146 | 2,406 | 2,615 | -12% (-20 to -4) | -18% (-21 to -15) | 18 |
| Idle: KVM exits per second, port I/O | 0 | 0 | 58 | +8.0 per second (+0.5 to +16) | -53 per second (-67 to -39) | 18 |
| Idle: KVM exits per second, MMIO | 33 | 2.5 | 85.5 | +1032% (+681 to +1542) | -61% (-62 to -59) | 18 |
| Idle: KVM exits per second, halt | 521 | 522 | 641 | no clear change (-4 to +3) | -20% (-22 to -17) | 18 |
| Idle: KVM exits per second, host interrupt | 60.5 | 83.5 | 91.5 | no clear change (-51 to +12) | -31% (-44 to -15) | 18 |
| Idle host CPU over 60 s, % of one core | 6.6 | 10.6 | 11.3 | -44% (-59 to -24) | -45% (-54 to -34) | 18 |

Worse on simee's board: a few more port I/O exits than QEMU, inside a lower total. As with one device, the MMIO row doesn't compare it with QEMU's board.

### Linux with KVM: simee's x86 board, QEMU and the SDK emulator, four devices at once

The same arms, AVDs and method as for one device, but four of each arm's devices start together and share the runner's 4 vCPUs; each value is for all
four. The SDK emulator's guests have 512 MB more RAM each. simee 702193225, 2026-12-26, 18 pairs: 3 rounds on each of 6 GitHub-hosted runners
(shared VMs, 4 vCPUs, `ubuntu-latest`, Ubuntu 26.04 image 20261214.36.1): 3 with an EPYC 9V74, 1 EPYC 9V45, 1 Xeon Platinum 8573C and 1 Xeon 6975P-C.
[Run 52014372390](https://github.com/auto-mobile-oss/simee/actions/runs/52014372390), by
`gh workflow run bench-linux.yml -f suite=four-devices -f runners=6 -f rounds=3`, which runs
at tag v0.6.0 `scripts/bench/linux-kvm.sh --arms native emu stock --devices 4 --rounds 3 --no-quiet-gate`. No boot failed, of 72 cold and 72 warm ones of each
arm, and no pair was dropped. It needs a build with the fix for [#5423](https://github.com/auto-mobile-oss/simee/issues/5423), merged on the same day:
before it, some warm boots of four devices never finished on emu.

| Measure | simee's board | QEMU | SDK emulator | Against QEMU (95% interval) | Against the SDK emulator (95% interval) | Pairs |
| --- | --- | --- | --- | --- | --- | --- |
| Cold boot: launch until all booted, s | 60.4 | 85.8 | 104 | -34% (-39 to -29) | -42% (-48 to -35) | 18 |
| Cold boot: launch until the median device booted, s | 57.2 | 81.4 | 96.2 | -36% (-42 to -29) | -43% (-50 to -35) | 18 |
| Warm boot: launch until all booted, s | 28.5 | 41.4 | 58.6 | -33% (-37 to -29) | -52% (-58 to -45) | 18 |
| Warm boot: launch until the median device booted, s | 26.4 | 39.6 | 55.7 | -35% (-38 to -31) | -52% (-57 to -47) | 18 |
| Memory: RSS of all, MB | 9,227 | 9,454 | 9,890 | -2% (-3 to -2) | -7% (-7 to -6) | 18 |
| Memory: PSS of all, MB | 8,973 | 8,981 | 9,537 | no clear change (-0.5 to +0.3) | -6% (-6 to -5) | 18 |
| Idle: KVM exits per second, all | 4,187 | 4,784 | 5,403 | no clear change (-36 to +2) | -26% (-34 to -18) | 18 |
| Idle: KVM exits per second, port I/O | 0 | 0 | 95.5 | no clear change (-3.0 to +11) | -95 per second (-113 to -77) | 18 |
| Idle: KVM exits per second, MMIO | 67 | 5 | 185 | +1073% (+750 to +1518) | -69% (-79 to -55) | 18 |
| Idle: KVM exits per second, halt | 1,012 | 1,012 | 1,348 | no clear change (-9 to +6) | -28% (-35 to -20) | 18 |
| Idle: KVM exits per second, host interrupt | 140 | 171 | 208 | no clear change (-70 to +23) | -41% (-52 to -27) | 18 |
| Idle host CPU over 60 s, % of one core | 11.2 | 18.4 | 21 | -52% (-72 to -16) | -50% (-56 to -43) | 18 |

Worse on simee's board: only the idle MMIO exits, and as with one device that row doesn't compare it with QEMU's board. The total of the exits and the PSS
have no clear change against QEMU.

Not measured with two or four devices: the time until adb lists each device, peak memory, screenshots, swipes, the Compose scroll, taps, disk and network. The
benchmark measures those on one device only.

### Linux without KVM: simee's own x86-64 CPU and patched QEMU (#4841)

One build of emu (a6bcd51aa) as a user without KVM gets it, on [simee's own x86-64 CPU](android.md#software-mode-linux-without-kvm), against the same
build with the guest in QEMU 11.1.3 with simee's patches (`EMU_X86_BOARD=qemu`, release `simee-2026.12.24.1`), the default until then; v0.6.0 was the last release that has both. The SDK emulator was not in the run.
API 36 `default` x86_64, 720x1280@320, 4 vCPUs and 2 GB, 2026-12-26. `/dev/kvm` was closed to both. 18 pairs for each row: 3 on each of 6 `ubuntu-24.04`
runners (4 vCPUs, 16 GB), the order alternating.

- Boots, idle and memory: 3 runners with a Xeon Platinum 8573C, 1 EPYC 7763, 1 Xeon 6975P-C, 1 EPYC 9V45.
- Frames, app starts and the API: 4 with an EPYC 9V74, 1 Xeon 6975P-C, 1 Xeon 6973P-C.
- The rest: 2 with a Xeon Platinum 8573C, 2 EPYC 7763, 1 Xeon Platinum 8370C, 1 Xeon 6975P-C.

No boot failed and no pair was dropped. A first start of the run was cancelled after 9 minutes, before it had a result, and all of it ran again.
[Run 52013430529](https://github.com/auto-mobile-oss/simee/actions/runs/52013430529), by `.github/x86-use/hive.sh boot`, `ui` and `work`, and the table by
`.github/x86-use/shared.py`, on branch `x86-use/shared` (66ee10357), which is not merged.

| Measure | Patched QEMU | simee's own CPU | Change (95% interval) | Pairs |
| --- | --- | --- | --- | --- |
| First boot, s | 130 | 81.0 | -39% (-40 to -37) | 18 |
| First boot, host CPU seconds | 335 | 215 | -36% (-37 to -35) | 18 |
| Second boot, s | 71.1 | 43.4 | -40% (-42 to -38) | 18 |
| Second boot, host CPU seconds | 192 | 122 | -37% (-40 to -34) | 18 |
| Host CPU 60 to 120 s after a boot, cores | 0.186 | 0.0875 | -54% (-66 to -42) | 18 |
| Idle: host CPU 240 to 300 s after a boot, cores | 0.133 | 0.0807 | -43% (-47 to -38) | 18 |
| Memory: proportional set of all processes, MB | 3,461 | 2,716 | -22% (-22 to -21) | 18 |
| Launcher swipes: frames a second | 21.2 | 27.3 | +28% (+21 to +36) | 18 |
| Launcher swipes: frame time p50, ms | 30.0 | 17.0 | -43% (-50 to -36) | 18 |
| Launcher swipes: frame time p90, ms | 81.0 | 42.0 | -48% (-51 to -45) | 18 |
| Launcher swipes: janky frames, % | 39.5 | 15.9 | -59% (-62 to -56) | 18 |
| Launcher swipes: host CPU, cores | 1.48 | 1.14 | -25% (-27 to -22) | 18 |
| Settings scroll: frames a second | 38.5 | 38.8 | no clear change (-1 to +2) | 18 |
| Settings scroll: frame time p50, ms | 16.0 | 7.00 | -54% (-59 to -50) | 18 |
| Settings scroll: janky frames, % | 2.89 | 0.1 | -95% (-99 to -91) | 18 |
| Settings: cold start, ms | 1,974 | 1,426 | -28% (-30 to -25) | 18 |
| The Playground app (Compose): cold start, ms | 7,746 | 4,959 | -37% (-39 to -35) | 18 |
| The Playground app: start from the background, ms | 338 | 239 | -30% (-35 to -25) | 18 |
| A tap to the first changed frame, ms | 34.3 | 33.2 | no clear change (-19 to +4) | 18 |
| API: a tap, then a screenshot, ms | 14.1 | 13.3 | -6% (-7 to -5) | 18 |
| API: `observe`, ms | 150 | 120 | -23% (-26 to -19) | 18 |
| `adb shell echo`, ms | 63.4 | 83.1 | +30% (+20 to +40) | 18 |
| `adb shell pm list packages`, ms | 199 | 262 | +30% (+21 to +39) | 18 |
| `adb push`, MiB/s | 53.1 | 93.5 | +84% (+66 to +103) | 18 |
| `adb pull`, MiB/s | 118 | 211 | +78% (+40 to +116) | 18 |
| `adb install` of a 39 MB app, s | 1.84 | 0.964 | -47% (-50 to -44) | 18 |
| `dex2oat`: the launcher to `speed`, s | 20.5 | 14.5 | -28% (-30 to -25) | 18 |
| A shell loop of 100,000 steps, ms | 5,425 | 2,308 | -60% (-69 to -51) | 18 |
| 4 `md5sum` of 64 MiB at once, ms | 1,307 | 1,229 | -5% (-9 to -1) | 18 |
| A bytecode interpreter's step, ns | 13.5 | 60.1 | +346% (+300 to +393) | 18 |
| A SHA-256 round in C, ns | 6.16 | 4.16 | -26% (-44 to -7) | 18 |
| SSE matrix product: a multiply-add, ns | 12.7 | 0.279 | -97% (-98 to -96) | 18 |
| libm's `sin`, `exp` and `pow`, ns | 858 | 84.6 | -90% (-91 to -89) | 18 |
| A random load in 64 MiB, ns | 138 | 200 | +39% (+32 to +46) | 18 |
| A system call, ns | 436 | 263 | -39% (-43 to -35) | 18 |
| A page fault, new page, µs | 8.57 | 6.64 | -23% (-31 to -14) | 18 |
| `fork` and `exec` of `true`, ms | 65.5 | 76.9 | +19% (+14 to +25) | 18 |
| A function that another process has run: its first run in a new process, µs | 0.996 | 21.2 | +1854% (+1339 to +2369) | 18 |
| Java: arithmetic on arrays, first pass, ms | 49.0 | 33.0 | -32% (-42 to -22) | 18 |
| Java: arithmetic on arrays, later passes, ms | 17.6 | 4.23 | -77% (-79 to -75) | 18 |
| Java: hash maps and strings, later passes, ms | 25.4 | 16.5 | -28% (-45 to -10) | 18 |

**Slower than in QEMU:** starting programs, from `adb shell` too; the first run of code that another process has run before; random loads in a large area of
memory; a bytecode interpreter whose operations are close together. On one of the six runners, the Xeon Platinum 8370C, the SHA-256 round was slower too (6.19 ns against
5.75). An earlier run with 5 rounds on one EPYC 9V74 ([51993431363](https://github.com/auto-mobile-oss/simee/actions/runs/51993431363)) had the SHA-256 round
45% slower and the 4 `md5sum` 17% slower; all its other rows with a clear change went the way they go here.

This build kept 256 MiB of translated code, and since 2026-12-30 `emu` keeps 512 (#4837). On two runners 512 took 3,534 and 3,510 MiB of memory in place of
3,102 and 3,055 (`emu`'s proportional set, after more app starts than here), and 0.82 and 0.85 of the time to start three apps in turn, 0.91 and 0.90 for
Settings ([run 52695589319](https://github.com/auto-mobile-oss/simee/actions/runs/52695589319), an EPYC 9V74 and an EPYC 7763, 6 alternated rounds on each). The rows above weren't measured
again with it.

This build doesn't have copied blocks ([#5526](https://github.com/auto-mobile-oss/simee/pull/5526)), which came after it and are about the first two of those, nor
the larger table of pages for programs that use much memory (#4835), about the third: random loads in 64 MiB took 0.56 of the time before it
([run 52555752370](https://github.com/auto-mobile-oss/simee/actions/runs/52555752370), a Xeon 6975P-C, medians of 3 alternated rounds), nor
the second line that an address has in the jump cache (#4837), about the fourth: a call to one of 8 addresses in the same 64 bytes took 15 ns in place of 109
([run 52571411833](https://github.com/auto-mobile-oss/simee/actions/runs/52571411833), a Xeon 6975P-C, medians of 7 alternated rounds), nor the blocks
that are copied along with one (#4837), about the first two again: starts of `true` took 0.86 and 0.89 of the time before it, and of `ls` 0.87 and 0.89
([run 52657339422](https://github.com/auto-mobile-oss/simee/actions/runs/52657339422), two runners with an EPYC 9V74, 2026-12-29, geometric means of 6 alternated
rounds on each), and on three with an Intel CPU 0.84, 0.86 and 0.89, and 0.85, 0.85 and 0.85 ([run 52682046744](https://github.com/auto-mobile-oss/simee/actions/runs/52682046744),
two Xeon 6975P-C and a Xeon Platinum 8370C, 2026-12-30, the same way). None of them has been measured against QEMU by these rules.

### Linux arm64 without KVM: what a trapped system call and a page fault cost in native guest code (#6234)

Native guest user code (`EMU_ARM_NATIVE=1`, off by default) with two versions of its stub, **before** (a signal handler in the stub, 5c2caede04) and
**traced** (`ptrace`, [#6374](https://github.com/auto-mobile-oss/simee/pull/6374)), and the same guest **interpreted**. 2026-12-31, six `ubuntu-24.04-arm`
runners (image 20261213.212.1, kernel 7.0, 4 vCPUs, 4 KiB pages; 4 Neoverse-N2, 2 Neoverse-V3), 30 pairs for each row: 5 rounds on each, every arm in turn,
each round starting one arm later. The guest is API 36's `default` arm64 kernel with [a static program](research/arm64-translator/guest-bench.c) as `/init`.
[Run 52955224487](https://github.com/auto-mobile-oss/simee/actions/runs/52955224487) at 17a306a13, by `.github/workflows/arm64-trap-bench.yml`:
`scripts/bench/arm64-trap.sh --image <system-images/android-36/default/arm64-v8a> --rounds 5` on each, the table by `scripts/bench/paired.py --base traced`.

"Traced against" is how much the traced stub is above (+) or below (-) the other arm, with its 95% interval.

| Measure | before | traced | traced against before | interpreted | traced against interpreted |
| --- | --- | --- | --- | --- | --- |
| In the guest: a system call (`getpid`), µs | 30.2 | 33.0 | +10% (+9 to +11) | 19.7 | +73% (+66 to +80) |
| In the guest: a first touch of a page, µs | 300 | 305 | +2% (+2 to +3) | 252 | +23% (+21 to +25) |
| In the guest, host pinned to one processor: a system call, µs | 44.3 | 32.6 | -25% (-29 to -21) | 19.7 | +60% (+49 to +71) |
| In the guest, one processor: a first touch of a page, µs | 402 | 356 | -11% (-12 to -9) | 252 | +37% (+28 to +45) |
| The stub alone, placed by the host: a trapped call, ns | 2,311 | 11,272 | +401% (+370 to +433) | | |
| The stub alone, placed by the host: a page fault, ns | 7,524 | 23,717 | +209% (+190 to +230) | | |
| The stub alone, on two processors: a trapped call, ns | 2,353 | 11,258 | +394% (+365 to +426) | | |
| The stub alone, on two processors: a page fault, ns | 28,941 | 27,331 | no clear change (-11 to +4) | | |
| The stub alone, on one processor: a trapped call, ns | 28,017 | 7,113 | -75% (-77 to -73) | | |
| The stub alone, on one processor: a page fault, ns | 70,982 | 57,632 | -24% (-31 to -16) | | |

- **Worse with the traced stub:** a system call and a first touch in the guest, a trapped call and a fault of the stub alone placed by the host, and a
  call across two processors. Better with everything on one processor, in the guest and alone.
- **The stub alone repeats a trap with no work between.** In the guest the kernel's work comes between, and tracing adds 2.8 µs to a system call, not 9.
  The likely reason is that back to back, neither side of the old stub ever stops looking for the other; that was not measured.
- **The noise:** the traced binaries ran twice in every round. The two differed by no clear change on every row: within 1% on all but the one-processor
  call (-9 to +4) and the two-processor fault (-3 to +5).
- **The whole run repeats:** [run 52976676386](https://github.com/auto-mobile-oss/simee/actions/runs/52976676386), the same day at a5e241d3f on six other
  runners (5 Neoverse-N2, 1 Neoverse-V3), gave +10%, +2%, -26% and -11% for the four guest rows, in the table's order.
- **No guest run failed and no pair was dropped.** Every native guest run is refused unless `emu` counted at least the system calls and faults the guest
  made: 100,037 calls for 100,000, and 32,812 faults for 16,384 first touches (two for each).
- **Spread inside a runner:** the interquartile range over the median of 5 rounds was under 0.03 on every guest row. Four stub values on three runners were
  over the 0.10 budget: a one-processor call (0.27 traced on one, 0.23 before on another), a two-processor fault (0.14, the second traced arm) and, on one,
  before's fault placed by the host (0.58).

## Not yet measured

The claims nobody has run yet are in [benchmarks-pending.md](benchmarks-pending.md), one bullet
each. An unmeasured claim goes there until a row here replaces it.

Host Spotlight cost of an iOS farm (#2737): not measurable on a host with indexing off, where both
arms of the A/B are the same. The `.noindex` farm-set recipe in
[farm.md](farm.md#a-farm-device-set-outside-spotlight) is how to measure it on a host with indexing on.
