# player/scene: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

simee's 3D device scene on Rune's GPU layer, for the desktop, the website and the web player. Plain data in, nothing of the desktop's `State` or `sim_api` (#6293): what the desktop's windows show is `desktop/src/scene/`. The `compose` feature draws inside a Rune window; only the desktop turns it on, and the player leaves it off. No clock is read here: a caller passes the frame meter's times. `build.rs` leaves the comments out of the shaders that are built in; an error still names the source's line.

- `environment.rs` (an environment's light on the glass and behind the body, #1378: the uniform `environment.wgsl` reads, the frame-time meter, the quality governor and the frame log's lines; a preset's own block is its module in `environment/`)
- `environment/city.rs` (the night city's block, `environment_city.wgsl`)
- `environment/forest.rs` (the forest's block, `environment_forest.wgsl`)
- `environment/highway.rs` (the highway's block, `environment_highway.wgsl`)
- `environment/jog.rs` (the run's block, `environment_jog.wgsl`)
- `gpu.rs` (the one pass and shader, `scene.wgsl`: `Shot` (body, mesh, placement, hinge, camera, light) makes a `Job`; `Stage` is the target's size and the screen's picture; `Gpu::draw` renders into its own MSAA targets and `Gpu::blit` (`blit.wgsl`) lays the result in a window; `Job::pick` and `project` go between the slot and the drawn screen)
- `gpu/compositor.rs` (feature `compose`: draws the scenes of any `Target` window in the effect slots of Rune's frame)
- `gputime.rs` (the pass's GPU time from timestamp queries, #1479, a frame or more late and never waited for)
- `layout.rs` (the vertex bytes and what each part of a body is made of)
- `margins.rs` (where the flat screen lies in the slot, and `BAND`, the points kept round it)
- `offscreen.rs` (the 3D scene drawn into a target the app owns, #3887: `Offscreen` owns a device and a `Gpu` of its own and draws a `Take` (a body, a `Pose`, a size, the frame on its screen or dark glass, an optional environment `Draw`) in `Rgba16Float`, linear, through the window's pass and shader (`Gpu::draw` over a `Stage`: the target's size, the screen texture and its rect, the flat screen); with `Take::glasses` a foldable's other screen shows a picture of its own (#6295, `sim_body::scene::glasses`, `Stage::other`); the frame is uploaded with `sim_core::frame::mip_chain`; read back as linear floats and 8-bit sRGB (`raster::to_srgb`); framed with `frame::stage` and `Job::solve` as `describe::solve_with` frames the software renderer; no clock, governor or `GpuTimer`; a size over `max_texture_dimension_2d` is refused with the limit; no caller yet (#3889); what the GPU refuses while a take is drawn is an error (`Scopes`); `request` and, on wasm, `draw_async` are the forms that wait for nothing, for a browser; tests follow `SIMEE_REQUIRE_GPU`)
- `view.rs` (the scene for a player, #6293: `View` keeps a texture for each display, filled with pictures as they are decoded and given mips on the GPU, and draws a `Look` (the live display, the hinge, on or off, the camera) into any target, such as a browser canvas; `pick` says which display a pixel shows and where; `destroy` frees it at once)
