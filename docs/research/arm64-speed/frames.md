# Frames on simee's own arm64 CPU (translated), without KVM

What one frame of Settings costs on an arm64 Linux host with no KVM and no GPU (`EMU_ARM_CPU=interpreter`,
`EMU_ARM_TRANSLATE=1`, native user code off, API 36 `default`, 720x1280, four vCPUs on a hosted `ubuntu-24.04-arm` runner),
where the time goes, and what changed it. Lane "frames" of the arm64 speed campaign; lavapipe itself and a host GPU are other
lanes ([#4700](https://github.com/auto-mobile-oss/simee/issues/4700), [#4032](https://github.com/auto-mobile-oss/simee/issues/4032)).

**Shared hosted runners: none of these numbers is publishable** (`docs/benchmarks.md` has none of them). Runners differ by up to
1.7 times, so a comparison is only ever between boots of one job (one runner, several boots one after another, in both orders
where a table says so). The same change read 44 ms a frame on one runner and 25 ms on another.

## How it is measured

`scripts/soft-arm-frames.sh`, run after `boot completed` by `scripts/soft-arm-android.sh` when `SOFT_ARM_FRAMES=1`, which
`soft-arm-boot.yml`'s `frames` input sets. Settings is scrolled by twelve swipes of 2.5 s each; `dumpsys gfxinfo
com.android.settings framestats` gives the raw timestamps of the last 120 frames, which `scripts/soft-arm-frames.py` cuts into
stages. The histogram of `dumpsys gfxinfo` that earlier runs quoted ("50th percentile 150 ms") is a **bucket of latency**, 150 to
under 200 ms, and says nothing of the rate. Here:

- `completed-interval` is the time between two frames finishing while the finger moves: the rate a user sees (`fps-scrolling`
  is its inverse over the moving part; `fps-over-window` also counts the gaps between swipes and is not used).
- `total` is `IntendedVsync` to `FrameCompleted`: latency, and it includes waiting for the previous frame.
- the stages: `vsync-delay` (waiting for the vsync), `input-animation`, `layout`, `record` (the UI thread's own work),
  `wait-render-thread` (waiting for the RenderThread to finish the frame before), `sync`, `issue-draw` (the RenderThread's
  Skia and the guest driver), `swap`.
- per thread CPU seconds in the guest (`/proc/*/task/*/stat` before and after) and in emu (its vCPU, renderer and lavapipe
  threads), the host's `perf` over the same window, the RenderThread's own profile by the guest's `simpleperf` (cpu-clock, by
  symbol), and `screencap` against simee's own screenshot.
- `emu -verbose` prints how many graphics submissions the guest made every 30 s, and how many were pings.

To reproduce: `gh workflow run soft-arm-boot.yml -f frames=1 -f boots='[{"name":"x","native":"0","cores":"4","trims":"default","order":"1@FRAMES_VARIANTS=asis 1@FRAMES_VARIANTS=asis,CORES=2"}]'`.
An order entry of the workflow's `boots` may end in `@` and knobs (`1@CORES=2,FRAMES_VARIANTS=asis`), so that one job boots
several configurations one after another on one runner.

## One frame, taken apart

Run [53097981736](https://github.com/auto-mobile-oss/simee/actions/runs/53097981736), job `a-default` (a fast runner; the frame
was 71 ms and 27 ms apart from the next; a slower runner's is 105 to 117 ms and 42 to 45). The image's own HWUI renderer is
`skiavk`: HWUI draws with Skia on the guest's Vulkan, through gfxstream's address space ring.

| Stage (median, ms) | | Work or waiting |
|---|---|---|
| vsync delay | 16.7 | waiting (the UI thread starts a frame at a vsync, and the frames before it are not done) |
| input, animation, layout, record (UI thread) | about 5 | work |
| wait for the RenderThread | 19 | waiting, but for work: the RenderThread is still on the frame before |
| sync | 1 | work |
| issue draw (RenderThread) | 24 | work in the guest: see below |
| swap | 2 | work |
| **total** | **71** | frames finish 27 ms apart (35 a second) while the finger moves |

The pipeline is bound by the RenderThread: 24 ms of its own work a frame, and the frame before it is what the UI thread waits for.

**The RenderThread's time by symbol** (guest `simpleperf`, cpu-clock, 40 s of scrolling, run 53100112714's first boot; the
profiled boot ran slower than an unprofiled one, so read only the shares):

| Share of its CPU time | Where |
|---|---|
| 14.7 % | `ring_buffer_available_read` in `vulkan.ranchu.so`: the guest driver looking at the ring for the host's answer |
| 6.5 % | `writel` in `virtio_mmio`: the doorbell of a ping |
| 4.2 % | `__kernel_clock_gettime` (the vDSO), the wait's time check |
| 3.2 % | `__secure_computing`: the system call a ping is |
| 7.8 % | `VertexFiller::fillVertexData` (Skia text) |
| 3.4 % | `RenderNodeDrawable::drawContent` |
| 2.7 + 1.4 + 0.6 + 0.5 % | scudo's allocator |
| the rest | HWUI and Skia code, each symbol under 2 % |

So about 29 % of the RenderThread's time is the transport (waiting for the renderer, and pinging it), and the rest is the
guest running HWUI and Skia, which is the CPU lanes' work.

**How many pings.** Run 53116023139, `emu -verbose`: 8,500 to 12,800 graphics submissions in each 30 s of scrolling, 97 % of
them pings: about 12 pings a frame. At what the doorbell and the system call cost (9.7 % of the RenderThread's 24 ms, about 2.3
ms), that is 0.2 ms a ping, **2 to 3 % of a frame**. Making the renderer's render thread spin longer before it parks (it
spins for 8 slices of 6 µs, `kMaxUnavailableReads`, in the fork's `ring_stream.cpp`) could save part of that and part of the
wake latency; at most a few percent, so not tried (a change to the fork needs a renderer build for each trial).

**The host is not short of CPU.** In the same window the host was 54 % idle (`perf`'s `swapper`). Host CPU seconds in that
window (4 processors, 148 CPU seconds):

| | vCPU threads (4) | llvmpipe-0 to 3 | the renderer's other threads |
|---|---|---|---|
| `skiavk` (the image's own) | 63 s | 4.5 s | 1.6 s |
| `skiagl` (ANGLE's GL on Vulkan, lavapipe) | 54 s | 17.6 s | 1.4 s |

lavapipe is about 7 % of what emu burns on `skiavk` and is not on a frame's critical path as far as the stages show, so no
draw of it is written down here (its format, blend and stencil are another lane's question: a GL-path app makes it four times
as busy). The largest symbol of the host's profile is the translator's block lookup (`Translator::find`, 14 % of all host
CPU in run 53100112714), the CPU lane's.

## What was tried

One job each, runners not comparable between rows of different jobs.

| Change | Result | Kept? |
|---|---|---|
| HWUI `skiagl` instead of the image's `skiavk` (run 53097981736, one job) | 45 ms a frame against 27, swap 22 ms against 2 (GL waits on fences), lavapipe 4 times as busy | no: the image's default is right |
| `wm size 540x960` at 240 dpi (same job) | 30 ms against 27: no gain. The frame is the guest's per-draw CPU work, not pixels | no |
| blur off (`disable_window_blurs`, same job) | 28 against 27: none (a list has no blur) | no |
| animation scales 0 by `settings` (same job) | 20 ms against 27, latency 46 against 71 | as the `animations` trim, below |
| 2 vCPUs against 4 (run 53100112714, animations off) | 46 and 49 ms against 31 and 29: a third slower | no: more vCPUs than 4 have no processors |
| `LP_NUM_THREADS=2` against the default 4 (same run) | 31 and 31 ms against 31 and 29 | no: lavapipe is not the wait |
| the 100 ms wake of every ring off (a local switch, `EMU_ARM_REWAKE_MS=0`), against on (run 53094432097, two jobs, so not paired) | 8.2 against 7.8 frames a second, inside the runners' difference | not shipped; see below |
| `-vsync-rate 30`, animations off (run 53100112714) | frames keep coming at 30 a second (32 ms apart against 29 to 31) and **latency falls from 70 to 42 and 46 ms**: the RenderThread is not waited for (1 ms against 15) | a choice of the AVD, not changed |

The first run of this lane (53094432097) reset HWUI's renderer to blank before every variant, which is not the image's
`skiavk`; its frame numbers (180 ms) are that mistake, and its only use is the rewake pair.

### The ring wake of #6364

Does any frame wait on it? No: with the wake on, every frame stage reads as with it off, and the host's profile has the
renderer's `RingStream::readRaw` at 0.2 % of all CPU. The pinned renderer release (`simee-2026.12.31.1`, 2026-12-30) is later
than the fork's re-check after `NEED_NOTIFY` (`44d82925`, 2026-12-16, in `readRaw` at about line 455), so the miss that #6365
proposes to fix is already closed in the code emu loads; the 100 ms wake costs a ping per ring every 100 ms and no frame. Whether
boots stay healthy without it is not shown by one boot each, and a pair on one runner was not run; not shipped.

### `screencap`, 8.7 s in the apps run

The stock path: `screencap` runs as a new process in the guest. 3.4 to 4.5 s here on slower runners, 2.1 s on a fast one (the
adb round trip is 0.14 to 0.3 s); raw output no faster than PNG (1.9 to 3.6 s against 2.2 to 4.2), so the PNG's compression is
not it. `time` says 0.8 to 1.2 s user and 2.3 to 2.5 s system; the guest's `simpleperf` over the whole second shows the
process's time in the dynamic linker's symbol lookups (`soinfo_do_lookup_impl`, 1.5 % of all CPU) and in the kernel's
mapping and page-fault paths: it is starting a process that links `libgui` and its neighbors, with the graphics wait in the
remainder, not the frame path. **simee's own screenshot answers in 12 to 23 ms** (`simee call screenshot` with backend
`native`, run 53106510211, the host's copy of the frame) against 3.9 to 5.6 s for the stock path through adb: `backend: auto`
already prefers it, so anything that asks for a screenshot should use it, and nothing changes in emu.

## The `animations` trim

Scrolling Settings with the three animation scales at 0, same-job pairs, run 53134790697 (each boot says the scales it had at
the start of the measuring: `0 0 0` or `1.0 1.0 null`):

| Job | Boots in order | Frames finish every (ms) | Latency, median (ms) |
|---|---|---|---|
| `abb` | without, with, with | 39, 28, 27 | 105, 67, 62 |
| `bba` | with, with, without | 26, 29, 34 | 57, 65, 88 |

An earlier run (53121004334, job `aba`, a slower runner) read 44 and 42 ms without and 28 ms with. Its other job and run
53127645543 had the trim's adb line cut off by the host's 120 s limit in 4 of 7 boots (`0 0 null`, `0 1.0 null`, `1.0 1.0 null`:
on a busy guest each `settings` call takes up to a minute), and those boots read as without (37 to 44 ms): so the trim runs
one call each, and every one of the four boots of the last run had the three scales at 0 (#6570). It is opt-in
(`EMU_ARM_TRIMS=default,animations`).

## Left, ranked

1. **Less guest CPU in the RenderThread**: 24 ms of the frame's 27 are the guest running HWUI, Skia and the driver: the CPU
   lanes' translator (native user code halves the median latency of a frame already, 85 to 93 ms against 150). The host's
   `Translator::find` is 14 % of all of its CPU.
2. **The animations trim by default** (20 to 30 % off the interval, 28 to 40 % off the latency): the owner's call, since an app
   that waits for an animation never sees it. The settings could be set before `boot completed` (a boot script or the
   ramdisk's properties) and need no adb.
3. A 30 Hz display (`-vsync-rate 30`, or `software-lite`'s) for 40 to 55 % less latency at the same 30 frames a second.
4. The guest driver's waits as sleeps (`EMU_GUEST_WAITS=sleep`, x86 only): 19 % of the RenderThread is the wait and the time
   check, but the host has half its CPU idle and a sleep adds a timer interrupt to each wait, so no gain is expected here;
   the #6310 crash risk also makes it opt-in.
5. The render thread's spin before it parks, in the fork: at most 2 to 3 % of a frame.
