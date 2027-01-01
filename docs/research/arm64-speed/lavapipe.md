# What lavapipe's drawing costs on arm64 (#4700, #355)

One lane of the arm64 speed campaign: Android's kind of drawing on simee's lavapipe, on an arm64 Linux host with no GPU,
apart from the guest.

The first run (`-14`) is below and is kept as it was measured; the runs on `lavapipe-26.2.8-15` (the release with NEON color packing,
auto-mobile-oss/mesa#22) are in "Vector width on -15" and "Which layers miss the texture-only path". Measured 2027-01-01,
[run 53094722306](https://github.com/auto-mobile-oss/simee/actions/runs/53094722306): `lavapipe-26.2.8-14` (the
release `main` pins), two `ubuntu-24.04-arm` runners, each Neoverse N2 with 4 CPUs, 4 rounds on each. **Hosted runners are shared, so
no number here is publishable, and a ratio compares two settings inside one job.** The tables are runner 1's. Runner 2's default
frame times are within 4 % of them. Every table is from that run unless it names another.

## Short answer

- **Shading is the cost.** With the fragment shaders off, a full-screen composition takes 0.9 ms instead of 63.6 (on `-14`).
- **All four rasterizer threads is the right number**, also when four other threads are busy. Fewer threads make every frame
  longer and save no CPU time.
- **Next to four busy threads a frame takes 2.3 to 2.7 times as long**, and up to 3.6 times for frames under 3 ms (1080 wide).
- **On `-14`, 256-bit vectors drew the same pictures 13 to 43 % faster in six of nine workloads. On `-15` the gain is mostly gone**: 13 to 14 %
  for the compositor, 8 to 9 % for the stretch effect, 3 to 4 % for images and masks, and three workloads are slower by 2 to 9 %
  (solid fills, glyphs, solid color layers). Three runners agree within 0.02. As the reading of `lp_bld_conv.c` suggested, #22's
  packing is the cost wide vectors were avoiding. See "Vector width on -15".
- **Three kinds of layer draw on the fast texture path; the rest cost 10 to 17 times as much.** A layer with a plane alpha
  below 1, a solid color layer and a YUV layer go through `compositor.frag`, at 42 ms for the bench's four layers against 3 ms.
  Blending by a constant alpha with the texture shader (3.6 ms) and a solid color from push constants (0.5 ms) stay on the fast
  path, so those two can be fixed in gfxstream. A shader that multiplies the texture by an alpha does not, whether the alpha is in the
  uniform block or in push constants (37 ms): that one is in lavapipe. See "Which layers miss the texture-only path".
- **mesa#23 (stencil buffers and `noperspective` inputs on the linear path) is 2.3 to 3.3 times faster on the draws it targets and exact**
  (`image-android` 57 to 25 ms, `stretch-android` 70 to 22 ms at 1080x2400), and neutral elsewhere. **On the emulator path nothing shows**:
  the rasterizer threads are about 1 % of the host's samples, and frame times of Settings and the launcher are the same within the noise. It
  has been merged; `lavapipe-26.2.8-16` ships it. See "Stencil buffers and noperspective inputs".
- **Where the time goes inside the driver was not measured**: the `perf` step failed on both runners and is removed (below).

## How

`lavapipe-arm-draw.yml` runs `scripts/bench/lavapipe-arm-draw.sh`: the Mesa fork's `quadbench` (commit `06c7d7d5d`) draws nine workloads at
1080x2400 and 540x960 under each setting, in a different order every other round, and compares the last picture with the
default's, byte for byte. A cell is the median over four rounds of a run's median frame, submit to fence. `busy4` runs four
shell loops beside the drawing, in the place of a guest's four vCPU threads.

| Workload | What it draws |
|---|---|
| `compositor` | full-screen layers and a translucent one with gfxstream's general composition shader |
| `texture` | the same with a shader that only reads a texture, which gfxstream uses for opaque layers (auto-mobile-oss/gfxstream#6) |
| `solid`, `round` | 150 fills, 150 rounded rectangles |
| `image`, `mask` | 150 scaled images, 150 scaled 8-bit masks, as Skia draws them |
| `glyph` | 4,000 glyphs |
| `stretch`, `blur` | Android's overscroll stretch, and one pass of its background blur |
| `layer-alpha`, `layer-alpha-push` | the composition with a shader that multiplies the texture by the layer's alpha, from the uniform block and from push constants (`scripts/bench/lavapipe-shaders/`) |
| `layer-fade` | the texture-only shader with `CONSTANT_ALPHA` blend factors, for a plane alpha |
| `layer-solid`, `layer-solid-push` | a solid color layer: `alpha * color` from the uniform block, and a color from push constants |

## What each workload costs

Default settings (4 threads, 128-bit vectors), ms a frame:

| | compositor | texture | solid | round | image | glyph | mask | stretch | blur |
|---|---|---|---|---|---|---|---|---|---|
| 1080x2400 | 63.6 | 2.9 | 10.0 | 2.6 | 28.7 | 6.7 | 27.0 | 25.9 | 66.3 |
| 540x960 | 12.9 | 0.7 | 2.9 | 0.9 | 6.3 | 3.3 | 6.0 | 5.8 | 13.3 |
| ratio (5.0 times the pixels) | 4.9 | 4.3 | 3.4 | 3.1 | 4.6 | 2.0 | 4.5 | 4.5 | 5.0 |

- **`compositor` costs 22 times `texture`** for the same layers. gfxstream keeps the general shader for translucent, solid color, YUV and
  masked layers, so each of those costs far more than an opaque one.
- **The smaller screen pays off in full where shading is the cost**, and least for glyphs, part of whose cost is per glyph.

## Rasterizer threads

1080x2400, ms a frame; lavapipe's default is one thread for each CPU, four here:

| | compositor | texture | solid | round | image | glyph | mask | stretch | blur |
|---|---|---|---|---|---|---|---|---|---|
| 4 threads | 63.6 | 2.9 | 10.0 | 2.6 | 28.7 | 6.7 | 27.0 | 25.9 | 66.3 |
| 3 | 84.6 | 3.8 | 13.1 | 3.4 | 38.0 | 8.4 | 35.8 | 34.3 | 87.9 |
| 2 | 126.6 | 5.7 | 19.4 | 4.9 | 56.8 | 11.6 | 53.4 | 51.2 | 131.5 |
| 1 | 250.7 | 10.1 | 37.8 | 8.6 | 111.3 | 20.1 | 105.1 | 100.2 | 254.5 |
| **4 busy threads beside:** 4 threads | 152 | 10.5 | 26.0 | 9.0 | 71.0 | 16.0 | 65.5 | 63.0 | 149 |
| 3 | 170 | 11.2 | 28.5 | 9.5 | 79.0 | 19.0 | 74.0 | 73.0 | 177 |
| 2 | 254 | 13.5 | 40.0 | 11.0 | 115 | 22.5 | 108 | 104 | 258 |
| 1 | 255 | 10.7 | 37.9 | 12.9 | 143 | 39.2 | 106 | 101 | 331 |

- **Alone, drawing scales almost with the threads**: 3.8 to 3.9 times faster on four than on one for the long frames, 3.0 to 3.5 for
  `texture`, `round` and `glyph`.
- **The CPU time is almost the same for every thread count** (`compositor` 11.1 to 11.3 s a run), busy or not. So fewer threads
  give a guest's vCPUs nothing back over a frame; they only spread the same work over a longer one.
- **Beside busy threads four is still best**, 5 % to 20 % ahead of three at 1080 wide on both runners. At 540 the differences for frames under
  5 ms are within the noise.
- **One thread beside busy ones is erratic**: rounds of the same workload differ by up to two times (`blur` 254 to 525 ms).
- **The slowdown is more than a fair share.** Four drawing threads beside four busy ones should get half the CPU and take twice as long.
  They take 2.3 to 2.7 times as long, because a frame is done only when its last thread is.
- **Not measured:** what the busy threads lost, and whether real vCPU threads, which sleep and wake, behave as the loops do.

## Vector width on -14

`LP_NATIVE_VECTOR_WIDTH=256`, against the default of 128 on this CPU, whose registers are 128 bits wide, on `lavapipe-26.2.8-14`. Every picture was the
default's, byte for byte.

| | compositor | texture | solid | round | image | glyph | mask | stretch | blur |
|---|---|---|---|---|---|---|---|---|---|
| 1080x2400, ms | 36.3 | 2.9 | 5.8 | 2.6 | 22.7 | 5.8 | 21.3 | 19.2 | 66.1 |
| against the default | 0.57 | 1.00 | 0.59 | 1.00 | 0.79 | 0.87 | 0.79 | 0.74 | 1.00 |
| 540x960, against the default | 0.57 | 1.00 | 0.61 | 0.99 | 0.79 | 0.95 | 0.79 | 0.74 | 1.00 |

## Vector width on -15

Measured 2027-01-01, [run 53128821818](https://github.com/auto-mobile-oss/simee/actions/runs/53128821818): `lavapipe-26.2.8-15`, three
`ubuntu-24.04-arm` runners (Neoverse N2, 4 CPUs), 4 rounds each, `LP_NATIVE_VECTOR_WIDTH=256` against the default 128 (`-f configs=vec256`).
Rounds 1 and 3 ran the default first, 2 and 4 the wide config first. The two orders differ by at most 0.02 in every cell but one
(0.11, `texture` at 540 on one runner, whose frames are 0.7 ms), and the three runners differ by at most 0.01, so each cell is the range over
runners of the median of all four rounds. Every picture was the default's, byte for byte.

| ratio, 256 over 128 (below 1 is faster) | compositor | texture | solid | round | image | glyph | mask | stretch | blur | layer-alpha | layer-solid |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 1080x2400 | 0.86 to 0.87 | 0.99 to 1.00 | 1.03 | 1.00 to 1.01 | 0.96 | 1.02 to 1.03 | 0.97 | 0.91 to 0.92 | 1.00 | 0.86 | 1.08 to 1.09 |
| 540x960 | 0.86 to 0.87 | 0.99 to 1.00 | 1.03 to 1.04 | 1.01 to 1.02 | 0.97 | 1.04 | 0.98 | 0.92 to 0.93 | 1.00 | 0.86 | 1.08 to 1.09 |
| default, ms (1080, runner 1) | 42.1 | 3.0 | 5.7 | 2.7 | 23.7 | 5.8 | 22.0 | 21.1 | 67.0 | 37.2 | 8.3 |
| CPU s a run, 128 to 256 (1080, runner 1) | 7.5 to 6.5 | 1.4 to 1.4 | 1.5 to 1.5 | 0.7 to 0.7 | 4.3 to 4.2 | 1.2 to 1.2 | 4.0 to 3.9 | 3.9 to 3.6 | 12.6 to 12.5 | 6.6 to 5.7 | 1.5 to 1.7 |

- **Wide vectors no longer pay.** The best cell is 0.86 (`compositor`), against 0.57 on `-14`. `solid` went from 0.59 to 1.03.
- **The three that don't gain, and what they lose:** `texture`, `round` and `blur` are within 2 % of the default (`blur` exactly 1.00), in both orders,
  so they lose nothing. The ones that lose are other: `solid` 3 to 4 %, `glyph` 2 to 4 % and `layer-solid` 8 to 9 % slower, with a little more CPU
  (`layer-solid` 1.5 to 1.7 s).
- **`-15` alone is the bigger win.** Different runs on different days, and runners differ, so this is a hint and not a result: the default
  frames went from 63.6 to 42.1 ms (`compositor`), 10.0 to 5.7 (`solid`), 28.7 to 23.7 (`image`), 27.0 to 22.0 (`mask`) and 25.9 to 21.1 ms
  (`stretch`) against the `-14` tables below. `blur` (66 ms) and `texture` did not move.
- **What follows:** there is nothing to switch. The one case left, a 13 % gain on the compositor with a 3 to 9 % loss on fills and
  glyphs, is not worth an environment variable by itself. A NEON path for 8 lanes is not worth trying on this evidence.

## Stencil buffers and noperspective inputs: auto-mobile-oss/mesa#23

What was measured: the Linux arm64 build of [mesa run 53121614093](https://github.com/auto-mobile-oss/mesa/actions/runs/53121614093) (the
`lavapipe` workflow on pull request #23, event `pull_request`, conclusion success), against `lavapipe-26.2.8-15` as the base in the same job.
Checked before use: the run's head is `5dc44de`, a merge of it into `b4d1fbba5`, which is exactly the `lavapipe-26.2.8-15` tag (`BUILD-INFO.json`
of the build says commit `57cf41c66`, that merge); `5dc44de` is two commits over the tag (the driver change and a bench commit); the
archive's SHA-256 matches its `.sha256`. It is used in the workflow run only (`new_run`, `lavapipe_run`), downloaded from the run and pinned nowhere.
**#23 has since been merged** (11:34 UTC), and `lavapipe-26.2.8-16` is the tag plus that one commit, so what is measured here is what `-16` ships.

### Drawing alone

[Run 53141602044](https://github.com/auto-mobile-oss/simee/actions/runs/53141602044), three `ubuntu-24.04-arm` runners, 4 rounds,
`mesa_ref` `5dc44de` for the bench (its `quadbench` has `--stencil`). Rounds alternate which build draws first; the two orders and the three
runners each differ by at most 0.02 except where noted. New over base (below 1 is faster), ms a frame of the base:

| workload (what it draws) | 1080x2400 base ms | 1080x2400 | 540x960 |
|---|---|---|---|
| the nine of the earlier runs, `compositor` to `blur` | 0.5 to 66 | 0.99 to 1.01 | 0.98 to 1.02 |
| `image-stencil`: images, a stencil buffer nothing tests | 58.7 | 0.41 to 0.42 | 0.42 to 0.44 |
| `glyph-stencil` | 10.7 | 0.61 to 0.64 | 0.69 to 0.70 |
| `solid-stencil` | 12.2 | 0.90 to 0.92 | 0.82 to 0.83 |
| `round-stencil` | 4.1 | 0.76 to 0.77 | 0.68 to 0.69 |
| `image-np`: `noperspective` inputs | 55.4 | 0.42 to 0.43 | 0.45 |
| `mask-np` | 54.9 | 0.40 | 0.42 to 0.43 |
| `stretch-np` | 67.1 | 0.30 to 0.31 | 0.32 to 0.34 |
| `image-android`: both, as Skia draws an image in an app window | 57.3 | 0.42 to 0.43 | 0.43 to 0.44 |
| `stretch-android` | 69.7 | 0.30 to 0.32 | 0.32 to 0.33 |

- **Nothing that already had its fast path moves** (the first row, and `layer-*`): the change is neutral where no stencil buffer or
  `noperspective` input is in play. CPU time follows the frame: `image-android` 10.1 s to 4.5 s a run, `stretch-android` 12.3 s to 4.1 s.
- **With either blocker, the base falls off the fast path** (`image-stencil` 58.7 ms against `image` 23.6 without a stencil buffer), and the new build
  is back at 24.9, within 5 % of no stencil buffer. `image-np` and `mask-np` are 55 ms in the base for the same reason.
- **The pictures are the plain ones with the new build, and not with the base.** Against the same draw without a stencil buffer or
  `noperspective`: new max difference 0 in every one of 36 cells; base max difference up to 129 for images, 83 to 185 for the stretch effect and
  up to 255 for glyphs, at 0.006 to 0.19 % of bytes (the release clips to the target when there is a stencil buffer and moves samples, as the
  bench's own comments say). With `noperspective` alone the base is within 1 of the right picture. So the new build is the more exact one.
- **`LP_PERF=no_rast_linear,no_solid` takes the new build back to the base's cost or worse** (2.2 to 3.3 times slower for the `-android` cases), so the
  whole gain is the fast path.
- Not measured here: the dEQP groups (the mesa run's `check` jobs passed on both architectures; what they cover is that repository's), and shader compile time and memory, which the
  change does not touch (it changes which path a draw takes, not the shaders).

### On the emulator path

[Run 53142527673](https://github.com/auto-mobile-oss/simee/actions/runs/53142527673) of `soft-arm-boot.yml`: four `ubuntu-24.04-arm` runners,
each booting twice, `EMU_ARM_TRANSLATE=1`, `EMU_ARM_NATIVE=0`, 4 vCPUs, `apps=1` with `apps_script=scripts/soft-arm-frames.sh` (new in this
branch: a lighter run than `soft-arm-apps.sh`: the guest's rendering facts, then 20 swipes in Settings and 20 on the launcher, with the
framework's frame statistics after a warm-up scroll) and `lavapipe_run=53121614093`. Runners `a` and `c` boot the base first, `b` and `d` the new
build first. **Both boots use the unstripped library** of their build (the release's symbols archive, and the mesa run's symbols artifact, whose `.text`
is byte for byte the stripped build's, checked locally), so the host profile names the driver's functions; the only difference is the code. Every
boot's `libvulkan_lvp.so` SHA-256 is in `results.txt` of the run's artifacts. Guest: Android 36, 720x1280 at 320 dpi.

What the guest draws app windows with (`GUEST` lines of every boot): `debug.hwui.renderer=skiavk`, `dumpsys gfxinfo` says `Pipeline=Skia (Vulkan)`
for both Settings and the launcher, and SurfaceFlinger's RenderEngine is Vulkan (Ganesh). So app windows and the compositor's client target are Skia's
Vulkan draws, which gfxstream sends to the host's lavapipe.

Frame statistics of 20 swipes (`dumpsys gfxinfo`), base then new, ms at the 50th and 90th percentile, share of janky frames, frames rendered.
Runners differ: `b` is about 1.7 times as fast a machine as the others (boot 141 s against 225 to 251 s), so compare within a row.

| runner (order) | Settings, base | Settings, new | Launcher, base | Launcher, new |
|---|---|---|---|---|
| a (base first) | 73 / 101, 95 %, 184 | 73 / 113, 90 %, 175 | 57 / 109, 94 %, 187 | 73 / 150, 95 %, 110 |
| b (new first) | 44 / 65, 56 %, 264 | 46 / 69, 59 %, 252 | 44 / 81, 93 %, 188 | 44 / 81, 89 %, 184 |
| c (base first) | 81 / 117, 96 %, 169 | 85 / 109, 96 %, 161 | 57 / 121, 96 %, 169 | 73 / 133, 99 %, 94 |
| d (new first) | 81 / 117, 93 %, 172 | 81 / 113, 96 %, 166 | 57 / 109, 97 %, 171 | 57 / 105, 95 %, 154 |

- **No change that the runs can show.** Settings is the same within the noise in all four (the 50th percentile 73, 44, 81, 81 against 73, 46, 85, 81).
  The launcher is worse with the new build on the two runners that booted it second (`a`, `c`: 73 ms against 57, and 110 and 94 frames against 187
  and 169) and the same on the two that booted it first (`b`, `d`). That points at the order (the second boot of a runner, 4 to 8 minutes
  after the first) and not the build; it was not separated further. Percentiles are coarse: the framework buckets frame times, and 150 ms is its last.
- **Drawing is about 1 % of the host's time here.** In the host profile of the apps phase (`perf-apps.txt`, 49 Hz, all CPUs) the `llvmpipe-N`
  threads are 0.70 to 0.90 % of the samples in all eight boots, the vCPU threads 49 to 73 % and idle 25 to 49 %. A change of 40 to 70 % in
  a part of 1 % cannot show in frame times.
- **The linear scanline paths already run in app windows, in both builds.** The named symbols of the llvmpipe threads (`perf-apps-lavapipe.txt`)
  are mostly the linear path's (`fetch_exact`, `fetch_tint_mask`, `fetch_memcpy_bgra`, `lp_fill_rows`, `lp_fs_linear_run`), 43 to 52 % of the
  rasterizer threads' samples in every boot, base or new, and the rest is generated shader code. The base does not run `fetch_tint_mask` or `fetch_exact` for a
  draw with a stencil buffer or `noperspective` inputs (mesa#23's finding, and `image-stencil` above), so **some of the draws of app windows on this
  path had neither blocker**, or were not images. Which ones is not known.
- **Whether a stencil buffer is attached, and whether the inputs are `noperspective`, was not observed** on this path: the release build prints
  nothing of it, and a probe build is a Mesa change, which this lane does not make. What is known: Skia's Vulkan renderer draws the windows (above),
  and gfxstream hands its SPIR-V and render passes to the host driver as they are, so the host sees the same shaders and attachments as a guest driver does
  in a container, where mesa#23 measured 92 to 98 % of the drawn area in framebuffers with a stencil buffer. That is an inference. The one check the data gives
  contradicts "all of it": both builds run the linear image paths.
- **So mesa#23 matters here as the drawing alone says, and not more**: up to 0.3 to 0.4 times the time of an image, mask or stretch draw with either
  blocker, of a part that is 1 % of the host's time at 720x1280. A guest that draws more (a larger screen, more windows, a scroll with animated content) or a host
  with fewer guest vCPUs to spare would move more of it. The frame cost on this path is the guest's CPU, as the app-start lane found.

## Which layers miss the texture-only path

Host composition is gfxstream's `CompositorVk` (fork branch `simee`, `host/vulkan/compositor_vk.cpp`). It draws each layer of a
composition request as one quad into one color attachment. **No layer has a stencil buffer**: the render pass has a color attachment
only (stencil load and store `DONT_CARE`, no depth or stencil image), so the stencil cause of auto-mobile-oss/mesa#23 does not apply to
composition. Every layer is sampled with `LINEAR` min and mag filters and `CLAMP_TO_EDGE`, so none takes llvmpipe's `blit_rgba` path
(that wants `NEAREST`); all go through the general scanline sampler, which is what `texture` measures. The fork's matchers are in
`lp_state_fs_analysis.c` and `lp_state_fs_linear.c` of `auto-mobile-oss/mesa` (MIT).

What gfxstream decides (`buildCompositionVk`, from gfxstream#6): a layer gets the texture-only shader when its composition type is
`HWC2_COMPOSITION_DEVICE`, its plane alpha is exactly 1.0 and its image is not YUV; it also gets the blend-free pipeline when its blend
mode is `NONE`. The scale, crop and rotation (`transform`) change only the vertex and texcoord matrices, so they never change the
shader.

| Layer | Composition type | Format | Scaling | Blend | Stencil | Shader | 1080x2400, 4 layers |
|---|---|---|---|---|---|---|---|
| opaque app window, wallpaper, launcher | device, alpha 1 | RGBA8 | 1:1 or any crop, bilinear | none | none | texture-only, no blend | 3 ms (`texture`, with blending on) |
| translucent layer (status bar, IME, popup), premultiplied | device, alpha 1 | RGBA8 | as above | `ONE`, `1 - src.a` | none | texture-only | 3 ms |
| **fading layer: plane alpha below 1** (window animation, dim) | device, alpha < 1 | RGBA8 | as above | premultiplied | none | **`compositor.frag`** | **42 ms** (`compositor`) |
| **solid color layer** (background color, dim) | solid color | none (1x1 stand-in, color from the uniform block) | to the display frame | premultiplied | none | **`compositor.frag`** | **8.3 ms**, a fill of the whole screen |
| **YUV layer** (video, camera) | device | a YUV format with its own sampler conversion | as above | as above | none | **`compositor.frag`**, with the conversion | not measured: quadbench has no YUV |
| screen mask (round or cut-out display), drawn by `drawScreenMask` | device, drawn as an image | RGBA8 | 1:1 | alpha blending | none | `compositor.frag` | not measured; a single layer |

- **Which of these SurfaceFlinger sends in a real session was not measured.** The table is from the code. Expect the first two rows in every frame,
  the guest's client-composition target among them (a device layer); fading layers for an animation's length; solid color and YUV layers rarely. What the guest's hardware composer sends per frame would take a counter in
  gfxstream's `buildCompositionVk` (a log line per layer kind), which this lane does not change.
- **Cost of the misses.** A frame in quadbench is three opaque layers and one translucent one, all drawn with the same shader: 42 ms with
  `compositor.frag` against 3 ms with the texture-only one. So a fading layer costs about 10 ms at 1080x2400, most of a 16.7 ms frame on
  four idle threads, and a solid color layer 8 ms, while the same layer on the fast path costs under 1 ms.

What each kind could cost instead, same runs ([run 53131874175](https://github.com/auto-mobile-oss/simee/actions/runs/53131874175),
`lavapipe-26.2.8-15`, three runners agreeing within 8 % in every cell; `no-linear` is `LP_PERF=no_rast_linear,no_solid`, which turns the
scanline paths off: a ratio near 1 means the draw never used them):

| 1080x2400, ms a frame | default | with the fast paths off | on the fast path? |
|---|---|---|---|
| `texture`: texture-only shader (fading layers today do not use it) | 2.9 | 12.2 times | yes |
| `compositor`: gfxstream's general shader | 42.1 | 0.99 times | **no** |
| `layer-alpha`: texture times the layer's alpha, from the uniform block, no branch, no color transform | 37.3 | 1.00 times | **no** |
| `layer-alpha-push`: the same alpha from push constants | 37.0 | 1.01 times | **no** |
| `layer-fade`: the texture-only shader and the blend factors `CONSTANT_ALPHA`, `1 - CONSTANT_ALPHA` | 3.6 | 10.4 times | **yes** |
| `layer-solid`: `alpha * color` from the uniform block | 8.3 | 1.03 times | **no** |
| `layer-solid-push`: the color from push constants | 0.5 | 16.5 times | **yes** |

At 540x960 the same draws take 0.7, 8.6, 7.6, 7.5, 0.8, 1.7 and 0.2 ms, with the same paths. The pictures of `compositor` and `layer-alpha`
equal `texture`'s byte for byte at both sizes (alpha is 1 in the bench).

- **What is in gfxstream's reach** (nothing here is changed by this lane; it is one issue for the gfxstream lane):
  - *A plane-alpha layer* can use the texture-only shader and `CONSTANT_ALPHA` blending, 12 times cheaper. It is exact where the layer's pixels
    are opaque (an opaque window fading, the common case): premultiplied source color `c` with alpha `a` wants `c * alpha + dst * (1 - a * alpha)`, and
    the blend gives `c * alpha + dst * (1 - alpha)`. Where a pixel of a translucent layer has `a < 1`, the result is a little too dark. Whether that
    may ship is the owner's call, and it needs a picture test with translucent pixels, which this bench does not have.
  - *A solid color layer* can be a shader that takes its color from push constants (`push3.frag`'s shape), 17 times cheaper, or a clear of the
    scissored area.
  - *A YUV layer* has to convert; nothing to gain in this lane.
- **What is in lavapipe's** (put here and not fixed, by the scope of this lane): the fork's matchers accept a texture copy, the stretch effect,
  the blur and Android's color filter, by shape, and a general "texture times a value" shader takes none of them, with the alpha in the uniform
  block or in push constants alike. Two causes are visible in the code and only one is checked. *Checked:* `lp_linear.c` converts the whole
  constant buffer ("All of the constant buffer is converted, whatever the shader reads") and refuses one of more than `LP_MAX_LINEAR_CONSTANTS * 4`
  = 64 floats or with any value outside [0, 1]; gfxstream's uniform block is 68 floats (three 4x4 matrices, `mode`, `alpha`, `color`) and its
  matrices hold negative numbers, so a shader that reads it never qualifies. *Not found:* why the push-constant version, whose block is 8 floats
  in [0, 1] under the bench, misses too. `LP_DEBUG=linear,linear2` prints nothing about it in the release build (the run's step for this is in the
  job summary and is empty), so finding it needs a build of the fork with the analysis logging why it refuses a shader. Whoever owns the
  matchers should start with `layer-alpha-push` (`scripts/bench/lavapipe-shaders/alpha_push.frag`).

## Where the time goes

`LP_PERF` switches, 1080x2400, ms a frame:

| | compositor | texture | solid | round | image | glyph | mask | stretch | blur |
|---|---|---|---|---|---|---|---|---|---|
| default | 63.6 | 2.9 | 10.0 | 2.6 | 28.7 | 6.7 | 27.0 | 25.9 | 66.3 |
| fragment shaders off (`no_shade`) | 0.9 | 0.9 | 2.6 | 2.6 | 5.0 | 3.4 | 4.9 | 5.4 | 1.2 |
| so, shading | 99 % | 68 % | 73 % | 0 % | 83 % | 49 % | 82 % | 79 % | 98 % |
| fast paths off (`no_rast_linear,no_solid`) | 63.4 | 57.0 | 67.5 | 24.6 | 89.6 | 13.1 | 89.0 | 99.7 | 257.5 |
| so, the fast paths save | 1.0x | 19.6x | 6.8x | 9.3x | 3.1x | 1.9x | 3.3x | 3.8x | 3.9x |

- "Shading" here is everything `no_shade` skips: reading textures, the arithmetic, packing and blending the colors. The run cannot split it further.
- **The fork's linear and solid paths already carry eight of nine workloads.** `compositor` takes none of them.
- **`round` runs no fragment shader at all**: its picture is the same without them at 1080 wide.
- With the fast paths off, `round`, `image`, `mask` and, at 1080 only, `stretch` differ from the default picture. The run does not
  say by how much.
- **The images here are a best case.** They match the linear path; the description of auto-mobile-oss/mesa#23 (open) reports that in simee's containers no
  app's images did, for a stencil buffer and `noperspective` inputs.

**No `perf` data, and the step is removed.** `lavapipe-arm-profile.sh` stopped at its first report on both runners (`exit code 1`); the
script discarded `perf`'s error output, so the cause was not recorded. The Mesa fork's owner has per-function profiles on Neoverse N2, so the
script and the workflow's profile step are gone and the workflow downloads no symbols archive. It is in the git history if needed.

## Shader cache

One frame in a new process, seconds, with an empty cache and then with the one that run filled (one run of each, not a median):

| | compositor | texture | solid | round | image | glyph | mask | stretch | blur |
|---|---|---|---|---|---|---|---|---|---|
| 1080x2400, empty | 0.24 | 0.23 | 0.17 | 0.17 | 0.29 | 0.19 | 0.28 | 0.30 | 0.48 |
| 1080x2400, filled | 0.15 | 0.14 | 0.07 | 0.07 | 0.17 | 0.08 | 0.16 | 0.17 | 0.37 |
| 540x960, empty | 0.15 | 0.14 | 0.13 | 0.13 | 0.17 | 0.15 | 0.17 | 0.19 | 0.21 |
| 540x960, filled | 0.05 | 0.05 | 0.04 | 0.04 | 0.06 | 0.04 | 0.06 | 0.06 | 0.10 |

The cache saves 0.09 to 0.13 s for the 17 to 20 files one pipeline leaves, whatever the screen's size. It matters for the first
frame with a new shader and not for steady drawing. How many pipelines an app's first frame needs was not measured.

## What to do next

Ranked by expected gain on drawing time (on lavapipe; drawing was about 1 % of the host's samples in the app runs of
[the app start lane](https://github.com/auto-mobile-oss/simee/pull/6510), so it shows in scrolling and animation and not in app starts).

1. **Plane-alpha layers on the texture-only shader with constant-alpha blending** (gfxstream): 42 to 3.6 ms for a full-screen composition that contains
   one, 12 times, for the length of each animation. Needs a count of how often SurfaceFlinger sends one, and a picture test for translucent pixels.
2. **Solid color layers from push constants** (gfxstream): 8.3 to 0.5 ms a layer. Rare, so lower.
3. **A "texture times a value" path in llvmpipe's matchers** (lavapipe): the same 10 times for any shader of that shape, with no gfxstream change;
   first find why `layer-alpha-push` misses. Then the same might hold for Skia's `texture * coverage` with a uniform.
4. **Ship `-16` (mesa#23)**: measured, exact, free where it does not apply; on the emulator path it shows nothing at 720x1280 (drawing is 1 % of the host's time), so it
   is for larger screens and containers. A probe of which app-window draws still miss the linear path would say what is left of the 2.4 times (`image`) the paths give.
5. **`blur`** (66 ms, the same as `-14`, unchanged by vector width): already on a fast path; it needs a per-function profile from the fork's owner.
6. **Priority rather than thread count** against busy vCPUs: up to the 2.3 to 2.7 times of a busy host, taken from the guest.
7. **Not worth doing:** 256-bit vectors on `-15` (see above), fewer rasterizer threads, a shader cache for steady drawing.
