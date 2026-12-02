# Frame copies: every copy a frame makes from the renderer to the desktop's GPU

Where a 1080×2424 Android frame is copied, converted or waited on between gfxstream's composed
color buffer and a texture in the desktop window (and the H.264 encoder), what each step costs,
and a ranked plan to remove them. The owner sees jank on that phone, worst while the Mac also
compiles. Research lane, 2026-12-02, at `40f21876`. No product code changed; the benchmark is
`apps/emu/src/display_server/frame_bench.rs`.

**Every number measured here is from a Linux VM, 4 vCPU (Xeon @ 2.2 GHz, 16.5 MiB L3), not this
project's Mac** (the benchmark now prints its own host, OS and CPU count, so a Mac run labels itself). Its memcpy runs at about 6 GB/s, so one full-frame copy takes 1.7 ms here. The
Mac rows of `docs/research/metal-present.md` (M3 Max) put a full-frame pass at about 0.2 ms
(the encoder's RGBA→BGRA copy: 0.201 ms), roughly 9× faster. Use this VM for counts, ratios and
the shape of the tail, not for the Mac's budget. Nothing here goes into `docs/benchmarks.md`:
it's a different machine from the published rows, and no `scripts/bench/` quiet-gate run
produced it (`scripts/bench/quiet.sh check` passed at load 1.1 of 2.0 before the runs).

## Summary

1. **A full-size frame to the desktop is three CPU copies and one GPU copy**: GPU→renderer
   staging, staging→ring slot (one memcpy, straight into the slot), ring slot→the desktop's
   `Vec` (a seek and `read`), `Vec`→Rune's texture write (a copy that on Apple GPUs also retiles).
   Each is 10.47 MB read and 10.47 MB written. There is no row flip and no channel swizzle on
   this path (RGBA from the renderer to Rune's RGBA texture), and no scaling: the desktop asks
   for a factor of `max(1, min_side / 1520)`, which is 1 for every phone and tablet.
2. **The rest of what the task lists is real but off this path.** The swizzle (RGBA→BGRA) is in
   the encoder only; downscaling is for `hello <w>` clients below the desktop's threshold
   (encoder `max_size`, MCP, screenshots); the flip is the GL post callback's, which Vulkan-only
   renderers never run; the second full pass (readback into the capture, then scale or turn) is
   any client that isn't full size and unturned.
3. **At the Mac's speed the copies are small**: about 0.64 ms of CPU a frame, 3.8% of a core at
   60 fps (an estimate: `metal-present.md`'s 0.24 ms readback, plus 0.2 ms for each of the
   client's slot read and Rune's upload, taken as one 0.2 ms full pass each: 0.24 + 0.2 + 0.2 =
   0.64 ms, and 0.64 ms × 60 = 38 ms a second of a 1000 ms core; not measured end to end). That agrees with
   `docs/android.md`: janky frames there moved "in step with the load, not the arm".
4. **Under load the tail is what moves.** With 4 spinning threads on 4 vCPUs on the Linux VM the
   median full-frame memcpy stayed at 1.78 ms and its p99 went from 1.9 to 11.9 ms, about one
   scheduler slice. That is what a copy does on a busy Linux VM; it doesn't say which cause
   applies on the Mac. Host scheduling is one candidate: a copy that is on the CPU for less time
   has less to lose, and a frame that crosses fewer thread hops waits for fewer run slots. The
   hot path has four wake-ups (see "Waits") and `post-ticker` and both display-server threads
   set no QoS. Another is the guest: Mac measurements (#1619's thread) showed the guest itself
   missing frames under host load (SurfaceFlinger `missedFrames` 13–20 per 14 s run at load, 8
   with `UserInteractive` vCPUs), which no host-side copy change touches.
5. **Ranked plan** (details below): (A) QoS on the frame path's threads, no copy removed, the
   likeliest jank fix; (B) hand the desktop the renderer's IOSurface (`-gpu metal`), which removes
   all three CPU copies; (C) let Rune upload from the ring slot; (D) keep rings out of the disk
   cache; then smaller items. The earlier #356 spike killed (B) on mean CPU saved; it didn't
   measure p99 under load, which is the owner's symptom, so the gate should be re-asked.

## Method

`cargo test --release -p simee-emu frame_copies_bench -- --ignored --nocapture` runs each step
on the code the emulator and client run (`FrameStore`, `shared_frame`, `socket_frame`,
`Ring::publish`, `sim_android::display::Frames`, `sim_core::pixels`), at 1080×2424 RGBA
(10,471,680 bytes). The renderer's readback is a stand-in closure: one memcpy from a staging
buffer, which is what `VkRead` does after its GPU copy; the GPU→staging copy is not measured.
Each row is 7 rounds of 30 frames, the median per round, then the median of rounds (the doc's
tables show two runs; `FRAME_BENCH_ROUNDS`, `FRAME_BENCH_ITERS`, `FRAME_BENCH_DISK=<dir>` for a
ring on a disk, `FRAME_BENCH_LOAD=<n>` for n spinning threads). Rings are in `/dev/shm`; the
"disk" rows are the same steps on this VM's ext4. GB/s is bytes written by the step over its
time (a copy also reads as much). The desktop's upload is `docs/research/frame-bench` (Rune's
`Pixels` into a window on Mesa lavapipe), run again here, three times.

## The path, copy by copy

Thread names are the code's. "Latency" means a frame waits on it between the guest's post and a
pixel in the window. Sizes are for 1080×2424 (10.47 MB a frame).

| # | Where | What happens | Bytes | Thread | Latency |
|---|---|---|---|---|---|
| 0 | gfxstream | the guest's SurfaceFlinger frame is composed by the host into a color buffer (GPU) | — | renderer's | yes |
| 1 | `crates/emu-vmm/src/machine.rs:272`, `crates/emu-vmm/src/display.rs` (`PostTicker`) | notice: a probe every 1 ms while fences come, a frame marked at most every 16 ms, 50 ms tail; `posted()` (`display.rs:622`) records the size only, **no copy** | 0 | ticker | yes: up to 1 ms to see a post |
| 2 | `crates/emu-gfxstream/src/lib.rs:1268` `read_last_posted_to` → `VkRead::read` (`:1480`) | GPU copy of the posted image into the renderer's staging buffer, then one memcpy out to the caller's buffer. RGBA, top row first: no flip, no swizzle | 10.47 MB GPU + 10.47 MB CPU | `display-frames` | yes |
| 3 | `apps/emu/src/display_server.rs:505` `shared_frame` → `display.rs:490` `read_into` | at full size and unturned the readback's destination is the ring slot itself (one memcpy, not two); `Ring::publish` (`:628`) adds a seqlock and a header | (counted in 2) | `display-frames` | yes |
| 4 | `crates/sim-android/src/display.rs:357` `Ring::read_into`, `:139` `read_exactly_into` | a seek to the slot, then `read` of it into the client's `Vec` (a kernel copy from the page cache); the `Vec` is the one `Pixels::replace` handed back, so no allocation | 10.47 MB | `simee-android-frames` (`desktop/src/android.rs:116`) | yes |
| 5 | Rune `crates/rune/src/render/upload.rs:155`, `rune-staging/src/lib.rs:224` | rows copied into a staging chunk, or written straight into the texture (`DIRECT_TEXTURE`); Apple GPUs keep textures tiled, so the CPU copy also retiles (`docs/android.md`: `agxsTwiddleAddressCommon` was a fifth of a core on the GL path's upload) | 10.47 MB | Rune's render thread | yes |
| 6 | Metal | sample the texture (GPU) | — | GPU | yes |

So the CPU copies for the desktop's phone stream are rows 2/3, 4 and 5. The encoder's path
(`crates/sim-encode/src/android_frames.rs`, `source.rs:198`) reads the same ring (row 4), then
`PixelBufferPool::fill` turns RGBA into BGRA while copying (`swap_red_blue_into`, one more
full pass), then VideoToolbox reads it.

### Other routes through `FrameStore`

| Route | Extra passes | Where |
|---|---|---|
| Any reader that isn't full size and unturned: scaled `hello`, MCP/API screenshots, the socket fallback | readback into the capture (full pass), then the box filter or copy into the slot or socket buffer (a second, 1.6 ms at factor 2) | `display.rs:426` `latest`, `display_server.rs:485` `socket_frame`, `:536` |
| A display the guest turned, for a client that doesn't turn frames | capture, then `rotate_rgba_into` into the upright buffer, then the slot | `display.rs:462` `latest_upright` |
| A folded foldable's outer screen | capture, then `crop_in_place` | `display.rs:191` |
| Two full-size ring clients (desktop and a recording or encoder) on one frame | one readback a frame since plan item E (before it, two): the second client's read of a frame goes through the capture and the pair share it from then on, also at different rates (the desktop every frame, a recorder every other one, #1673): sharing lasts as long as the slower client's recent gaps between reads, up to 8 frames; the first frame both ask for is read twice, and while the store learns a slower client's pace one more frame each time its gap grows. A client slower than every 8th frame shares only the frames it reads. Socket and capture clients share one (tested at `display_server.rs:947`) | `display.rs` `read_into` |
| Guest-composed frames (virtio-gpu flush) | `present_with` into the spare buffer, then `to_rgba_into` when read (a swizzle for BGRA) | `display.rs:605`, `:524` |
| GL post callback (renderer without direct readback) | `present_bottom_up`: rows reversed into the kept buffer (the flip), then the capture | `display.rs:588` |
| `-gpu metal` (flag only, experimental) | a GPU kernel copies the posted buffer into a pooled BGRA IOSurface (the kernel swaps red and blue for free) and sends its Mach port; only the encoder asks for it today. **The desktop never sends `surfaces`**, so it reads pixels | `display_server.rs:449` `surface_frame`, `metal.rs:127`, `crates/sim-encode/src/android_frames.rs:161` |

### Waits (thread hops) on the latency path

post → `PostTicker` thread (1 ms probe) → `FrameStore` condvar → `display-frames` thread (readback,
then GCRA pacing that may sleep up to half a 16 ms interval for a frame that came early) → socket
notice → `simee-android-frames` thread (blocked in `read`) → `Pixels::replace` wakes Rune →
render thread → GPU. That is four wake-ups. `emu_hvf::host::set_qos` is called on the vCPU
threads (`hv/hvf.rs:216`), on the device worker threads through `device_thread()`
(`crates/emu-vmm/src/lib.rs:47`) and a few `Utility` helpers; not in `display_server.rs` (neither
`display-client`, which only reads input, nor `display-frames`, which builds and paces frames),
`PostTicker`'s `post-ticker` thread or `desktop/src/android.rs`. `set_qos`'s own comment says
QoS isn't inherited by `std::thread::spawn` threads; Apple's guidance is to set it per thread
(`pthread_set_qos_class_self_np`, [Prioritize Work with QoS](https://developer.apple.com/library/archive/documentation/Performance/Conceptual/power_efficiency_guidelines_osx/PrioritizeWorkAtTheTaskLevel.html)).
Whether those three threads run below the vCPUs' class on the Mac is **not verified here**.

## Measured: CPU steps on this VM

Milliseconds a frame at 1080×2424, median of 7 rounds × 30 frames, two quiet runs, then a run with
4 spinning threads on the 4 vCPUs (`FRAME_BENCH_LOAD=4`, a compile's stand-in; Linux's scheduler,
not macOS's). Linux VM, 4 vCPU, not this project's Mac.

| Step | Run 1 | Run 2 | GB/s | p99, quiet | Median, load | p99, load |
|---|---:|---:|---:|---:|---:|---:|
| memcpy heap→heap (the floor) | 1.75 | 1.79 | 6.0 | 1.90 | 1.78 | 11.86 |
| memcpy into a *new* shared mapping each frame (mmap, faults, munmap) | 7.76 | 7.89 | 1.35 | 8.17 | 8.02 | 22.99 |
| memcpy into a ring slot (`Ring::publish`), tmpfs | 1.72 | 1.79 | 6.1 | 1.83 | 1.81 | 13.80 |
| same, ring on ext4 | 1.73 | 1.79 | 6.1 | 1.80 | 1.81 | 11.88 |
| `FrameStore::latest`, posted frame (readback into the capture) | 1.71 | 1.79 | 6.1 | 1.79 | 0.94 † | 1.00 † |
| `FrameStore::read_into` (readback straight into the destination) | 1.75 | 1.81 | 6.0 | 1.81 | 1.72 | 13.74 |
| `shared_frame`, full size (the desktop's phone stream) | 1.72 | 1.79 | 6.1 | 1.80 | 1.78 | 12.65 |
| `shared_frame`, `hello 540` (factor 2: capture, then box filter into the slot) | 3.60 | 3.74 | 0.73 | 3.80 | 3.32 | 15.70 |
| `shared_frame`, `hello 360` (factor 3) | 3.15 | 3.25 | 0.37 | 3.29 | 3.34 | 15.33 |
| `shared_frame` of a display turned 90° | 8.01 | 8.26 | 1.31 | 8.64 | 9.25 | 29.00 |
| `socket_frame`, full size (capture, then a copy) | 3.44 | 3.59 | 3.0 | 3.52 | 3.84 | 15.89 |
| unix socket write of the frame | 1.83 | 1.86 | 5.7 | 3.64 | 2.59 | 11.47 |
| `present_with` RGBA + `latest` (guest-composed) | 3.55 | 3.51 | 2.95 | 3.68 | 3.52 | 15.58 |
| `present_with` BGRA + `latest` (adds the swizzle) | 4.57 | 4.60 | 2.3 | 5.04 | 4.65 | 17.60 |
| `present_bottom_up` + `latest` (GL post: flip) | 3.09 | 3.04 | 3.4 | 3.39 | 3.29 | 16.18 |
| `swap_red_blue_into` (the encoder's RGBA→BGRA) | 2.74 | 2.78 | 3.8 | 3.60 | 2.91 | 14.91 |
| `to_rgba_into` BGRA | 2.75 | 2.79 | 3.8 | 3.50 | 2.94 | 13.05 |
| `to_rgba_into` RGBA | 1.37 | 1.35 | 7.7 | 1.49 | 1.48 | 11.60 |
| `downscale_into` factor 2 / 3 / 4 | 1.59 / 1.30 / 0.97 | 1.58 / 1.35 / 0.98 | 1.65 / 0.89 / 0.67 | 1.69 / 1.54 / 1.10 | 1.72 / 1.38 / 1.03 | 13.76 / 1.58 / 11.21 |
| `rotate_rgba_into` 90° / 180° | 5.19 / 1.29 | 5.21 / 1.31 | 2.0 / 8.1 | 7.17 / 1.36 | 5.88 / 1.38 | 19.20 / 13.52 |
| `reveals_layout` (read-only scan, early exit) | 0.002 | 0.002 | — | 0.002 | 0.002 | 0.002 |
| client `Frames::newest_frame_into` from the ring (`pread` into a reused `Vec`) | 2.16 | 2.06 | 4.85 | 2.35 | 2.08 | 14.09 |
| end to end: post → server → ring → client's buffer, 1080×2424 | 6.71 | 6.71 | 1.56 | 7.28 | 4.50 † | 7.96 † |
| end to end, 64×64 (the fixed part: wake-ups and notices) | 0.23 | 0.22 | — | 0.27 | 0.03 † | 0.07 † |

† Not explained; don't read it as a finding. Two rows ran faster under load than idle; with every
vCPU busy none of them halts, so a VM wake-up costs nothing, and `latest` ran 2× faster in that one
run only. Read the loaded column for the **p99**, which is 6–7× the quiet one on every copy.

What the rows say:

- **A memcpy-bound step costs the same wherever it writes** (heap, tmpfs ring, ext4 ring: 1.72–1.75
  ms). Reading `FrameStore::read_into` straight into the slot costs one copy, so the readback
  destination change already done is worth a full pass: the old path through the capture would
  cost the 3.4 ms of `socket_frame`.
- **A fresh page costs more than a copy**: a new 10 MB mapping each frame is 7.8 ms (+6 ms of
  faults). Rune's frame buffer recycling (`Pixels::replace` returns it) and the ring's reuse
  avoid that; glibc's allocator hides it from a `Vec` benchmark, macOS's doesn't. `docs/android.md`
  already says a new ring takes 20–60 ms to write out, once per ring: a size change (rotation, a
  fold) pays that on the latency path.
- **The end-to-end 6.7 ms is not the sum** of the server's 1.7 and the client's 2.1 (plus 0.2 of
  wake-ups). It is closer to four memory passes of 1.7 ms: every copy here is memory-bound and
  these two run cold (the client reads a slot another core just wrote). I haven't isolated that
  further; on the Mac with its far higher bandwidth the gap should shrink.
- **Swizzles are slower than copies on this x86 build** (2.7 vs 1.4–1.8 ms): baseline x86-64 has
  no byte shuffle. Don't carry that ratio to arm64.
- **Scaling costs a second pass** (3.6 ms at factor 2 against 1.7 at full size), but the desktop
  never asks for it on a phone or tablet (`desktop/src/android.rs:93`).
- Rune's upload, `docs/research/frame-bench` (`render 300`, Mesa lavapipe, three runs here, Rune
  `e9233e38`, the desktop's pin): `fill+Pixels::replace` median 1.92 / 2.17 / 2.10 ms (the
  client's copy standing in for row 4, plus the replace), the atlas copy 0.10 ms,
  `upload+draw+submit+wait` 13.8 / 14.1 / 14.6 ms, whole frame 16.1 / 16.4 / 16.6 ms, 0 faults a
  frame. Lavapipe is a software GPU and does the upload's copy itself, so the 14 ms isn't a Mac
  number; it just confirms the recycling holds and the CPU side of `replace` is one copy. (Needs
  `libxkbcommon-dev` and `mesa-vulkan-drivers`, and `XDG_RUNTIME_DIR`'s warning is harmless.)

## What jank under compile load needs

A compile adds many runnable threads at normal priority. A thread that holds the frame for 1.8 ms
of copying has about that fraction of a time slice to lose; a frame crossing four wake-ups waits
for a run slot four times. Both fall as CPU per frame falls and as hops fall; neither falls by
making a copy 20% faster. Which of the two, or the guest's own missed frames (see Summary 4), the Mac's jank is cannot be told from here. The test
that can: `scripts/android-jank.sh` with and without a `cargo build` running, with `sample <emu
pid>` and the desktop's own pid showing which thread was off-CPU (plan item A first, since it
moves no data).

## Ranked plan

Savings are **estimates**, per frame at 1080×2424 on an M-series Mac, from the 0.2 ms full pass
and 0.24 ms readback of `metal-present.md`, and from these counts. None is measured on a Mac.

| Rank | Change | Saves per frame | Risk | Files | Confirm on the Mac |
|---|---|---|---|---|---|
| A | Set QoS (`User-initiated`, as the vCPU threads) on `display-frames`, the `PostTicker` thread (`post-ticker`) and the desktop's `simee-android-frames` thread, and check Rune's render thread | no CPU; the p99 of the hand-off under a compile (the VM tail goes 6×) | low; a wrong class costs battery on a laptop, so ask only while a client is connected | `apps/emu/src/display_server.rs` (`display-frames`), `crates/emu-vmm/src/display.rs` (ticker run loop), `desktop/src/android.rs:116` | `scripts/android-jank.sh` ×3, with and without `cargo build --release` of the workspace; janky frames % and p90 ms, before/after, interleaved; `taskinfo`/`sample` for each thread's QoS first, to see whether they start low |
| B | The desktop asks for surfaces (`Input::Surfaces`, `Frames::newest_into`, `SurfaceInbox`, as `sim-encode` does), wraps each with `desktop/src/surface.rs`'s `wrap` and pushes it to a `NativeSurface` as the iOS view does; emu runs `-gpu metal` when the desktop starts a device | rows 2/3, 4 and 5: all three CPU copies, about 0.64 ms CPU and 63 MB of memory traffic, leaving the GPU's kernel copy (0.06 ms CPU, 0.26 ms wall at 1080×2400 per #356). Also the tail those copies add | medium. #356's open items: no ordering against the renderer's Vulkan queue (needs a `MTLSharedEvent` or a copy on its queue), the unretained heap handle (a buffer released mid-copy), aliasing outside Metal's guarantees, a VM's GPU refused. `MAX_LEASES` is 4; scaled, turned and folded views still read pixels. The path is experimental and gated per GPU | `apps/emu` default for desktop launches, `desktop/src/android.rs`, `view.rs:893`, `popout.rs:2698`, `split_view.rs:1716`, `layouts.rs:174` (each draws `sc.pixels` today), `crates/sim-android/src/display.rs` (exists) | emu CPU per frame and the desktop's, with and without a compile (`top -pid`, `sample`); pixel match against the readback (the path already self-checks); `scripts/android-jank.sh`; run a 10-minute stream for leaked leases (`vmmap`) |
| C | Rune uploads from the ring slot (a borrowed, validated `&[u8]` source in `Pixels`, or a `ByteFrame` view; DIRECT_TEXTURE writes it) instead of `pread` into a `Vec` | row 4: about 0.2 ms CPU and 21 MB of traffic; also the `simee-android-frames` thread's copy | medium-high: needs a Rune change, and a route to the slot that respects AGENTS.md: `desktop/` allows `unsafe` only in `desktop/src/surface.rs`, so mapping the ring there needs a safe wrapper (a read-only view over `emu-hvf`'s `SharedMap`, which keeps the `unsafe` in that crate) rather than a new mmap in the desktop; the seqlock must be checked after the upload and a torn frame dropped (a slot is reused 3 frames later, which a stalled upload under load can exceed); the pixels path stays for sockets and hosts without a ring | Rune (`rune-image` `Pixels`), `desktop/src/android.rs`, `crates/sim-android/src/display.rs` | the same jank run; count torn frames (`Frames::torn`) under a compile |
| D | Keep rings out of the disk cache | unknown: 31 MB of ring rewritten at 60 fps is 630 MB/s of dirty pages the system writes back (`docs/android.md`: periodically); possible disk and pager contention under a compile. Linux shows nothing (tmpfs equals ext4 above, but this VM's disk isn't Apple's) | low-medium: `shm_open` names are short (`PSHMNAMLEN` 31 on macOS: `/simee-<pid>-<n>` fits), cleanup after a crash needs the pid scan `remove_stale_rings` already does, and the permission model differs from a 0600 file | `apps/emu/src/display_server.rs` (`Ring`), `crates/emu-hvf/src/shared.rs`, `crates/sim-android/src/display.rs` (`Ring::open`) | `fs_usage -f filesys` and `vm_stat 1` (pageouts) on emu during a stream, with and without a compile; if no write-back shows, close the item |
| E | **Done (#1639), effect not yet measured on the Mac.** A second ring client reuses the first's readback: `read_into` still reads a lone client straight into its slot, but a frame that two clients ask for (same size) is read into the capture and copied to each, from the next frame on. #1673: sharing is keyed by frame number, so it survives frames only the faster client reads: it ends once no other client read a frame for longer than that client's recent gaps (up to 8 frames) | one full readback (0.24 ms CPU + a GPU copy) per extra full-size client, only while the desktop and a recording or stream run at once | low: no copy added for one client; the first frame two clients ask for is still read twice, and the client that stays once the other leaves pays capture passes for the departed client's last gap (1 to 8 frames) before sharing ends. Sharing costs a copy per reader (the filler too); a readback is the GPU's copy plus 0.24 ms CPU, and which is cheaper on the Mac is unmeasured | `crates/emu-vmm/src/display.rs:490` | emu CPU with the desktop and a stream on at once, before/after |
| F | The encoder reads BGRA (a GPU kernel does the swizzle, as `-gpu metal` does) or ends the RGBA→BGRA pass | 0.2 ms CPU, only while encoding | low if done through B's surface; high if a CPU path is rebuilt | `crates/sim-encode/src/source.rs:198` | `scripts/bench/encode.sh` before/after |
| G | Pre-size the ring for the largest frame the device can send (rotation, a fold) | the 20–60 ms write-out a size change causes, once per change | low | `display_server.rs:581` | rotate and fold a device under a compile; hitch length |
| H | Damage tracking: copy only changed rows | the whole copy on a nearly idle screen; **nothing during a swipe**, the case that janks | high: needs the composer's damage, or a compare pass that costs 1.2 ms on this VM to find it | renderer, `display.rs` | not worth measuring until A–C are done |

Not on the list because the code already does it: the post copies nothing (`posted()`), a
full-size unturned stream reads back straight into its slot, one readback is shared by every
capture client, buffers are recycled on both sides, unchanged frames are throttled. Not applicable
to the desktop: the swizzle (RGBA end to end), the flip (GL callback only), scaling.

Order: A first (an hour's work, no data path changes, and the evidence we have says the tail is the
problem), B next if A leaves jank (it removes the most and reuses built parts: the emu side, the
client, the wrap), C and D only on a Mac measurement that names them.

## Not measured here

- The GPU→staging copy, the renderer's and Rune's GPU work, and every wake-up on macOS.
- Any Mac number: the plan's savings are estimates from the VM's counts and `metal-present.md`.
- Per-thread QoS of the three threads on the Mac, and whether threads inherit it from their parent.
- Disk write-back of the ring (item D, built in #1652 on shared memory) and the first frame after a rotation (item G, built in #1653): both owed a Mac measurement.
- The 20 ms-spaced end-to-end isn't a steady 60 fps stream; `frame_path_latency`
  (`docs/android.md`) is the one that runs a stream.

## Reproduce

```bash
FRAME_BENCH_DISK=/some/disk/dir cargo test --release -p simee-emu --bin emu frame_copies_bench -- --ignored --nocapture
FRAME_BENCH_LOAD=4 cargo test --release -p simee-emu --bin emu frame_copies_bench -- --ignored --nocapture
(cd docs/research/frame-bench && cargo run --release -- render 300)
```

On a Mac the same test runs (the ring dir comes from `/dev/shm`, else `/tmp`; set
`FRAME_BENCH_DISK` to compare). Its numbers then belong in `docs/benchmarks.md` after
`scripts/bench/` quiet-gating, with the date and machine.

## Sources

- `docs/research/metal-present.md` (#356): the Mac's readback, the GPU copy and the 0.2 ms pass.
- `docs/android.md`, "The frame path", "Vulkan-only renderer", and `docs/design/desktop-and-display.md`.
- Apple, [Prioritize Work with Quality of Service Classes](https://developer.apple.com/library/archive/documentation/Performance/Conceptual/power_efficiency_guidelines_osx/PrioritizeWorkAtTheTaskLevel.html):
  QoS classes and setting them per pthread.
- Rune at `e9233e38`: `render/upload.rs`, `rune-staging`, `native_surface` (macOS pixel buffers, byte
  frames).
