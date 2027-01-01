# What lavapipe's drawing costs on arm64 (#4700, #355)

One lane of the arm64 speed campaign: Android's kind of drawing on simee's lavapipe, on an arm64 Linux host with no GPU,
apart from the guest.

Measured 2027-01-01, [run 53094722306](https://github.com/auto-mobile-oss/simee/actions/runs/53094722306): `lavapipe-26.2.8-14` (the
release `main` pins), two `ubuntu-24.04-arm` runners, each Neoverse N2 with 4 CPUs, 4 rounds on each. **Hosted runners are shared, so
no number here is publishable, and a ratio compares two settings inside one job.** The tables are runner 1's. Runner 2's default
frame times are within 4 % of them. Every table is from that run.

## Short answer

- **Shading is the cost.** With the fragment shaders off, a full-screen composition takes 0.9 ms instead of 63.6.
- **All four rasterizer threads is the right number**, also when four other threads are busy. Fewer threads make every frame
  longer and save no CPU time.
- **Next to four busy threads a frame takes 2.3 to 2.7 times as long**, and up to 3.6 times for frames under 3 ms (1080 wide).
- **256-bit vectors draw the same pictures in 13 % to 43 % less time** for six of nine workloads, and no slower for the other three.
  Much of that may be the cost auto-mobile-oss/mesa#22 already takes; it has to be measured again on top of it.
- **Where the time goes inside the driver was not measured**: the `perf` step failed on both runners.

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

## Vector width

`LP_NATIVE_VECTOR_WIDTH=256`, against the default of 128 on this CPU, whose registers are 128 bits wide. Every picture was the
default's, byte for byte.

| | compositor | texture | solid | round | image | glyph | mask | stretch | blur |
|---|---|---|---|---|---|---|---|---|---|
| 1080x2400, ms | 36.3 | 2.9 | 5.8 | 2.6 | 22.7 | 5.8 | 21.3 | 19.2 | 66.1 |
| against the default | 0.57 | 1.00 | 0.59 | 1.00 | 0.79 | 0.87 | 0.79 | 0.74 | 1.00 |
| 540x960, against the default | 0.57 | 1.00 | 0.61 | 0.99 | 0.79 | 0.95 | 0.79 | 0.74 | 1.00 |

The CPU time falls with the frame (`compositor` 11.3 to 6.5 s), and both runners agree within 0.02. The rounds of one setting differ by
1 % or so, so this is no noise.

**What mesa#22 already takes.** In `-14`, arm64 code packs shaded colors to 8 bits one element at a time through the stack.
auto-mobile-oss/mesa#22 (merged, in `lavapipe-26.2.8-15`, pinned by #6546, which is still open) packs them with NEON: 44 % less raster CPU for
the launcher and for Settings in simee's containers, by its own run
[53111241583](https://github.com/auto-mobile-oss/simee/actions/runs/53111241583). This run is from before it. Its fast path is for 4-lane vectors
only, so 256-bit vectors would not use it: **the two gains probably do not add**, and wide vectors on `-15` could even lose. That
it is the same cost is an inference from the similar size and from the code; nothing here proves it.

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

**No `perf` data.** `lavapipe-arm-profile.sh` stopped at its first report on both runners (`exit code 1`), and `profile.md` has one
heading and no samples. The script discards `perf`'s error output, so the cause is not recorded. `soft-arm-boot.yml`, where `perf` works on
the same runners, installs `linux-tools-$(uname -r)` and lowers `kernel.perf_event_paranoid`; this workflow does neither.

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

Ranked by expected gain. The gains are of drawing time on lavapipe; drawing was about 1 % of the host's samples in the app runs of
[the app start lane](https://github.com/auto-mobile-oss/simee/pull/6510), so they show in scrolling and animation, not in app starts.

1. **Ship `lavapipe-26.2.8-15` (#6546) and run this workflow against it** (`-f lavapipe_tag=lavapipe-26.2.8-15`). Expected: 44 % less raster CPU, as
   in containers; here probably mostly `compositor`, `solid`, `image`, `mask` and `stretch`. Every item below should be judged against `-15`.
2. **256-bit vectors on `-15`.** At most 43 % (`compositor`), 41 % (`solid`), 26 % (`stretch`), 21 % (`image`, `mask`), and possibly nothing after #22. It is one
   environment variable, and the same run answers it. If wide vectors still win, a NEON path for 8 lanes is the next thing to try.
3. **Get Android's own images onto the linear path** (auto-mobile-oss/mesa#23). At most the 3.1 times `image` shows; its gain in Android has not been measured.
4. **A fast path for composing translucent and solid color layers.** `texture` shows up to 22 times for a layer that qualifies. First count how many
   layers in a real session still use the general shader.
5. **`blur`**, as slow as `compositor`, already on a fast path and not helped by wide vectors. It needs the profile first.
6. **Repair the `perf` step** as above and keep its error output. Items 4 and 5 depend on it.
7. **Priority rather than thread count** against busy vCPUs: up to the 2.3 to 2.7 times of a busy host, taken from the guest.
   Needs a guest, not loops.

Do not lower `LP_NUM_THREADS`: it lost in every long-frame workload, free and busy.
