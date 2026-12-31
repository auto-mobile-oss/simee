# A reflection skybox for High: HDR environment cube maps and prefiltered reflections

Issue #2668, under the High-tier epic #2666. Related: #1378 (environment effects), #1530 (the
blurred backdrop), #2667 (ray tracing for High), #2638 (the scene crate). This is the
`docs/research/environment-maps.md` the issue's "Done when" names.

**Summary.** High gets one HDR cube map per environment: 256x256 per face, `Rgba16Float`, six
mips (256 down to 8), captured on the GPU from the presets' existing WGSL and prefiltered with GGX
importance sampling into one perceptual roughness per mip. It holds only the part of the world that
is static and wider than a texel. The sun's disk and halo, the two lamps and the animated parts
(the city's cars, the highway's flicker and oncoming lights) stay analytic and are added on top, as
they are today. Diffuse light comes from L2 spherical harmonics projected from the 32x32 mip on the
GPU, and the split-sum's BRDF term from Karis's analytic fit, so High binds one new cube texture
and nothing else. The map is re-captured only when what it holds changes: the preset, the hour,
the weather, the intensity or the quality, never per frame. At High the backdrop samples the same
map's mip 0 over its existing disc of taps, so the world behind the device and the world the glass
mirrors come from one capture. Low and Medium are unchanged. **No GPU time is measured yet:** this
was written on a Linux host with no Apple GPU. The measurements the issue asks for (the per-frame
cost at each level and the per-change cost on an M1, under the quiet-host protocol) are the first
implementation issue's acceptance, with the instrumentation they need described below.

## What the renderer does today

Read from `desktop/src/scene/` at `f7b10a6` (Rune `433601b5`):

- **Bodies never see the environment.** `scene.wgsl`'s body shading takes its specular from
  `studio(mirrored, rough)` and its diffuse from `gathered(n)`, both in the camera's frame and both a
  single gray luminance, whether or not an environment is on. A titanium frame in daylight mirrors
  the studio's soft boxes, not the sky; only the cabin (`cabin`) and the carbon weave add their own
  terms. The environment's light reaches only the live screen's cover glass.
- **The glass is analytic per pixel.** `environment_glass` (`environment.wgsl`) evaluates the sky
  (`env_sky`, or `env_sky_low` at Low), the sun's Gaussian lobe, High's scatter halo
  (`sun_halo`), two lamps (`lobe`), the city's lights (`city_light`), the highway's cabin
  (`highway_cabin`), the viewer's silhouette and Schlick's Fresnel. Roughness is a Gaussian blur of
  `0.45 * rough` radians on the lobes and a mix toward the sky's mean in `env_sky`, not a GGX lobe.
- **The backdrop is a second, separate evaluation of the world.** `fs_backdrop` maps each stage
  point to a direction (`backdrop_dir`, `BACKDROP_FOV` = 0.41 rad per stage height) and averages
  the preset's `<preset>_backdrop(p, soft, q)` over a Vogel disc of 1, 6 or 12 taps
  (`BACKDROP_TAPS_*`). Those functions are written in stage coordinates, not directions: the
  daylight backdrop puts its horizon at `DAY_HORIZON` = -0.2 stage heights (about 4.7 degrees
  below level), while `env_sky` puts the glass's horizon at `d.y = 0`. The two worlds already
  disagree about where the horizon is.
- **The blur is a constant.** `backdrop_blur()` (`environment.rs`) is the circle of confusion of a
  52 mm f/2.8 lens focused 0.46 m away on a background 15 m back: 0.047 stage heights, which is
  0.0194 rad (1.1 degrees) of radius at `BACKDROP_FOV`.
- **What changes over time.** `fr.env[0].w` (seconds) drives the city's field and cars, the
  highway's flicker, poles and oncoming lights, the jog's trail and the sliding drops. The highway
  turns the sun with the road's heading (`Environment::face`), and the city turns its field by
  `env_extra[6].w`. The device's pose rotates the glass's normal, not the world. Everything else
  (sky, ground, hills, the forest's light, lamps) changes only when the settings do.
- **Formats.** The scene draws `Rgba8UnormSrgb` with `Depth32Float` and binds one 2D texture (the
  screen) and a sampler beside the frame uniform (`textured_layout`). No cube texture exists yet.
- **Rune.** Since #2710 the desktop's default macOS backend (native Metal) offers
  `FLOAT32_FILTERABLE`, `RG11B10UFLOAT_RENDERABLE` and `SHADER_F16`, and rune#4590 verified a
  trilinear cube map on it. `Rgb9e5Ufloat` still panics there (#2691), and Rune has no mip-chain
  generator and refuses `clear_texture` (#2696).

## 1. The map: format, resolution and capture

**Format: `Rgba16Float`.** It is filterable and renderable in core WebGPU, so it needs no feature
on any backend the desktop ships (native Metal, wgpu Metal, Vulkan, DX12, lavapipe and WARP).
`Rg11b10Ufloat` halves the memory and is filterable everywhere, but rendering into it needs
`RG11B10UFLOAT_RENDERABLE`, which the software rasterizers may not offer; keep it as a fallback
format chosen at startup where the feature is present and memory matters (many panes), not the
default. `Rgba32Float` buys nothing over 16-bit floats for radiance and needs
`FLOAT32_FILTERABLE`. `Rgb9e5Ufloat` is out until #2691 is fixed, and it is not renderable in any
case.

**Resolution: 256x256 per face, mips 256, 128, 64, 32, 16, 8 (six levels).** A face spans 90
degrees over 256 texels, so a texel at the face's middle subtends 2/256 = 0.0078 rad (0.45
degrees), and less toward its corners.

The glass's own blur doesn't set the size, because no affordable map resolves it. Its blur is
`lobe_sigma(rough)` = 0.45 × roughness, and the glass's roughness on main is 0.02 for the glossy
and anti-reflective coatings and 0.01 in the rain (`Coating::surface`, halved when wet in
`environment.rs`): 0.009 rad dry (1.15 texels of a 256 mip 0) and 0.0045 rad wet (0.58 texels).
Holding those as a filtered blur would take 512 for the dry glass (2.3 texels) and 1024 for the wet
(1.15 texels at 512), 16 MiB and 64 MiB with mips. It doesn't need to, because nothing in the map
is that sharp. The sources narrower than the glass's blur, the sun's disk and the two lamps, stay
analytic at High and keep `lobe`'s blur exactly as today. The sharpest thing the glass mirrors from
the map is the sky's horizon band (`env_sky`'s smoothstep over ±0.04 rad, about 10 texels at 256
and 5 at 128), which today's glass draws with no angular blur at all: its roughness only mixes the
sky toward its mean. Bilinear filtering of mip 0 adds a blur of its own, a tent of one texel whose
sigma is 0.41 texel: 0.0032 rad at 256 and 0.0064 at 128, a fraction of the horizon band at
either size.

What sets the size is the backdrop (section 3), which samples mip 0 over its disc of 0.0194 rad of
radius: 2.5 texels at 256, 1.24 at 128. At 128 the bilinear tent (sigma 0.0064 rad) is a third of
the disc's radius and its neighboring taps fall within a texel of each other, so the lens's disc
shape is lost; at 256 the tent is a sixth of it. 512 costs four times the memory and capture for
silhouettes the backdrop then spreads over 10 texels anyway.

| Map (all six faces) | Mip 0 | With the mip chain |
| --- | --- | --- |
| 256, `Rgba16Float` (8 B a texel) | 3.0 MiB | 4.0 MiB |
| 256, `Rg11b10Ufloat` (4 B) | 1.5 MiB | 2.0 MiB |
| 128, `Rgba16Float` | 0.75 MiB | 1.0 MiB |

(256 x 256 x 6 texels; a full chain adds a third.) The issue's "about 2 MB" is the `Rg11b10Ufloat`
figure; `Rgba16Float` is 4 MiB. One map per distinct environment on screen: panes that share
settings share a map. No cube arrays are needed (each pane binds its own map), so
`DownlevelFlags::CUBE_ARRAY_TEXTURES` is not a requirement.

**What goes into the map, and what stays analytic.** The sun's disk has a sigma of 0.0023 rad
(`SUN_SIGMA`), a third of a texel, and carries most of the energy: in a texel it would either alias
or have to be blurred into a sun eight times the real one's size. So the map holds the world
**without** the sun's disk, the halo and the lamps, and `environment_glass` keeps adding those
analytically as today (they are a few ALU ops and an `exp`). The same split applies to what moves:
each preset's directional light divides into a static part (the map) and a live part (analytic,
added per pixel). For the city that is `city_field`'s steady lights in the map and `city_cars` live;
for the highway, the cabin's openings and interior in the map, the flicker, the poles and the
oncoming pulses live. A heading turn (the highway's sun, the city's field offset) rotates the
lookup direction about the vertical instead of re-capturing; this only works because the sun is not
in the map. The jog's trail and the forest's sunflecks are functions of the glass's UV, not of a
direction, and stay where they are.

**Capture: on the GPU, from the presets' WGSL.** The capture pass draws a full-screen triangle into
each face of mip 0 (a 2D view of one array layer and one mip of the cube texture; render passes
need no mip generator, so #2696 does not block it). Its fragment shader turns the face and texel
into a world direction and calls a new `<preset>_world(d)` that each preset file defines from the
code its glass and backdrop already share. That is 393,216 evaluations (256 x 256 x 6) a capture.
For scale, the High backdrop already makes 12 evaluations a pixel every frame, about 56 million on
a full 2680x1740 Retina pane; a capture is under 1% of one such frame's backdrop work, before any
timing is measured.

**Detailed scenes** (beach, NYC rooftop, city street, from the asset-pipeline issue) ship mip 0
only, as six faces in one KTX2 file of `Rgba16Float` with zstd supercompression, baked by Blender
(Cycles, `blender -b --python`) with the sun removed and its direction and illuminance written
beside the map, so the sun stays analytic there too. The same prefilter runs at load, so there is
one GPU path for procedural and shipped maps. 3 MiB raw a scene before compression; the asset
pipeline issue sets the budget. BC6H (1 byte a texel) is a later size step once the pipeline has
an encoder: Rune's native Metal backend has compressed-texture support since #2710.

## 2. Prefiltered specular: split-sum IBL

Karis's split sum ("Real Shading in Unreal Engine 4", SIGGRAPH 2013): specular radiance is the
prefiltered environment at the reflection direction times a BRDF scale and bias that depend only on
`n·v` and roughness.

- **Prefilter.** Mip m holds the map convolved with a GGX lobe of perceptual roughness
  `m / 5` (0, 0.2, 0.4, 0.6, 0.8, 1.0 over the six levels), under Karis's `n = v = r` assumption.
  Mip 0 is the capture itself (a mirror). Each texel of mips 1 to 5 takes 32 GGX importance
  samples (Hammersley) with filtered importance sampling (Krivanek and Colbert, GPU Gems 3 ch. 20):
  each sample reads the mip whose texel matches its PDF's solid angle, which removes the fireflies
  that otherwise need 1,024 samples. A pass renders mip m from mip 0 to m-1 already written, so the
  passes run in order, one render pass a face a mip (30 passes). 21,824 texels a face over mips 1
  to 5, 130,944 for the cube, about 4.2 million samples a prefilter.
- **Lookup.** `textureSampleLevel(env_map, samp, dir, rough * 5.0)`: one trilinear sample. Bodies
  use their material's roughness directly. The glass chooses its level from its existing blur
  width rather than its roughness: a table in sim-body maps each mip's GGX lobe width (radians) to
  the level, so `0.45 * rough` radians of blur picks the mip whose lobe is that wide, and a blur
  narrower than mip 1's lobe (GGX alpha 0.04) reads mip 0 alone, since mixing in mip 1 would add a
  wide skirt rather than widen the core. Glossy and anti-reflective glass (0.009 rad) and wet glass
  (0.0045 rad) therefore read mip 0, and Medium to High does change what they show: the map's sky
  picks up the bilinear tent's 0.0032 rad of blur where today's analytic sky has none, which is
  invisible on a horizon band 0.08 rad wide, and it gains the backdrop's scenery, which today's
  glass doesn't mirror at all. Their sun and lamps stay analytic and look the same. Matte glass
  (0.35, 0.16 rad of blur) reads a level past 1 and changes the most: its horizon is blurred
  over 0.16 rad, where today it stays sharp and fades toward the sky's mean.
- **BRDF term.** Karis's analytic fit for mobile ("Physically Based Shading on Mobile", 2014,
  `EnvBRDFApprox`): a handful of multiply-adds, no lookup texture, no bake pass, no second binding.
  The 2D LUT (RG16Float, 32x32, 4 KiB) is the fallback if the golden test below shows the fit's
  error on polished metal at grazing angles; Schlick's term the glass uses today stays for the glass.
- **Diffuse.** L2 spherical harmonics (Ramamoorthi and Hanrahan, 2001): nine RGB coefficients
  projected from the 32x32 mip (6,144 texels) by a fragment pass into a 9x1 `Rgba16Float` target
  that the scene reads with `textureLoad`, so nothing is read back to the CPU and no compute pass
  is needed. The sun's direct diffuse (`n·l` times its illuminance and color) is added analytically,
  since the sun is not in the map.

At High a body's shading then becomes: specular = prefiltered map times the BRDF fit, plus the
analytic sun and lamps through GGX; diffuse = SH irradiance plus the analytic sun. The studio's
`studio()` and `gathered()` remain for "no environment" and for Low and Medium.

## 3. One source for the backdrop and the reflection

**Yes at High, through mip 0 rather than a blur mip.** The backdrop's blur is a disc of 2.5 mip-0
texels, smaller than mip 1's texel, so a blur mip would be twice too soft and the wrong shape
(GGX, not a lens's disc). At High `fs_backdrop` keeps its 12-tap Vogel disc but each tap becomes a
bilinear sample of mip 0 in direction `backdrop_dir(p)`, rotated into the map's world frame, in
place of a call to `<preset>_backdrop`. The disc still draws the lens's bokeh shape, and the sum is
smooth because each tap's footprint is wider than the bilinear stair (the taps span 5 texels).
Low and Medium keep the analytic backdrop, where 1 or 6 taps of the procedural world are cheaper
than a capture they would otherwise not need.

What has to change for the two to be one world:

- Each preset's backdrop function is rewritten as a function of direction (`<preset>_world(d)`),
  and the horizon is set once: where the capture puts it (`d.y = 0`) is where the glass reflects
  it. `DAY_HORIZON` and `HW_BACKDROP_HORIZON` become a camera pitch of the backdrop's view instead
  of an offset of the world. The highway's pseudo-3D road (a row's distance from its height under
  the horizon) becomes the ground plane seen in direction d, which is the same formula.
- The city's bokeh and the jog's trail keep their own animated backdrops: their content moves every
  frame, and the city's lights are discs of the blur's size already. Their reflection still comes
  from the map's static part plus their live terms.

What sharing does not mean: a face-on glass mirrors the hemisphere behind the viewer, not the one
behind the device. The match is in the sky's and ground's colors, the horizon's height and what a
tilted or turned device brings into view, which is where today's two worlds visibly disagree.

## 4. Per quality level

| Level | Glass | Bodies | Backdrop |
| --- | --- | --- | --- |
| Low | today's: `env_sky_low`, the sun's lobe where bright | the studio | 1 analytic tap |
| Medium | today's: `env_sky`, lamps, viewer, rain | the studio | 6 analytic taps |
| High | the map at the blur's level + analytic sun, halo, lamps and live terms | the map (GGX) + SH + analytic sun | 12 taps of mip 0 |

Where #2667 finds ray queries affordable (Rune `433601b5` makes them opt-in), High can add traced
reflections of nearby geometry and of the other devices on top of the map, with the map as the miss
shader's answer. That is #2667's decision; this design needs nothing from it.

The per-frame cost at each level and the per-change cost are **not yet measured** (no Apple GPU on
the host that wrote this). What they need:

- **Per frame**: `scripts/bench/environment.sh` as it stands. High's new work a glass or body
  pixel is one trilinear cube sample and nine SH multiply-adds, and the backdrop's 12 procedural
  evaluations become 12 texture samples; whether High gets cheaper or dearer than today is what the
  run decides.
- **Per change**: `gputime.rs`'s `GpuTimer` gets a second query pair around the capture, prefilter
  and SH passes, written to the frame log as its own field on the frames where they run;
  `environment.sh` gains an arm that forces a re-capture every N frames and reports that field's
  p50 and p95. Both go into `docs/benchmarks.md` "Desktop: environment effects" from an M1 run that
  `summarize.py check` passes; until then the claim sits in `docs/benchmarks-pending.md`.

## 5. Where the code lives

**Pure logic in `crates/sim-body`** (it holds the scene and environment logic already; #2638 moved
them there), a new `scene/envmap.rs`, with unit tests:

- the cube's face bases and a texel's direction, in the convention wgpu's cube views use (+X, -X,
  +Y, -Y, +Z, -Z; tested: each face's middle is its axis, neighboring faces' shared edges give the
  same direction, the texels' solid angles sum to 4π);
- the mip chain: level count, sizes and bytes per format (the table above as a test);
- the roughness of each mip, the GGX lobe width of each, and the blur-to-level map the glass uses
  (monotonic, mip 0 is a mirror, glossy and wet glass's 0.009 and 0.0045 rad read mip 0 alone,
  matte glass's 0.1575 rad lands between the two mips whose lobes bracket it);
- the Hammersley sequence, GGX importance sampling and the filtered-importance-sampling level of a
  sample (a CPU prefilter of a constant map returns the constant; of a single bright texel, a lobe
  whose width matches the table);
- the L2 SH basis, the projection weights and the irradiance convolution constants (π, 2π/3, π/4):
  a constant radiance L projects to irradiance πL, and a cosine lobe round to the expected nine
  coefficients;
- the re-capture key: which settings invalidate the map (preset, hour, weather, intensity,
  quality) and which do not (time, heading, pose);
- a check, as `BACKDROP_TAPS` has today, that the WGSL constants (mip count, roughness step) equal
  the Rust ones.

**GPU passes in the desktop**, in a new `desktop/src/scene/gpu/envmap.rs` beside `gpu/compositor.rs`
rather than in `gpu.rs` (2,300 lines already): the cube texture and its per-face, per-mip views,
the capture, prefilter and SH pipelines, and the cache keyed by the re-capture key. `gpu.rs` grows a
cube texture and a 9x1 SH texture in the frame's bind group at High; Low and Medium bind a 1x1 cube
so the layout does not change between levels.

## 6. Size

A procedural environment's map is 4 MiB of GPU memory at High (2 MiB in `Rg11b10Ufloat`) and
nothing on disk. A shipped scene's map is 3 MiB raw before KTX2's zstd; the budget, and whether to
encode BC6H, belong to the asset-pipeline issue.

## Open questions, settled only by running it

1. The GPU time of a capture and prefilter on an M1, and whether it is small enough to re-capture
   the city's lights on every frame instead of keeping `city_field` analytic.
2. Whether `EnvBRDFApprox` is visibly off the LUT on polished titanium at grazing angles (a golden
   pair under `desktop`'s headless view tests).
3. Whether the backdrop's 12 bilinear taps of mip 0 show the texel grid on a sharp hill line; if so,
   the High backdrop keeps its analytic taps and only the horizon fix ships.
4. Whether bodies lit by the environment at High need an exposure change: under a 100,000 lux sun
   they are far brighter than under the studio, and the scene's roll-off (`lit / (1 + 0.18 lit)`)
   was tuned for the studio.

## Proposed implementation issues (to file under #2666)

1. **sim-body: cube map logic.** `scene/envmap.rs` as in section 5, with its tests. No GPU.
2. **desktop: capture and prefilter.** The `Rgba16Float` cube, the capture of the static world for
   daylight and the forest (the sun, halo and lamps excluded), the GGX prefilter, the SH pass, the
   cache and the second timestamp pair; `environment.sh`'s re-capture arm. Acceptance: the
   per-change row on an M1.
3. **desktop: High's glass and bodies from the map.** The glass's level from its blur, bodies'
   GGX specular and SH diffuse, the analytic sun on bodies, `EnvBRDFApprox`; goldens for daylight at
   noon and dusk. Acceptance: the per-frame rows for Low, Medium and High on an M1.
4. **desktop: one world for backdrop and reflection.** `<preset>_world(d)` for daylight, forest
   and highway, the horizon set once, High's backdrop from mip 0.
5. **desktop: the city and the highway split into static and live parts**, with the heading as a
   lookup rotation.
6. **Shipped maps** for the detailed scenes: the KTX2 reader and the Blender bake, with the
   asset-pipeline issue.
