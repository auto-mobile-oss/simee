# Playground on x86_64 Linux without KVM (#4841 experiment)

All numbers come from one shared cloud VM, not a quiet host, and are not publishable under `docs/research/bench-protocol.md`; `docs/benchmarks.md` and the README are unchanged. Raw files are in `results/`, scripts in `scripts/`.

## Machine

| | |
|---|---|
| CPU | Intel Xeon @ 2.40 GHz, 4 vCPUs (cloud VM) |
| Memory | 8035 MiB total |
| Kernel | Linux 6.1.189 |
| Disk | 50 GB root, 22 GB free when this was written |
| `emu -accel-check` | `/dev/kvm doesn't exist`, so the guest runs on simee's own x86-64 CPU |
| Emu log line | `emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board` |
| Image | API 36 `default` x86_64, 4 vCPUs, 2048 MB, display profile `software-lite` (540x960 at 240 dpi, 30 Hz; the default for a headless boot here) |

Host CPU steal is recorded per run (`host_jiffies.steal` in each `*.boot.json`, `steal_cores` in `*.app.json`): 2 to 7 jiffies during a boot of about 45,000, and 0 cores while idle. No run was discarded; an interrupted optimized run 3 (a system update paused the session) was repeated from its start, and the files of the first attempt were overwritten.

## Repeat it

```bash
. docs/research/playground-linux-nokvm/scripts/env.sh        # paths: SDK, AVD home, JDK (see "Findings", 1)
cargo build --release -p simee -p simee-emu                 # release, no debug info
docs/research/playground-linux-nokvm/scripts/make_ready_device.sh ready   # the optimized arm's device; see its header
# baseline and optimized, interleaved, order swapped each round:
docs/research/playground-linux-nokvm/scripts/interleave.sh 3
python3 -I docs/research/playground-linux-nokvm/scripts/compare.py docs/research/playground-linux-nokvm/results baseline optimized --md
# boot options matrix:  scripts/boot_matrix.sh <avd> 2 default full=-profile_full nobootanim=-no-boot-anim cores2=-cores_2 ...
# screen tour:          scripts/tour.py results/tour-N.json tap:Swipe tap:Media ...
```

The baseline arm is `emu -create-avd` (a copy of the image's golden user data, so no first boot), the debug Playground APK from `bazel build --config=android //ondevice/android/playground/app`, launch, and onboarding as a guest. The optimized arm is `make_ready_device.sh`'s device (see below) cloned with `emu -clone-avd`, started with `-no-boot-anim`. The APK build itself is not reproduced in the scripts; the non-debuggable variant is `scripts/playground-non-debuggable.patch` (`debuggable = False` in the app's `BUILD.bazel`).

## Baseline against optimized

Median (min to max) of 3 interleaved runs each. `results/compare.md` is the generated table.

| Measure | Baseline | Optimized |
|---|---|---|
| Boot to `sys.boot_completed` (s) | 98.3 (94.7 to 99.0) | 92.6 (91.6 to 94.9) |
| Boot to launcher in front (s) | 111.6 (111.2 to 112.6) | 107.6 (104.8 to 107.7) |
| emu start to the app's first screen usable (s) | 152.2 (151.6 to 154.5) | 138.5 (135.3 to 138.8) |
| App cold start, median of 3 (s) | 15.47 (15.41 to 15.84) | 5.61 (5.52 to 5.71) |
| App warm start, median of 3 (s) | 5.24 (5.21 to 5.47) | 1.42 (1.29 to 1.55) |
| List scroll, frame p50 (ms) | 750 (550 to 900) | 81 (77 to 85) |
| List scroll, frame p90 (ms) | 950 (850 to 1200) | 117 (113 to 121) |
| List scroll, janky frames (%) | 100 (90.6 to 100) | 38.1 (32.6 to 43.5) |
| Frames drawn in 12 swipes | 23 (20 to 32) | 183.5 (177 to 190) |
| Screen changes, frame p50 / p90 (ms) | 750 / 3450 | 400 / 800 |
| Screen changes, janky frames (%) | 91.7 (83.7 to 91.7) | 98.3 (96.7 to 100) |
| `observe` (ms) | 2819 (2655 to 2853) | 1944 (1864 to 1945) |
| `screenshot` (ms) | 23 | 21 |
| `tap` (ms) | 29 | 28 |
| `explore`, 10 interactions (s) | 148.1 (143.3 to 174.7) | 87.4 (83.1 to 88.3) |
| Host CPU, idle, app in front (emu cores) | 0.21 | 0.23 (0.22 to 0.28) |
| Host CPU, scrolling | 2.06 | 2.95 |
| Host CPU, screen changes | 2.21 | 1.19 |
| Host CPU, exploring | 2.28 | 2.06 |
| emu RSS at the end (MiB) | 3263 | 3247 |
| Guest RAM resident (MiB, console `memory`) | 2030 | 2044 |
| App PSS (MiB, `mem_meminfo`) | 146.3 | 121.6 |

Reading it:

- The boot gain is about 6 s (`-no-boot-anim`); the rest of the boot is the guest's own work on the translator.
- The app gains come from the app's build and compile state, not from the emulator. A debuggable package runs in a slow ART mode and is refused ahead-of-time compilation; the non-debuggable build compiled with `cmd package compile -m speed -f` starts in 5.6 s instead of 15.5 s.
- Four one-factor experiments on one device (`results/exp-*.json`, one run each, so indicative only): debuggable as installed 10.2 s cold and 100% janky; debuggable after `verify` 10.9 s and 100% janky; non-debuggable `verify` 4.7 s and 85% janky; non-debuggable `speed` 5.7 s cold, 1.8 s warm and 44% janky. Debuggable is the larger factor; `speed` mostly helps scrolling.
- Scrolling got more host CPU (2.95 against 2.06 cores) because it draws 8 times as many frames; it is the guest doing more, not waste.
- Screen changes remain 98% janky in both arms; at the 30 Hz profile every frame over 33 ms counts, and the soft CPU runs frames at 400 ms. Not improved.
- Idle host CPU 0.21 to 0.23 cores, in both arms. Memory did not change: the guest touches its 2 GB either way.

### Boot options (2 boots each, `results/boot-*`)

| Option | Boot to `boot_completed` (s) | To launcher (s) | emu RSS (MiB) |
|---|---|---|---|
| default | 105.4, 101.0 | 121.9, 116.4 | 2719, 2700 |
| `-no-boot-anim` | 96.2, 97.2 | 110.1, 114.4 | 2681, 2700 |
| `-profile full` | 98.7, 100.4 | 117.2, 118.9 | 2696, 2749 |
| `-memory 1536` | 101.0, 100.4 | 114.7, 116.7 | 2493, 2504 |
| `-memory 3072` | 101.2, 101.3 | 115.5, 115.9 | 2796, 2823 |
| `-cores 3` | 101.6, 107.9 | 119.6, 124.6 | 2677, 2677 |
| `-cores 2` | 112.2, 114.4 | 140.2, 137.8 | 2637, 2650 |

With two rounds these are single-digit-percent differences inside the noise, except 2 cores (about 10% slower) and no boot animation (about 5 s faster). Only `-no-boot-anim` went into the optimized arm. Screen size, density, refresh rate, the profile-guided `emu` build, renderer threads and fewer guest packages were not tried.

## Screens reached (simee tour, `results/tour-*.json`, `screens/`)

Home (Discover list); Swipe (swipeable cards); Media; Text (input); IC Trace; Chat; Tap; Demos; Open List (scrolled); UX Exploration Flow (continued, back); Startup demo; the Demos list scrolled to accessibility and compose-link demos. Screenshots: `screens/` (home, list, demos, settings, slides, uxflow, tour-chat, onboarding). Per call: a `tap` by selector takes 0.5 to 0.9 s; the screen shows its new texts 1.4 to 8.3 s later (list 8.3 s, Tap screen 5.4 s); `back` 40 ms; `swipe` 0.8 to 1.0 s; `screenshot` 16 to 44 ms.

`explore` (10 interactions) covered 9 of 25 found controls (36%) in 175 s on the baseline and 87 s optimized.

## What failed or gave a wrong answer

- Tour 2: `tap:Slides` and `tap:Settings` returned rc 1 and the screen stayed on Demos. The tour's text for those taps likely did not match the bottom bar's label on that screen; this was not investigated further, so there are screenshots named slides and settings that show the previous screen unless taken in tour 3. **Check `screens/slides.png` and `screens/settings.png` before trusting them.**
- `plan_run` of `playground-discover-nohw.yaml`, text input by `type` into the Text screen's fields, and the `frames` call outside the monitor window were not recorded in `results/` by this pass. They are **not measured** in this report.
- `observe` takes 1.9 to 2.8 s on this path (a guest `uiautomator`-class dump on a slow CPU), against 20 to 30 ms for `tap` and `screenshot`. It dominates the time of an agent loop.
- Finding 1: simee's native UI reader needs a JDK with `javac`, build-tools and a platform on the host (`env.sh` sets `JAVA_HOME`); without them `observe` falls to a slower or failing path. This was seen during setup and is not in the log of the final runs.

## Save and restore of a running device

Question: could a device on simee's own CPU be saved and restored instead of booted?

Read from the code (not run):

- **Nothing exists.** The console answers `avd snapshot` as stock does without support (`save` and `load` are `KO`), `-snapshot` is unsupported, and every boot is a full boot (`docs/android.md`; `#173` is the open issue for VM snapshots). No vCPU or device state writer was found in the soft x86 path.
- **vCPU:** `CpuState` (`crates/emu-x86cpu/src/state.rs`) is `Clone` only; it has the general registers, `rip`, `rflags`, a 512-byte FXSAVE image (CPUID reports no XSAVE or AVX), segments, descriptor tables, control and debug registers, MSRs including `tsc_offset`, interrupt-blocking flags and an activity state. It would need a field-by-field byte writer (the code generator addresses it by offset).
- **Local APIC and timer:** `emu-lapic`'s `Lapic` is `Copy` and documents its public fields as being for save and restore; the timer's start is relative to the host counter and must be rebased.
- **Pending interrupts** in the cross-thread mailbox must be drained or saved; the decode cache, TLBs, code cache, translated blocks and per-vCPU runtime are derived and can be dropped.
- **Starting:** each vCPU object can run once and only the boot CPU takes a given state, so a restore needs a new entry point (a `Machine` built from saved `CpuState` and `Lapic`). `Gate::hold` in `crates/emu-vmm/src/clock.rs` parks every vCPU and is the pause a save needs. Guest time restores by setting the TSC offset to the saved guest TSC minus the new counter.
- **RAM:** anonymous private memory (not a file mapping), one or two regions around the PCI hole, 2048 MB by default, plus a second region for the goldfish address space. The GPU blob window belongs to the renderer and is not RAM.
- **Not audited by me:** each virtio device's queue and register state, the goldfish pipes, the userspace network stack's connections, and the renderer (gfxstream holds guest-created GL and Vulkan objects; I know of no way to save it, so restore would have to restart the renderer and have the guest redraw). The subagent that inventoried these was cut off before that part; treat the device list as **assumed work, not measured**.

One probe (this VM, `results/` has no file for it; run once, not repeated): writing 2 GiB of half zero, half random data took 5.5 s with `fsync`, and reading it back into an anonymous mapping took 4.7 s after `posix_fadvise(DONTNEED)`, which is a hint and may have left some pages cached, so 4.7 s may be too fast. The guest's resident RAM is about 2030 MiB at the end of a run; the file would be about that size (less with zero-run compaction, which `emu-sparse` already has). Against a 92 s boot the read-back is at best 20 times shorter; it also leaves the vCPU, device and renderer restore unsolved. A copy-on-write file mapping of the saved RAM (`GuestRam::map_shared` exists) could start the guest before reading everything; that is argued, not tested.

Proved: only that the pieces above exist or do not, by reading. Assumed: that device state is small next to RAM, that the renderer can be restarted, and the read-back time.

## Three changes to simee that would help most

1. **A "ready device" step in the product.** `make_ready_device.sh` does it by hand: non-debuggable build, `compile -m speed`, onboarding done, animations off, guest powered off cleanly, then `-clone-avd`. Measured here: app cold start 15.5 s to 5.6 s, warm 5.2 s to 1.4 s, list scroll p50 750 ms to 81 ms, first screen usable 152 s to 138 s (the animation setting and compile state are one change in this arm, so the split between them is not measured).
2. **A faster `observe` on this path.** 1.9 to 2.8 s a call against 20 to 30 ms for a tap makes every agent step wait. Measured as the per-call time above; a gain is argued, not measured, because I did not profile where the guest spends it.
3. **VM snapshots on the soft x86 path** (#173): the only way to cut the 92 s boot; best case by this probe is a few seconds of reading plus the unsolved device and renderer restore.

The translator's own speed (`crates/emu-x86*`) was not touched. What this data says about it: screen changes stay 98% janky and boot is about 92 s with the guest at 2.9 cores busy, so the CPU, not the host's idle time, is the limit.
