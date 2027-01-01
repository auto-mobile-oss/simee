# Android in simee's container on arm64 Linux, measured

Lane of the arm64 speed campaign ([#210](https://github.com/auto-mobile-oss/simee/issues/210)): a host whose kernel has
binder needs no CPU emulated at all. `-backend container` runs Android 15's userspace natively on the host's kernel.
This file holds what was measured on GitHub's hosted `ubuntu-24.04-arm` runners (shared machines: **not publishable**,
so none of it is in `docs/benchmarks.md` or the README), which hosts have binder, what the container lacks and how its
isolation differs from a VM's.

Every measurement here is `scripts/container-bench.sh`, run by `.github/workflows/container-bench.yml`; its app part is
`scripts/soft-arm-apps.sh`, the script the software CPU's numbers in
[arm64-translator.md](../arm64-translator.md) come from.

## 1. Which hosts have binder

"Step" is what a user does once. The probe (`emu -backend container -accel-check`) prints the step for the host it runs on.

| Host | Binder | Evidence |
| --- | --- | --- |
| GitHub `ubuntu-24.04-arm` (Azure image, kernel 7.0.0-1020-azure) | **Yes, one `modprobe`.** `CONFIG_ANDROID_BINDER_IPC=m`, `CONFIG_ANDROID_BINDERFS=m`, `CONFIG_ANDROID_BINDER_DEVICES=""`; `binder_linux.ko.zst` is in the image's own modules (no `linux-modules-extra` install was needed on this image) | measured: `host-steps.txt` of run 53094381222 on two runners (Neoverse-N2 and Neoverse-V3): `sudo modprobe binder_linux devices=binder,hwbinder,vndbinder`, then `nodev binder` in `/proc/filesystems` |
| Ubuntu 24.04 arm64 on another kernel flavor (`generic`, cloud flavors) | Yes after `apt install linux-modules-extra-$(uname -r)` and the same `modprobe` | the Lima spike on #210 (6.8.0-147-generic, Apple M3 guest); Ubuntu ships `binder_linux` in its `linux-modules-extra` packages ([contents search](https://packages.ubuntu.com/search?searchon=contents&keywords=binder_linux.ko&mode=filename&suite=noble&arch=arm64)); not re-run on each cloud flavor (AWS, Oracle, GCP) here |
| AWS Graviton, Oracle Ampere A1, GCP Axion with Ubuntu | Expected yes, same step | inferred from the Ubuntu rows: their kernels are Ubuntu's; not booted here |
| Amazon Linux on Graviton | Only with the `redroid-modules` DKMS package (needs `kernel-devel`) | cited from #210's matrix ([redroid-modules](https://github.com/remote-android/redroid-modules)); not run |
| Raspberry Pi OS (Pi 5) | Reported to have binder built in (`CONFIG_ANDROID_BINDER_IPC=y`), but its default kernel has **16 KiB pages** and lacks `CONFIG_PSI`; the Android images need 4 KiB pages, so `kernel8.img` (4 KiB) is needed | cited: [waydroid#1171](https://github.com/waydroid/waydroid/issues/1171), which reports binder failing on a Pi 5 with kernel 6.1.0-rpi6-rpi-v8; not run |
| Asahi (Fedora Asahi Remix) | Unknown; **16 KiB pages** make the image's 4 KiB binaries unrunnable without a 4 KiB-page kernel | cited: aurora-silicon packaging notes on [Waydroid needing a 4K userpage wrapper](https://github.com/aurora-silicon/alarm-aurora/pull/1102); not run |
| Docker Desktop, OrbStack, Colima on a Mac | No, or one-time in a Lima guest | #210's matrix |
| Hive's Firecracker VM (x86-64, 6.1.189) | No (no binder, no module loading) | `docs/android.md`'s probe |

Planning facts, cited: the C binder driver leaves mainline in Linux 7.4 and Rust Binder replaces it
([kernel Kconfig history](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/log/drivers/android/Kconfig)),
so on newer kernels `CONFIG_ANDROID_BINDER_IPC` can read "not set" while binderfs works; the probe test-mounts binderfs
and does not read the config, so it follows. The pinned image needs a 4 KiB page kernel.

Owner decision 2026-12-01 (#210): the container is used only where the kernel already has binderfs; no module shipping.
The step above is the user's.

## 2. What it costs on an arm64 runner

GitHub's hosted `ubuntu-24.04-arm` (4 vCPUs, 16 GB, no `/dev/kvm`, kernel 7.0.0-1020-azure). Two kinds of machine came up:
Neoverse-N2 (`N2`) and Neoverse-V3 (`V3`). Every run is two runners per dispatch, with variants run in both orders on
the two (each dispatch's plan is in this branch's history). 2027-01-01. Shared machines:
the numbers are for comparing options on one runner, not for publishing. Boots are `emu`'s start to `sys.boot_completed`,
polled every 0.2 s; "home" is the launcher resumed; "cold" is empty data (`-wipe-data`), "warm" is kept data. Each cell is
the median of the boots of one job; ranges are across jobs (six on N2, four on V3).

| Measure (Android 15, 720x1280, 4 cores, SwiftShader) | N2 | V3 |
| --- | --- | --- |
| Boot to `boot_completed`, empty data | 10.9 to 12.6 s | 8.1 to 8.9 s |
| Boot to `boot_completed`, kept data | 10.6 to 12.0 s | 7.7 to 8.5 s |
| Launcher in front | 0.2 to 0.6 s after that | 0.1 to 0.5 s after that |
| `emu`'s own start (image ready, container running) | 0.2 s | 0.2 s |
| First boot on a host that never had the image (download, verify, unpack, boot) | 25 to 28 s | 22.5 to 25 s |
| Of that, image: `skopeo` pull / hash check / `tar` and APEX unpack | 5.3 / 0.5 / 8.5 s | not timed |
| Cold start (`am start -W` total), Settings / Clock / Calendar / Files / Gallery / WebView shell | 0.49 / 0.64 / 0.52 / 0.46 / 0.39 / 0.58 s | 0.31 / 0.44 / 0.36 / 0.30 / 0.29 / 0.38 s |
| Frames of Settings over 20 swipes: count, 50th / 90th / 99th percentile | 427, 5 / 9 / 19 ms, 1 janky | 439, 5 / 16 / 17 ms, 1 janky |
| Memory of the control group: after boot / 60 s later / peak after the apps run | 0.71 to 0.86 / 0.89 to 0.94 / 1.6 GB | 0.79 to 0.82 / 0.90 / 1.6 GB |
| CPU once settled (60 s window after 60 s) | 0.007 to 0.009 cores | 0.003 to 0.004 cores |
| `dex2oat` of Settings / 16 MiB pushed / `uiautomator dump` / `screencap` | 4.1 s / 0.56 s / 2.1 s / 0.21 s | 2.8 s / 0.55 s / 2.0 s / 0.12 s |

Checked work (`app-work`, the program whose results the software CPU's run compares with the host's) came out right every
time, in every round, and took 0.53 s of integer work, 0.05 s of floating point, 0.06 s of SIMD, 0.17 s of atomics, 0.1 s
of system calls: it is the host's own CPU. The same row for simee's own arm64 CPU on the same runner type is in
[arm64-translator.md](../arm64-translator.md) (different runs, so only the size of the gap is
meant): boot 419 to 1356 s, Settings cold start 5.4 to 22 s, `dex2oat` of Settings 85 to 579 s, frame time 50th percentile
85 to 200 ms. The container is about 35 to 110 times faster to a booted device and 10 to 45 times faster to start an app,
and it has no results to check, since the guest's instructions are the host's.

What it does not do well: the boot is not instant (8 to 12 s), memory is 0.7 to 0.9 GB for an idle phone, and the
image's camera app exits at start (4 of 4 starts; no camera HAL), and the Bluetooth stack aborts in a loop (no
controller; the same 14 `Fatal signal` lines in every run, none of it in apps the user starts).

### Where the boot's 8 to 12 seconds go

`logcat -b all` of a warm boot, with `boot_progress_*` events (`results/*/logcat-warm-1.txt`), on N2, in seconds from
the container's `init`:

| Time | What |
| --- | --- |
| 0.0 | `init`; `zygote` at 0.8 |
| 1.6 to 2.2 | `system_server` starts; package scan 0.4 s (the image's packages are already compiled) |
| 3.8 | `ActivityManager` ready |
| 4.8 | screen enabled; `FallbackHome` drawn (0.23 s) |
| **4.8 to 11.0** | **System UI's main thread is inside one binder call to SurfaceFlinger (`getGpuContextPriority`)**; the window manager waits for the keyguard (`Keyguard drawn timeout`, its 5 s limit) |
| 10 to 11 | SurfaceFlinger says `RenderEngine: Shader cache generated 120 shaders in 9.3 s` and `Boot is finished`; the boot animation stops, the user unlocks, `sys.boot_completed` is set |

Stacks of System UI taken at 3 s, 4 s and 5 s into that wait (`debuggerd -b`) all show `SystemUIApplication.onCreate` in
`SurfaceControl.getGPUContextPriority` in a binder transaction. The call is answered by the render engine's thread, which
is priming SurfaceFlinger's shader cache at its start: 120 shaders compiled by SwiftShader's JIT on the CPU, 7.0 to 7.2 s
on V3 and 9.3 to 9.9 s on N2, unless `service.sf.prime_shader_cache=0` is set. So **a software-rendered Android spends most of its boot compiling
shaders for a GPU that is a CPU**. The next section says what was tried against it.


## 2b. What was tried against the boot, and what came of it

One variant against another, each on two runners, in both orders, 2 to 3 boots (empty data and kept data) per variant.
"Same" is within 0.5 s, the spread between boots of one variant.

**A correction.** The first version of this section said that no property changed the boot. Those rows were wrong for
every property that is not `ro.*`: `-prop` wrote them into init's script in single quotes, which init keeps (`'0'`), so
the image read the default instead of the value (`getprop` showed the quote marks). The property is now written as init
reads a word (`launch::init_quote`), and a boot check asks a booted container for the exact value back, with spaces,
quotes, a backslash, `#`, `$` and a line break (`scripts/ci/container-boot.sh`). The rows below were run again with it:
the first three never depended on a non-`ro` property or on init's script, so they stand.

| Tried | Result |
| --- | --- |
| SwiftShader (default) against `-gpu lavapipe`, N2 and V3, both orders, with the apps run | SwiftShader: boot 3 s faster on N2 (11.5 against 14.5 s) and 1 s on V3 (7.8 against 8.8 s), 0.2 GB less memory, a cold start 0.08 to 0.16 s faster; the same frame medians and 0.2 % against 1.0 to 1.3 % janky frames. **Lavapipe is slower; the default stays** |
| Taking the Bluetooth feature away (`unavailable-feature`), so that the system server starts no Bluetooth service; verified in the log (`No Bluetooth Service`) | Same boot (0.2 s). System UI's stall was not waiting on it. **Dropped** |
| `ro.zygote.disable_gl_preload=true` (a `ro.*` name: init's argument, so it was measured right the first time) | Same |
| `config.disable_bluetooth=true`, run again (N2, both orders with the default; V3's run of it did not boot, see below) | Same: boot 10.7 and 11.1 s against 10.4 and 11.0 s |
| **`service.sf.prime_shader_cache=0`** | **Boot 3.7 s (V3) to 6 s (N2) shorter; the log says `Shader cache generated 0 shaders`.** Below |
| `debug.sf.prime_shader_cache.<group>=0` for each of the eleven groups, run again (V3, one order pair; `getprop` shows them set) | The same as the one property above: 0 shaders in 6 ms, boot 4.4 to 4.7 s against 8.1 to 8.3 s. (N2's run of it did not boot, see below) |
| `debug.renderengine.backend=skiavk`, set at `late-init`, after the image's own `gles` (both runners, run again) | **The boot never finishes** (no `boot_completed` in 400 s; `zygote` and `netd` restart again and again). `skiagl` was not run again, so its first row, which measured nothing, stands as unmeasured |

The variants after a `skiavk` boot on a runner did not start (the bench's next boot found no launcher): the Bluetooth row
has no V3 run and the eleven groups no N2 run. Neither matters for the result below, and neither is claimed.

### `service.sf.prime_shader_cache=0`

SurfaceFlinger reads it when it starts and, at 0, skips priming its render engine's 120 shaders, which SwiftShader's JIT
compiles on one thread (6.9 to 7.0 s on V3, 9.2 to 10.0 s on N2) while System UI waits on SurfaceFlinger. Three dispatches,
Eight runners in both orders (runs [53127144969](https://github.com/auto-mobile-oss/simee/actions/runs/53127144969),
[53130498088](https://github.com/auto-mobile-oss/simee/actions/runs/53130498088) and, at the branch's final head,
[53136599508](https://github.com/auto-mobile-oss/simee/actions/runs/53136599508)), 3 empty-data
and 3 kept-data boots per variant, medians; the launcher is in front at `home`:

| Runner | | Boot to `boot_completed`, empty / kept data | Home screen in front | First boot ever (image unpacked) | Settled memory | Memory peak after the apps |
| --- | --- | --- | --- | --- | --- | --- |
| V3 (5 runners) | default | 8.2 to 8.6 / 7.9 to 8.3 s | 8.0 to 8.9 s | 17.5 to 18.8 s | 951 to 957 MB | 1.66 GB |
| V3 | `prime_shader_cache=0` | 4.4 to 4.9 / 4.3 to 4.8 s | 4.5 to 5.2 s | 13.7 to 15.3 s | 900 to 918 MB | 1.61 GB |
| N2 (3 runners) | default | 11.7 to 11.9 / 11.3 to 11.6 s | 11.4 to 12.4 s | 21.4 to 23.4 s | 950 to 958 MB | 1.66 GB |
| N2 | `prime_shader_cache=0` | 5.6 to 6.0 / 5.4 to 5.6 s | 5.5 to 6.6 s | 16.0 to 17.3 s | 898 to 922 MB | 1.60 to 1.61 GB |

What a user waits for is the boot, and then whatever the first apps cost, because shaders that are not primed compile when
first drawn. The same runs' app script (`scripts/soft-arm-apps.sh`: each app's cold start four times, then scrolls and
swipes, with the checked work) shows no cost of that:

| | Cold start, first round (ms) | Median of 4 rounds | Frames in Settings |
| --- | --- | --- | --- |
| Settings, default / `=0` (V3) | 323 to 338 / 324 to 383 (one 383) | 318 to 336 / 322 to 355 | 0.23 to 0.24 % janky, p50 5 ms, p90 7 to 8 ms, both |
| Settings, default / `=0` (N2) | 465 to 500 / 462 to 515 | 465 to 497 / 467 to 499 | 0.24, 0.47 and 0.49 % against 0.23, 0.24 and 0.48 % janky, p50 5 ms, p90 8 to 17 ms both |
| the other five apps, (either runner) | within 10 % of each other, in both directions, run to run | | |

All checked work was correct with it. The settled CPU did not change (0.003 to 0.004 cores on V3, 0.008 to 0.011 on N2). The
camera app still exits at start with or without it. So the total a user waits falls by 3.7 to 4.2 s on V3 and 5.7 to 6.1 s on
N2 per boot, and by the same on the first boot ever, and none of the measured starts, frames or memory got worse (memory is
35 to 45 MB lower). Limits: these are the image's own apps at 720x1280 on two kinds of shared runner; an app that uses
blur, shadows or rounded clipping may pay for a shader at its first draw, and none of the apps here does; the first frame
of such an app was not timed separately from its cold start.

**Proposed, not shipped here** (it changes what every container boot does, so it is the owner's call): `Spec::setprops`
with `service.sf.prime_shader_cache=0` by default, with `-prop service.sf.prime_shader_cache=1` to get the old
behavior back. It is one entry in `apps/emu/src/container.rs`'s `setprops`, and a boot check that the log says 0 shaders.
[#6542](https://github.com/auto-mobile-oss/simee/issues/6542) carries it.

### What shipped from the boot work

The image's layer is now gunzipped by the helper with zlib-rs (`simee-container-helper gunzip`, piped into `tar`) in place
of `tar --gzip`'s `gzip(1)`. On N2, both orders, two runners, four runs each (`SIMEE_IMAGE_TIMING=1`):

| | `tar --gzip` | helper's `gunzip` into `tar` |
| --- | --- | --- |
| Unpack (tar, then the APEX packages), seconds | 8.55, 8.38, 8.41, 8.36 | 4.16, 3.98, 4.10, 4.05 |

4.3 s off a first boot on a host that has never had the image (about 25 s before), and nothing off any later one. The
download (4.4 to 6.0 s at 130 MB/s here) and the hash check (0.5 s) are untouched.

## 3. Which backend is chosen, and what the user is told

`select.rs` orders KVM, container, software mode (`tcg` there), and every row of the order is a unit test over fake
hosts, including an aarch64 host with binder and no KVM (container) and one without binder (software mode, the probe's
reason in the answer). `emu` calls it only for an explicit `-backend container`: **nothing picks the container for a
user who didn't ask** (an AVD's own system image is not what the container runs, so a silent swap is not made; the owner
decision of 2026-11-27 stays open on that). What changed in this work is what a user is told: a boot of a virtual
machine on a host without usable KVM prints one line on stderr (`select::advice`), worded from what would run the guest: on x86-64 simee's own CPU where it is usable; on arm64 Linux the guest runs on KVM alone unless `EMU_ARM_CPU=interpreter` picks simee's own CPU, so without it the line says the virtual machine can't boot. When `/dev/kvm` exists and this user can't open it, its fix (the group to join) comes first, as KVM is then one step away. On a host with binder it names the
two commands that create and boot the container; on one without it names the first failing requirement with its fix
(for Ubuntu kernels, the `linux-modules-extra-<release>` package and the `modprobe` line) and how many more
`-backend container -accel-check` would list. Nothing is printed on KVM hosts or when the guest is not the host's
architecture (a container cannot run it).

## 4. What the container lacks against the emulator, on arm64

Stated as of this tree; each row is what `docs/android.md` says and what the boot check in `container-launch.yml` runs.

| Area | Emulator (KVM or software CPU) | Container |
| --- | --- | --- |
| System image | Any SDK image (API levels, `default`, `google_apis`, Play) | One: simee's pinned Redroid 15 (API 35, AOSP, no Google apps); the AVD's own image is not used. No Play Store, no Play images, no other API level |
| Kernel | The image's own Android kernel | The host's kernel (7.0 azure here); Android sees the host's processors and memory unless `-cores`/`-memory` limit them |
| Camera | Emulated and virtual-scene cameras | None: the camera app of the image exits at start (`FATAL EXCEPTION`, measured below) |
| Modem, sensors, audio, location | Emulated | simee's own HALs: radio (calls and SMS, no mobile data), sensors (virtual machine's list), audio and a mock location provider. Not the emulator's full set: no fingerprint reader, battery, thermal or Bluetooth (the Bluetooth stack aborts and restarts repeatedly, harmless noise) |
| Snapshots | Quick-boot and named snapshots | None. `avd snapshot` says so. A boot is cheap instead (below) |
| Graphics | gfxstream on a host GPU, or software | Software only (SwiftShader, or lavapipe with `-gpu lavapipe`); `-gpu host` says it is not there |
| Network shaping, app firewall, data usage | Yes | Android's per-app firewall and data usage do nothing (BPF programs never run); the shared NAT and the console's `network` work |
| Other | | Needs binder, user namespaces, systemd and cgroup v2; first use downloads the pinned image (about 700 MB) |

## 5. Isolation, stated neutrally

A virtual machine runs the guest's kernel behind the hypervisor's boundary: a guest kernel bug stays in the guest, and
the host's attack surface is the hypervisor and its devices. A container runs Android's processes on the host's kernel,
so the boundary is the kernel's own: every system call of every Android process, including apps the user installs,
reaches the host kernel. The intended property is that this stays unprivileged and unable to reach the host's files,
and it is built from the kernel's user namespace (container root maps to a subordinate id, never to the user or to
root), a mount namespace with an overlay as the only root, a private network namespace with adb published on loopback
only, and a control group with the memory and processor limits of `-memory` and `-cores`. A helper answers the few
calls Android's init makes that need privilege (mounting `/proc`, loop devices for APEXes, priorities) and is not a
security boundary itself (`docs/android.md`). Use the container for code the user trusts as much as any program run
under their account with a user namespace; use a virtual machine where a stronger boundary is wanted.

## 6. What is left, ranked

| # | Item | Expected gain | Why it is not done |
| --- | --- | --- | --- |
| 1 ([#6542](https://github.com/auto-mobile-oss/simee/issues/6542)) | Make `service.sf.prime_shader_cache=0` the container's default (section 2b: boot 3.7 to 6 s shorter, starts and frames unchanged in the apps measured) | About half the boot, 8 to 12 s down to 4 to 6 s | Proposed, not done: it changes every boot, so the owner decides; an app that first draws a heavy shader may pay for it, and none of those measured does |
| 2 ([#6544](https://github.com/auto-mobile-oss/simee/issues/6544)) | Overlap the download with the unpack (stream the layer into the helper as `skopeo` writes it) | About 4 s of the 20 s first boot on a fresh host | A once-per-host cost; `skopeo` writes the blob before it can be read |
| 3 | A host GPU for the container (`-gpu host`) on hosts that have a render node (the image has Mesa's Vulkan drivers for it) | Frames and the 10 s of shader JIT, where a GPU exists; not on hosted runners | No runner of this campaign has a GPU |
| 4 | More of the emulator's hardware in the container (camera: the image's camera app exits at start; fingerprint, battery) | Correct results, not speed | Out of this lane |
| 5 ([#6543](https://github.com/auto-mobile-oss/simee/issues/6543)) | A second host kind: a real Graviton, Ampere or Raspberry Pi 5 (4 KiB kernel) measured the same way | Says whether the N2 and V3 numbers hold where users run it | No such host in CI here |

What would not help, measured: lavapipe, Bluetooth removal (either way), `ro.zygote.disable_gl_preload` and `debug.renderengine.backend=skiavk` (which stops the boot). The shader property in section 2b is the one that did.

## Reproducing

`.github/workflows/container-bench.yml` (a dispatch; while the workflow was not on `main` it ran from a push to the branch
that carried its plan) runs `scripts/container-bench.sh` on each runner it names: `order` is the variants, one after
another (`new`, or `base` for the commit in `base`; `:` adds arguments to `emu`, commas for spaces; `@` sets environment
variables). The artifacts hold `bench.txt`, the apps run's `apps.txt`, each boot's launcher log, the boot's logcat and, with
`STACKS=<process>`, that process's stacks. Hosted runners are shared: compare variants on one runner, in both orders.
