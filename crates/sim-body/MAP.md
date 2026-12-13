# crates/sim-body: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

- `lib.rs` (the module list; the 3D device bodies and scenes, moved out of `sim-core` in #2638 so the emulator side doesn't build them; the module-by-module description of what moved is below)
- `body/` (device bodies for the desktop's 3D view, #151: what each device type looks like from the outside as plain data in mm, the generated mesh and its cache, sculpts, interiors, and the per-kind tables for phones, watches, TVs, cars and headsets; `tests.rs` holds the mesh and sculpt tests)
- `environment.rs` (environment effects, #1378: a sun at a time of day, sky, lights, weather, glass coating and the device's pose over time, as data and logic with no GPU)
- `environment/` (the starter environments built on it: city night, daylight, forest, highway, jog and direct sunlight)
- `examples/scene_throughput.rs` (how fast the software scene renderer draws a take at a size, #3004: seconds of render per second of output and peak memory; scripts/bench/scene-throughput.sh)
- `finish.rs` (a device's case color, #1471: each body's real finishes, a custom color and the choice kept per device; only how the device is drawn)
- `headnav.rs` (moving a headset's head from a desktop pointer and keyboard, #1135: keys, drag turn and the steps that pile up while the device is busy)
- `hinge.rs` (a foldable's drawn hinge: motion profiles, postures, the `fold` throttle and when to ask a device its angle; #154)
- `mark/` (the simee mark: the cut, its light, colors and motion states, a seam-free rasterizer and every file in `assets/brand/`; `docs/design/brand.md`)
- `scene/` (the 3D scene, #151: camera and its lens (#2156: `lens_mm`, `focus`, `f_number`, and the draws across the pupil an open lens averages), picking, the rasterizer and its frame (depth of field by aperture accumulation), descriptions of what is drawn; the files below add easing, motion, recording, the studio light and scripted runs)
- `scene/ease.rs` (the curves a scene change eases by, #2154: `linear`, `in_out_cubic`, `out_cubic`, `in_cubic`, by name; the desktop's motion and `Scene::at` share them)
- `scene/envmap.rs` (the environment cube map's pure logic, #3204: wgpu's face bases and texel directions and solid angles, the mip table and roughness-to-level maps, Hammersley and GGX importance sampling with a CPU prefilter, the L2 SH projection and the re-capture key; the desktop's GPU passes must agree with it)
- `scene/layout.rs` (where the scene's devices stand, #156: `arrange` puts bodies in a row, grid, fan or free positions from their real sizes, in mm on the floor plane, never overlapping and the same every time)
- `scene/motion.rs` (eased, interruptible motion on a clock: `Motion` and `Lerp`, with the scene's `Ease`)
- `scene/post.rs` (CPU references for the scene's post-processing curves, #3003: exposure, ACES tonemap, vignette, lift/gamma/gain, bloom threshold, `.cube` 3D LUTs and linear-light subframe averaging; the GPU passes must agree with them)
- `scene/record.rs` (the scene on a fixed clock for `scene_record`: a `Track` applies a script's edits at their times and reads the camera, turn and hinge at any frame time)
- `scene/rig.rs` (camera-rig math, #3601: a critically damped spring stepped analytically so it is frame-rate independent, seeded handheld noise, a crane's pivot and arm, and a framing solver with a dead zone and rule-of-thirds anchors; the rail constraint and script steps are not here yet)
- `scene/studio.rs` (the studio light, #2157: key, fill and rim strengths and the key's direction, an edit of them, and the frame uniform's packing)
- `scene/timeline.rs` (scripted 3D runs, #254: the script format, its planner into timed `scene_set` calls and the built-in demos; `sim-api`'s `scene_play.rs` runs a plan)
- `screen_hold.rs` (a foldable's screens through a posture change, #896: both stay on, as on a physical device)
