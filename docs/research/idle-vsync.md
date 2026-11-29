# Idle vsync on Android guests (#198)

Whether an idle API 36 guest gets cheaper with a second, low-rate display mode plus
SurfaceFlinger's idle timer, or with SurfaceFlinger honouring the composer's present fences. A
measured spike on Apple silicon (Hypervisor.framework), 2026-11-29. Summary: **no**. The image's
composer offers one display mode, emu has no way to set the properties at boot, and an idle
HVF guest's vsync costs about 0.01 of a host core, below this host's noise.

## Where vsync comes from

emu delivers no vsync. The guest's composer (`android.hardware.graphics.composer3-service.ranchu`
on `vendor.img`) runs its own `_vsync_thread` at `ro.boot.qemu.vsync` Hz. emu sets that once at
boot from `hw.lcd.vsync` (`apps/emu/src/instance.rs`, `androidboot.qemu.vsync`). The vendor
`build.prop` sets `debug.sf.vsync_reactor_ignore_present_fences=true`.

## Does the guest honour a second mode or the idle timer?

No second mode, from both the image and the running guest:

- The composer's strings (read from `vendor.img`; no erofs tools on the host, so
  `scripts/inspect-image.py` couldn't unpack it) show two ways it finds displays:
  `findGoldfishDisplays`, which counts configs through gfxstream's `ANDROID_EMU_hwc_multi_configs`,
  and `findDrmDisplays` (`ro.vendor.hwcomposer.display_finder_mode`), which reads the virtio-gpu
  connector and its EDID. Every config gets its refresh rate from one property,
  `ro.boot.qemu.vsync` (`getVsyncHzFromProperty`). Nothing gives a mode its own rate. emu's
  virtio-gpu answers `GET_DISPLAY_INFO` with a size and has no EDID, so it gives the DRM path
  nothing more.
- On the device: `dumpsys display` lists one mode (`supportedModes [{id=1, 720x1280,
  fps=60.000004}]`, `supportedRefreshRates [60.000004]`), and `dumpsys SurfaceFlinger
  --scheduler` lists one display mode. `idleTimer=` is empty by default.
- With `ro.surface_flinger.set_idle_timer_ms=500` set (as root, before a SurfaceFlinger restart),
  the idle timer runs (`interval=500.000 ms, controller=Platform`). But with one mode there is
  nothing to switch to: the active mode stays 60 Hz and the idle host CPU didn't change (table
  below).

A low-rate second mode would need changes on both sides: a composer that gives each config its
own rate, or emu reporting a multi-mode EDID that the composer's DRM path then uses. The image
does neither.

## Can emu set the properties?

Not on an unmodified API 36 image:

- `-prop NAME=VALUE` (stock's flag, added here: emu used to accept and ignore it) hands the value
  to the guest's `qemu-props`, as stock does. qemu-props on API 36 sets most names as
  `vendor.NAME`, and init refuses even that: `Unable to set property
  'vendor.ro.surface_flinger.set_idle_timer_ms' from uid:0 gid:0 pid:235: SELinux permission
  check failed` (the same for `vendor.debug.sf.vsync_reactor_ignore_present_fences`).
- Bootconfig gives `ro.boot.*`. `init.ranchu.rc` copies only a fixed list of those into real
  properties (`debug.sf.nobootanimation`, `debug.hwui.renderer`, `debug.renderengine.backend`,
  ...). Neither SurfaceFlinger property is on it.
- What works is `adb root`, `setprop` and a framework restart (`stop; start`). That needs a
  rootable image (google_apis; Play Store images aren't), and it costs a framework restart after
  every boot. Restarting SurfaceFlinger alone isn't enough: it starts the boot animation again,
  and nothing stops it (449 frames in 10 s on an otherwise static screen), so these runs set
  `debug.sf.nobootanimation=1` and restart the whole framework.

## Measurements

Host: 16-CPU Apple silicon Mac shared with other lanes. Up to 4 other devices were booted, and
the 1-minute load swung from 5 to 230 during the runs. **That load makes these numbers
unpublishable** under `docs/research/bench-protocol.md`: they are not in `docs/benchmarks.md`.
They are good enough for the decision, because every arm sits in the same narrow band.

AVD: API 36 google_apis arm64, 720x1280 at 320 dpi, 4 vCPUs, 2 GB, `-no-window -no-audio`,
release emu at origin/main 89a571ac with this branch's `-prop`. One emu process. Each round:
set the properties, restart the framework, wait for the launcher's focus, 120 s settle, then host
CPU of the emu process (`ps -o time` over 60 s). The screen was static in every window: 1 frame
in 60 s (SurfaceFlinger `--timestats`). Arms in alternating order: A, C, A, C, A, C, then B (the
idle timer is `ro.`, so it stays set once set).

| Arm | Host CPU, idle (cores) | Median | Load at each round |
| --- | --- | --- | --- |
| A: image default (fences ignored, no idle timer), clean boot | 0.054 | | 141 |
| A: image default, after a restart | 0.053, 0.053, 0.040 | 0.053 | 18, 28, 5 |
| C: `debug.sf.vsync_reactor_ignore_present_fences=false` | 0.049, 0.044, 0.042 | 0.044 | 78, 7, 5 |
| B: `ro.surface_flinger.set_idle_timer_ms=500` | 0.043, 0.066, 0.053 | 0.053 | 7, 43, 12 |

The largest gap between medians is 0.009 cores, and that is inside the spread of the
default's own rounds (0.040 to 0.054). The two rounds taken at load 5 were 0.040 (A) and 0.042 (C).
`hwVsyncState` stayed `Enabled` in every arm, and SurfaceFlinger's VsyncReactor reported `No Last
HW vsync`.

Guest side, idle and with the image's settings: over 30 s, SurfaceFlinger used 0.11 s of CPU and
the composer 0.15 s (`/proc/<pid>/stat`). Together that is about 0.009 of a guest core. The cost
#83's trace found (2.4 s of 13.5 s on vsync) was in software mode, where guest CPU is emulated
and each composer callback costs far more. Under the hypervisor it is too small to matter.

vCPU exit counts (`emu -verbose`) are printed only at boot completion and at shutdown, so they
can't be split by arm within one process. A fresh process per arm would have needed a boot-slot
wait each time, and slots took 15 to 40 minutes on this host. The run's average from boot
completion to shutdown was 1173 exits/s. It mixes five framework restarts, twelve jank runs and
180 taps, so it isn't an idle rate.

Interaction, from the same process (with the idle timer set, since it couldn't be unset):

| | Default fences (ignored) | Fences honoured (C) |
| --- | --- | --- |
| Tap to first changed frame, median of 30 taps (3 rounds) | 31.6, 31.5, 30.1 ms | 30.9, 30.8, 36.9 ms |
| Kernel event to SurfaceFlinger present, median | 26.5, 26.3, 25.6 ms | 26.6, 26.4, 33.2 ms |
| `scripts/android-jank.sh` at load under 10 | 0.00, 0.00, 0.13 % janky, p90 5 ms | not taken at that load |
| `scripts/android-jank.sh` at load 25 to 72 | 34, 20, 71 % (load 41 to 57) | 1.5, 54, 63 % (load 26 to 230) |

Tap to frame is the same in both arms, except one round of C taken while the load rose. Jank
followed the host's load, not the arm: 0 % janky at load 9, and over 50 % above load 40 in
either arm.

Probe: `crates/sim-api/examples/input_latency.rs` through a private `simee serve`, pointer
location overlay on, taps at (360, 700) on the launcher. `scripts/bench/input-latency.sh` itself
wasn't used because it creates and boots its own AVD.

## Recommendation

Don't pursue the guest-side route on stock images:

1. The image has one display mode, so the idle timer has nothing to drop to. A second mode needs a
   different composer, or a multi-mode EDID that emu would have to add to virtio-gpu and that the
   composer would then have to read. Neither exists in the image.
2. emu can't set the properties at boot (qemu-props and SELinux). Doing it over `adb root` costs a
   framework restart per boot and doesn't work on Play Store images.
3. On HVF, an idle guest's vsync costs about 0.01 of a host core: about 2 % of the 0.04 to 0.05
   cores an idle emu device uses, which is in this host's noise. Even removing it entirely wouldn't
   change farm density.

What remains is `hw.lcd.vsync=30` in software mode, where vsync costs much more:
`docs/benchmarks.md` measured -0.12 cores, and it is already an opt-in through
`-profile software-lite`. Under the hypervisor, an idle device's time goes elsewhere (#83: system_server, the sensors
HAL). Close #198 for HVF, or retarget it to software mode.

Reproduce: boot an API 36 google_apis AVD with `emu -verbose`, then `adb root`, `setprop
debug.sf.nobootanimation 1`, set the property, `adb shell stop; adb shell start`, wait for the
launcher, settle 120 s, then sample `ps -o time= -p <emu pid>` 60 s apart. Raw results:
`results.tsv`, `jank.txt`, `lat.txt` and `sample-idle.txt` in the lane's state directory.
