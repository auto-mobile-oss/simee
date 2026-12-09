# Video playback on Android guests: decoders, the frame path, and a plan for smooth 24/30/60 fps

Research from code and public sources only. This worker had no device and no hypervisor, so
**nothing here was measured**: every number below is either quoted from a doc in this repo (with
its date) or the user report that started the lane, and every claim about the guest is marked
*(unverified)* with the command that checks it. Product code is unchanged.

The report: YouTube in Chrome on an API 36 `google_apis` arm64 phone (emu on Hypervisor.framework,
gfxstream, guest ANGLE over Vulkan) shows 24 fps on the host, frame gaps p50 36 ms and p90 51 ms,
and the desktop HUD reports heavy jank, more under host CPU load.

## Summary

1. **Part of the report is arithmetic, not a bug.** A 24 fps clip on a 60 Hz display is shown for
   2, 3, 2, 3 ... vsyncs: gaps of 33.3 and 50 ms. Reported p50 36 ms and p90 51 ms are those two
   values plus a few ms of notice jitter. Likewise the HUD: `sim_core::frames` calls any interval
   over 1.5 vsyncs (25 ms at 60 Hz) a long frame while the screen keeps changing, so **every frame
   of a 24 or 30 fps video is a "long frame" by definition** and the HUD reaches red
   (`JANK_BAD` = 5) in a second, whatever the decoder does. The jank readout can't tell a video
   from a stutter. This is the cheapest thing to fix and the first thing to measure.
2. **emu implements no host-assisted codec.** Video decodes in the guest, on the guest's vCPUs, with
   the image's software Codec2 components (`c2.android.*` in `media.swcodec`), or in Chrome's own
   software decoders. emu registers no media pipe service, and its goldfish address-space device
   answers only the two host-memory-allocator context types; the media context type gets an error.
3. **Load sensitivity is most likely the guest's CPU, not the display path *(inference, not measured: B tests it)*.** A 1080p VP9 or AV1 software decode
   competes with the guest's UI and Chrome for 4 vCPUs that compete with the host's other work.
   When a decode misses a frame time the video repeats a frame (a 66 or 83 ms gap). What decides
   it is whether Chrome decodes in MediaCodec or in its own libvpx/dav1d/FFmpeg (to measure).
4. **Ranked plan:** (A) measure and fix what the HUD calls jank for fixed-cadence content, (B) find
   which decoder Chrome and YouTube use and whether it is CPU-bound, (C) cadence experiments
   (`hw.lcd.vsync` 48/72/120), (D) vCPU priority and count under load, (E) a host-side decoder
   through VideoToolbox behind the goldfish media transport, the large item and only worth it if
   (B) shows decode is the limit.

## 1. Which decoders the guest uses on simee today

### What the image can offer

Android's emulator images ship two families of video decoders:

- **Software Codec2 / OMX** from AOSP: `c2.android.avc.decoder`, `c2.android.vp9.decoder`,
  `c2.android.av1.decoder`, `c2.android.hevc.decoder` and so on, served by `media.swcodec`
  (the APEX `com.android.media.swcodec`). Pure guest CPU.
- **Goldfish host-assisted decoders** from `device/generic/goldfish` and `goldfish-opengl`: the
  codec names are `OMX.android.goldfish.h264.decoder` on Android 11 and `c2.goldfish.h264.decoder`
  on Android 12 and 13 (an ExoPlayer user reports these names, [ExoPlayer #10622][exo]); VP8/VP9 and
  HEVC counterparts exist in the same source tree. They don't decode: the guest component hands the
  bitstream to the host through a `GoldfishMediaTransport` that sits on the **goldfish address
  space** device's shared memory (`goldfish_address_space` kernel driver, PCI `607d:f153`
  ([LKML patch][asdriver])) and pings the host to run the operation. A "host rendering" mode
  (`renderOnHostAndReturnImageMetadata`) decodes straight into a host color buffer by id and
  returns only the image metadata, which is the zero-copy path ([goldfish-opengl source via
  search][gfopengl]). The stock emulator's host side decodes with FFmpeg (VP8/9) and, on macOS,
  I believe VideoToolbox *(from memory of the aemu tree, unverified: check with `strings` on the
  stock `emulator` binaries, below)*.

Whether API 36 `google_apis` still carries the goldfish components and lists them in
`media_codecs*.xml` is *unverified*; a public commit shows the XML only enabling the host H.264
decoder, with the host VP8/VP9 entries removed "until 4K works" ([goldfish commit b9a2ba9][b9a2ba9]),
and I have no source on the current state.

### What emu does

- `crates/emu-vmm/src/machine.rs` (the pipe registry, :768-810) registers `qemud:adb`,
  `qemud:boot-properties`, `refcount`, `QemuMiscPipe`, `qemud:sensors`, `clipboard`,
  `qemud:fingerprintlisten`, `qemud:gps`, `multidisplay` (silent), `qemud:camera`, `opengles`,
  `GLProcessPipe`, `qemud:gsm` and `logcat`, and `qemud:xr_service` and `qemud:car` when configured.
  **There is no `mediacodec`-like service**, and none in `soft.rs` (software mode) or in
  `crates/emu-vmm/src/devices/goldfish_pipe.rs` (the pipe device itself, not in `pipe/`).
- `crates/emu-vmm/src/devices/goldfish_as.rs` implements the address-space device, but only the
  context types `HOST_MEMORY_ALLOCATOR` (5) and `SHARED_SLOTS_HOST_MEMORY_ALLOCATOR` (6), which
  gralloc needs. Every other type, including the media type, falls into
  `Some(_) => u64::MAX` (lines ~444-447, "aren't provided over this transport"). A guest
  `c2.goldfish.*` component that opens the device would fail at its first ping *(the type number
  for media is from memory of `AddressSpaceDeviceType`; verify against the image's
  goldfish-opengl source)*.
- `docs/reference/stock-board.md` lists the address-space device among stock's PCI devices as
  "host-visible memory for graphics" only; the stock board has no separate media device.
- Issues: #1519 (closed) and #1542, #1574 (decode check, merged) are about the **software decoder's
  output**, not host decode. `docs/android.md` "Video decode check (#1542)" records, for the image's
  own MediaCodec playing a 320x240 H.264 clip on emu (2026-12-02, M3 Max, release emu, renderer
  37.3.10): API 36 `google_apis` shows the bars on both the host frame and the guest `screencap`;
  API 30 and 33 show green host frames (Vulkan compositor reading a YUV color buffer's empty Vulkan
  image); API 35 and google-xr 34 abort SurfaceFlinger in RenderEngine on the first YV12 buffer.
  So **decode on API 36 works and is the software path**; `media.swcodec` is named in the boot
  smoke and the tombstones. No doc says whether the *selected* decoder on API 36 is `c2.android.*`
  or a goldfish one: with no media pipe and no media context type it can only be `c2.android.*`
  (or Chrome's own).

### The Chrome/YouTube twist *(unverified, central)*

Chrome on Android decodes with `MediaCodec` when it finds a hardware-capable codec it trusts, and
otherwise with its own software decoders in the GPU or renderer process (libvpx for VP9, dav1d for
AV1, FFmpeg for H.264 where its build includes it). It may also skip `c2.android.*`/OMX
software components as "software" and use its own. YouTube picks the codec from
`MediaSource.isTypeSupported` / `MediaCapabilities`: with no hardware decoder it still offers VP9
and often AV1 and asks for 720p or 1080p. So the same device can show: AV1 1080p in dav1d (expected to
be the heaviest on 4 vCPUs; not measured here), or VP9 in libvpx, or H.264 in `c2.android.avc.decoder`. These probably differ by a large
factor in guest CPU (an inference from the codecs' known complexity, not a measurement) and take different frame paths (below). Chrome's decoder and the
codec/resolution YouTube chose are the first facts to pin (section 4, B).

## 2. How a frame gets from the decoder to the host window

Guest side, with the software codec:

1. The decoder (in `media.swcodec`, or Chrome's process) writes YUV into a gralloc buffer
   (YV12/I420 or NV12; `YUV420_888`) it allocated from the ranchu gralloc. The ranchu mapper
   reads and writes YUV buffers through the host's **YUV cache** (gfxstream feature `YuvCache`),
   and aborts without it ("Assertion failed: !rcEnc->hasYUVCache()", #1519). emu turns it on for
   every image that lists `YUVCache` except google-xr (`sim_core::image_features`,
   `renderer_features` in `machine.rs`, `docs/android.md`, glasses section).
2. The buffer is queued to a `SurfaceView` / `SurfaceTexture` `BufferQueue`. Chrome's video
   either goes to a SurfaceView layer (overlay, composited by SurfaceFlinger with no copy in
   Chrome) or to a texture composited into the page by Chrome's own GL/Vulkan draw (one more
   frame of latency and a YUV-to-RGB shader in the guest GPU).
3. SurfaceFlinger's RenderEngine composes the layer. The guest runs ANGLE over its own Vulkan,
   so the YV12 buffer is imported as a Vulkan image (this import is what aborts on API 35 and
   google-xr 34, and is fine on API 36).
4. The ranchu composer presents through `rcCompose` (virtio-gpu / `GFXSTREAM_*` pings) to the
   renderer. The guest paces itself on its own vsync thread: `_vsync_thread` at
   `ro.boot.qemu.vsync` Hz, which emu sets from `hw.lcd.vsync`
   ([idle-vsync.md](idle-vsync.md); 60 by default). **emu delivers no vsync of its own.**

Host side (`docs/android.md` "Vulkan-only renderer"; `docs/research/input-latency.md`):

5. gfxstream's host composition posts the frame. In the default Vulkan-only renderer
   (`GuestVulkanOnly`, no GL) there is **no post callback**, so `PostTicker`
   (`crates/emu-vmm/src/display.rs`) stands in: each renderer fence pokes it, and it polls
   `Renderer::note_post` (the posted color buffer's handle) every `POST_PROBE_INTERVAL`
   (`machine.rs` :71, 1 ms). Once a burst has begun it sleeps until `SETTLED_LEAD` (2 ms) before
   each frame is due and polls until the post comes or `SETTLED_LAG` (3 ms) has passed
   (`display.rs` :856, :861), giving one notice per new post. A post is a
   notice only; pixels are read back by the direct Vulkan readback (once per frame, shared) into
   the display store, then into the shared frame ring `<avd>/simee/frames-<pid>-<n>.ring`.
6. `display_server.rs` stamps each frame at the host with `now_ns()` (the `FrameMonitor`
   timestamps the notice, not the guest's present), and the desktop reads the ring
   (`desktop/src/android.rs`) and draws it. The HUD's fps and jank come from those stamps
   (`crates/sim-trace/src/frames.rs`).

Consequences for video:

- A new decoded frame costs one SurfaceFlinger composition and one post, so a 24 fps video is
  24 notices a second with the 3:2 gap pattern the guest's 60 Hz vsync imposes. **The host cannot
  make that even; only the guest's refresh rate can** (section 4, C).
- Notice time jitter (the ticker polls every 1 ms, and in a settled burst only within 2 ms before to 3 ms after each due frame, readback ~1 ms median, 3.35 ms max in
  `docs/research/input-latency.md`) adds a few ms to each gap; under host load the ticker thread, the
  render thread or the desktop's reader can be scheduled late and a gap stretches or two frames
  arrive back to back. That is the load sensitivity the display path contributes, and it is
  bounded to a few frames at the thread's scheduling latency, not tens of ms for every frame.
- The desktop HUD measures **host notices**, so it can't see whether the guest dropped a frame
  or the host delayed one. Guest-side data (`dumpsys SurfaceFlinger --latency`, `gfxinfo
  framestats`, below) can.

## 3. Options, ranked

Each: expected effect, risk, files, what to measure.

### A. Make the jank readout understand fixed-cadence content (and measure the real gaps) — do first

- **Effect:** removes a false red from every 24/25/30 fps video; makes the number mean something.
  No change to what the user sees on screen.
- **Idea:** keep `LONG_FACTOR` for UI animation, but before counting a long frame, check whether
  the recent intervals are a **steady cadence**: a repeating set of two or three interval classes
  at multiples of the vsync (2:3 for 24, 2:2 for 30, 1:1 for 60, 5:5 at 120 Hz) with no
  interval beyond the cadence's longest. Report the content rate (`24 fps`, "cadence 3:2") and
  count as long only an interval longer than the pattern allows (a repeated or dropped frame:
  66 or 83 ms in a 24 fps pattern).
- **Risk:** low; pure logic. Must not hide real UI jank: a scroll at a steady 30 fps (a real
  halved frame rate) would look like a cadence, so the rule has to be tied to what the guest
  presents, e.g. a video layer present. Better still, expose a guest signal and use it only to
  explain (below).
- **Files:** `crates/sim-trace/src/frames.rs` (unit tests there: add the 24 fps 2:3 cadence,
  a dropped frame inside it, a 30 fps cadence, scrolling), `desktop/src/hud.rs` (readout text),
  `docs/research/` follow-up and `docs/benchmarks.md` if a published row changes (none does now).
- **Measure on the Mac:** the real gaps without the HUD's definition. On the host:
  `simee` frame stats (`EMU_FRAME_STATS=1 emu ...` per `docs/research/input-latency.md`; the
  console `frames stats 10` line from a device). In the guest, during playback:
  ```bash
  adb shell dumpsys SurfaceFlinger --latency-clear
  sleep 15
  adb shell dumpsys SurfaceFlinger --list                       # find the video layer name
  adb shell dumpsys SurfaceFlinger --latency '<layer name>'     # 128 rows: desired, actual, fence times
  # Unconfirmed on BLAST layers (API 31+): if the rows are empty or all zero, record a Perfetto
  # trace instead (`adb shell perfetto -c - --txt -o /data/misc/perfetto-traces/t.pftrace`, with the
  # `gfx`/`view` categories and the SurfaceFlinger frame timeline) and read the layer's present times there.
  adb shell dumpsys SurfaceFlinger | grep -iE 'refresh|vsync|Display.*mode'   # the guest's actual rate
  adb shell dumpsys gfxinfo com.android.chrome framestats        # Chrome's UI side
  ```
  Compare the layer's present-time gaps (guest) with the host gaps: equal means the host adds
  nothing; guest gaps of 33/50 ms with a host p50 36 means jitter only.

### B. Pin which decoder runs, and whether it is CPU-bound

- **Effect:** decides whether anything beyond A and C is needed.
- **Risk:** none (diagnosis). **Files:** none; the result goes into this doc, and
  `docs/android.md` if it changes the guidance.
- **Measure** (device on, video playing, 1 minute):
  ```bash
  # What Chrome decodes with (Chrome's own page): chrome://media-internals in a tab, or
  adb forward tcp:9222 localabstract:chrome_devtools_remote   # then DevTools Media panel
  # YouTube: long-press the video > "Stats for nerds": codec (avc1 / vp09 / av01), resolution, dropped frames
  # `dumpsys media.codec` is likely missing on API 36 (unconfirmed): use the resource manager and logcat
  adb shell dumpsys media.resource_manager                              # which codec sessions are open, by process
  adb shell 'ls /vendor/etc/ /apex/com.android.media.swcodec/etc/ | grep -i media_codecs'
  adb shell 'cat /vendor/etc/media_codecs*.xml /apex/com.android.media.swcodec/etc/media_codecs*.xml' | grep -i -B1 -A3 goldfish
  # (quote the remote command: an unquoted glob expands on the host, in zsh an error)
  adb shell getprop | grep -iE 'qemu|media|codec'
  adb logcat -d | grep -iE 'Codec2|MediaCodec|goldfish|VpxDecoder|dav1d'  # the component chosen for each session
  # Who burns the CPU, per thread, over the guest's 4 vCPUs
  adb shell top -H -b -n 3 -d 3 | head -40                              # media.swcodec / chrome / GPU process threads
  adb shell cat /proc/stat | head -5                                    # sample twice, 10 s apart: per-vCPU busy
  adb shell dumpsys cpuinfo | head -20
  ```
  On the host at the same time: `sample <emu pid> 5` (host time per thread: vCPU threads vs
  render/post/display threads) and `emu -verbose` per-vCPU exit counts (`docs/android.md`
  performance notes). A decode that keeps `media.swcodec` or Chrome's decoder thread at ~100% of
  a vCPU while the vCPUs total >300% would explain the load sensitivity (that reading is an
  inference to test, not a result); free vCPUs and a still-bad cadence point back to the display path.
  Add one control: **the same 1080p clip in H.264, VP9 and AV1** (YouTube's test-pattern videos, or
  local files played with the image's player through `scripts/android-decode-check.sh`'s approach),
  each 30 s, and the guest's dropped-frame count per codec. If only VP9/AV1 stutter, forcing
  H.264 (the `h264ify` approach, a Chrome flag, or choosing 720p) is a user-side mitigation to
  document.
- Decision rule *(a proposed threshold, not derived from a measurement: revise it with the first results)*: if decode is >70% of one vCPU for H.264 720p/1080p at 24-30 fps, the vCPU and
  host-decode options matter; if not, A, C and D are the whole answer.

### C. Cadence experiments: a refresh rate that content divides evenly

- **Effect:** 24 fps content on a 120 Hz (or 48/72 Hz) guest display is 5:5 (or 2:2, 3:3): gaps of
  41.7 ms every time, so p50 ≈ p90 and the pattern looks even. 30 fps on 60 Hz is already even.
  Real devices pick this per content rate; the emulator can only have one rate set at boot.
- **Risk:** the guest's vsync thread costs more at 120 Hz; `docs/research/idle-vsync.md` measured
  about 0.01 host core for an idle 60 Hz guest, so 120 Hz is probably small on HVF but untested
  here, and gfxstream composites twice as often during any animation (host readback per frame,
  ~1 ms median, so under a core more). The display ring, `PostTicker` poll windows (`SETTLED_LEAD` 2 ms, `SETTLED_LAG` 3 ms)
  and `FrameMonitor`'s `DEFAULT_VSYNC_HZ` assume 60: at 120 the HUD's long-frame threshold (1.5
  vsyncs) is 12.5 ms, so the monitor must be given the real rate. Also 25 fps content (PAL) and
  30 fps on 120 Hz is fine (4:4) but 25 on 120 Hz is 5:5:5:5:4 style judder again.
- **Files:** none if tried by config: `hw.lcd.vsync` in the AVD's `config.ini` (emu honors it as
  stock does: `docs/android.md` performance notes), `apps/emu/src/instance.rs`
  (`androidboot.qemu.vsync`). A product change would be per-content refresh, which needs a guest
  mode switch the composer doesn't offer (it has one display mode: `idle-vsync.md`).
- **Measure:** `hw.lcd.vsync=48`, `72`, `120` (and the default 60) with the same 24 fps clip;
  `adb shell dumpsys SurfaceFlinger | grep -i 'refresh'` shows the rate the guest took; the
  host gap p50/p90 and emu's CPU (`ps -o %cpu -p <pid>` over 60 s, or `scripts/android-jank.sh`
  with the idle load) per arm, 3 runs each, alternating, per `docs/research/bench-protocol.md`.

### D. Host load: vCPU priority and count

- **Effect:** under host load, vCPU threads at a lower effective QoS get preempted, which stretches
  guest decode and composition and shows as repeated frames. Raising priority or giving the guest
  more vCPUs when decode is the bottleneck helps; if B says decode is 1.x vCPUs it will not.
- **Facts here:** threads set user-initiated on vCPUs and device workers, utility on housekeeping,
  but "launched from an agent's shell on this Mac ... threads set to user-interactive,
  user-initiated and default all ran at priority 31, so the process's QoS ceiling was default there.
  Whether vCPUs reach a higher tier when started from Terminal or a launchd job ... is not yet
  measured" (`docs/android.md`, Thread QoS). So under load the vCPUs and the render/post
  threads share one tier with every other default-QoS process. The user's report ("more under host
  load") fits that.
- **Risk:** low for measuring; a product change (user-interactive on the render, post-ticker and
  display threads and on vCPUs while a stream or window is visible) risks starving the host's other
  work and needs the same kind of A/B as the kick work (`docs/android.md`: no-kick default).
- **Files:** `crates/emu-hvf/src/host.rs` (thread QoS), `crates/emu-vmm/src/display.rs` (the
  ticker's thread), `crates/emu-vmm/src/hv/hvf.rs` (the vCPU loops), `apps/emu/src/instance.rs`
  (`cores`, default from the AVD's `hw.cpu.ncore`; stock phone AVDs use 4).
- **Measure:** `ps -M -p <emu pid>` (priority per thread: expect 31 vs 37+ if the ceiling lifts),
  `ps -M` again after `taskpolicy -p <pid> -B` (`taskpolicy -p <pid>` with no option only
  names the process and prints nothing, so it can't read a policy) / the same under a synthetic load (`yes > /dev/null` x the P-core count),
  with emu started from Terminal vs from an agent shell; the video test of B at `-cores 2/4/6`;
  `sample <pid> 5` under load to see which thread waits. The jank row of `scripts/android-jank.sh`
  is the only existing load-sensitive metric (host load 5-11 in `docs/android.md`; 2-66% janky
  in step with load, not the arm), so expect large variance and use the bench protocol.

### E. Host-side H.264 (and later VP9/HEVC/AV1) decode through VideoToolbox: the big item

- **Effect (expected):** the decode leaves the guest's vCPUs. Apple silicon's VT has fixed-function
  H.264/HEVC (and AV1 on M3 and later) decode: milliseconds and ~0 vCPU, so the guest's CPU
  during 1080p H.264 playback would fall to the display and Chrome's own work, and load
  sensitivity would shrink to scheduling. It does not fix the 3:2 cadence (C) and does nothing
  for codecs Chrome decodes in its own software.
- **Why it's big:**
  - Guest side: the image's `c2.goldfish.*` components exist only if the image lists them and the
    guest driver `goldfish_address_space` binds (PCI `607d:f153`, already present in emu for
    gralloc). emu would add a media context type to `goldfish_as.rs` (today: `u64::MAX`), serve
    the transport's commands (init context, decode, flush, reset, get-image, "render on host") in
    the shared memory ring the component maps, and a decoder worker. The command set and structs are
    in the open `goldfish-opengl` source (`GoldfishMediaTransport`, the C2 decoders): the exact
    layout must be read from the source of the image's own version (the API 36 one), since the
    protocol is versioned (the search result mentions version 100/200).
  - Host side: a `VTDecompressionSession` (`crates/sim-coresim/src/videotoolbox.rs` has the FFI,
    but its `H264Decoder` only counts picture sizes: it needs output `CVPixelBuffer`s, SPS/PPS
    changes, B-frame reordering, flush) in a new safe module in `crates/sim-encode` (`vt.rs`
    has `Decoder`, a check-only wrapper) or a new crate, and a copy of each decoded NV12 into the
    guest's output buffer or, for the host-rendering mode, **into the renderer's color buffer**
    (zero-copy with an IOSurface-backed Vulkan image would need gfxstream support emu doesn't have:
    `crates/emu-gfxstream` exposes `stream_renderer_*` only; today's route is the YUV color
    buffer update the software decoder already uses).
  - Frame and flush semantics and the `hasYUVCache` assertions must match the image: the
    ranchu mapper reads YUV buffers back only through the host's YUV cache (#1519), and the host
    rendering mode depends on the color buffer update path whose Vulkan side is already wrong on
    API 30/33 (#1542 green frames).
  - Licensing and policy: VT H.264/HEVC decode is the host's own, no codec shipped; AGENTS.md
    gives `unsafe` only to listed crates (`sim-coresim` for VT).
- **Risk:** high: undocumented guest protocol across Android versions, a new exposure surface in
  the VMM (a guest-controlled bitstream and addresses; bound every size), and a correctness bar
  (stock's decoder path crashes and seeks "after intra refresh" are reported by
  [a user][goffmpeg]). Medium-high work: weeks, not days. Do it only if B shows decode-bound.
- **Files:** `crates/emu-vmm/src/devices/goldfish_as.rs` (+ a `media` module, pure logic, tested on
  every host per AGENTS.md), `crates/emu-vmm/src/machine.rs` (wire the worker, gated to macOS),
  `crates/sim-coresim/src/videotoolbox.rs` (decode output), `crates/sim-encode`, `docs/android.md`.
- **Measure before starting (does the image even ask for it?):**
  ```bash
  adb shell dumpsys media.resource_manager; adb logcat -d | grep -i goldfish   # is a goldfish decoder registered at all on API 36? (`media.codec` is likely missing there)
  adb shell ls /vendor/lib64 /vendor/lib64/hw 2>/dev/null | grep -iE 'goldfish|c2|media'
  adb shell ls -l /dev/goldfish_address_space                # the node the transport opens
  # On the Mac, what stock does: run the stock emulator (same AVD) and compare decoders in use
  strings "$ANDROID_HOME/emulator/lib64/libandroid-emu"*.dylib 2>/dev/null | grep -iE 'VideoToolBox|MediaH264|MediaHevc|mediacodec' | head
  # stock vs emu on the same clip with the same four commands as B; the difference is the target
  adb shell 'cat /vendor/etc/media_codecs*.xml' | grep -B1 -A6 -i goldfish
  ```
  If stock plays the clip on a goldfish decoder and emu on `c2.android.*` with a clear CPU gap
  (B), E is justified. If stock is also on `c2.android.*` (likely if no goldfish components are
  listed on API 36), the "match stock exactly" goal is already met for decode and E would be
  "exceed stock", ranked after C and D.

### F. Not recommended now

- **Raising the post rate / disabling the readback sharing:** the post path is ~1 ms of a 41.7 ms
  frame; the cadence, not the readback, sets the gaps.
- **Switching to the GL renderer for video:** `EMU_RENDERER_GL=1` doubles host CPU and janky
  frames (`docs/benchmarks.md` "Frame pacing"); the green host frames on API 30/33 come from
  Vulkan composition of YUV buffers, a separate bug (#1542) with API 30/33 only.
- **Fixing API 35 / google-xr 34 video** (YV12 import abort in the guest's ANGLE): the owner of
  #1542; not related to jank.

## 4. What to run on the Mac, in order

1. A: capture guest present gaps and the host frame stats for 24 and 30 fps clips (commands in A).
2. B: identify the decoder, then the CPU table. Record `YouTube stats for nerds` and
   `chrome://media-internals` lines, `top -H`, `sample`.
3. C: `hw.lcd.vsync` 48, 72, 120 against the default: gap p50/p90 and emu CPU.
4. D: the same video under synthetic host load, emu started from Terminal vs the agent shell.
5. Only then E's gating check (the goldfish component listing and stock's decoder).

Publish nothing from these runs unless the quiet-host protocol passes
(`python3 -I scripts/bench/summarize.py check <result.json>`, `docs/research/bench-protocol.md`);
the HUD's "jank" readout is not a benchmark row.

## Sources

- Code and docs in this repo (paths above), read at `40f21876`.
- [ExoPlayer #10622][exo]: names of the goldfish H.264 decoder by Android version.
- [goldfish commit b9a2ba9][b9a2ba9]: host H.264 enabled, host VP8/VP9 entries removed from the XML, the
  `qemu.mediaprofile.video` property removed.
- [goldfish-opengl history][gfopengl] (changes 1a27438, 5e51291, b47d477 as search results only;
  the `GoldfishMediaTransport` and host-render facts are from those titles and snippets and
  must be re-read in the source before implementing E).
- [`goldfish_address_space` driver patch][asdriver].
- [goffmpeg #136][goffmpeg]: a seek bug reported on `c2.goldfish.h264.decoder`.

[exo]: https://github.com/google/ExoPlayer/issues/10622
[b9a2ba9]: https://android.googlesource.com/device/generic/goldfish/+/b9a2ba9%5E!/
[gfopengl]: https://android.googlesource.com/device/generic/goldfish-opengl/+/1a27438%5E!/
[asdriver]: https://lkml.iu.edu/hypermail/linux/kernel/1901.0/01363.html
[goffmpeg]: https://github.com/belluikit/goffmpeg/issues/136
