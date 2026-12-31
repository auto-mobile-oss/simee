# Scripted 3D capture: the gaps between the 3D view and a storyboarded demo video

Research, 2026-12-06, at rev `21bfa28d`. Nothing here was built or run: no device was booted and
no number was measured. Every cost below is under [Not yet measured](#not-yet-measured).

The starting point is a workflow another tool's author described: an agent builds an HTML twin
of a native app and converges it on the real app by pixel diff; each 2D frame is captured as a
still, projected into 3D for perspective and depth of field, rendered on a virtual clock and
encoded to video; a small Blender-style studio edits the storyboard, camera, animation and
shaders with a live preview. simee needs no twin. It owns the device's frames (iOS framebuffer,
Android's frame ring, recordings) and the desktop's own Rune-drawn pixels. This page lists what
simee lacks for scripted, AI-drivable (MCP) 3D capture demos of its devices and of its desktop
app, with options and a recommendation for each.

Related: [3d-media.md](3d-media.md) (stills and loops as they are made today),
[desktop.md](../desktop.md#3d-device-view), [api.md](../api.md#the-3d-views-scene-scene_get-scene_set-scene_describe-scene_render-scene_tap-scene_play),
epic #151, #155 (several devices in one scene), #156 (the scene through the API and MCP), #253,
#254 (scripted runs and the play control).

## What already exists (not in the plan)

| Piece | Where |
| --- | --- |
| The 3D device view: bodies, live screen as a GPU texture, 4x MSAA, depth, environments | `desktop/src/scene/mod.rs:1-31`, `desktop/src/scene/gpu.rs:1-11`, `desktop/src/scene/gpu/compositor.rs:1-12` |
| The scene owned by the API, followed by the window | `crates/sim-body/src/scene/mod.rs:213-225`, `desktop/src/scene/follow.rs:35-44`, `desktop/src/main.rs:2421-2423` |
| Scripted timelines: steps with `at_ms`, `with_previous`, `wait_ms`, per-device steps, built-in demos, `dry_run`, `status`, `stop` | `crates/sim-body/src/scene/timeline.rs:1-70`, `crates/sim-api/src/scene_play.rs`, docs/api.md "Scripted runs" |
| `scene_play` as an MCP task | `crates/sim-mcp/src/tools.rs:73` (`LONG_RUNNING`) |
| A software render of the scene with no window or GPU, optionally on a transparent background | `crates/sim-body/src/scene/raster.rs:32-41,241`, `crates/sim-api/src/scene_view.rs` (`scene_render`) |
| Taps through the projection (`scene_locate`, `scene_tap`, the window's pointer) | `crates/sim-body/src/scene/pick.rs` |
| Background bokeh: the environment's backdrop blurred as a 52 mm f/2.8 lens focused on the device would | `desktop/src/scene/environment.rs:488-511`, `desktop/src/scene/environment.wgsl:161-172` |
| Lighting and material controls through the API: `environment` (place, time of day, weather, coating, brightness, `motion_time`, `render_quality`) and `device_finish` (case color) | docs/api.md `environment`, `device_finish` |
| Easing curves and interruptible motion, read at any clock time | `desktop/src/scene/motion.rs:58-79` (`Ease`), `:99` (`Motion::at`), `:128` (`Motion::go_with`) |
| Headless capture on a virtual clock: `--script` (timestamped input), `--at`, `--fps`, `--frames`, `--out` (PNGs), `--video` (ffmpeg), `--scale`, `--pointer` (press ripples) | Rune `crates/rune/src/tooling/flags.rs:169-242` (checkout `3592b1e`) |
| Media scripts: stills, 15 s loops, the web encodes | `scripts/media/{stills,loops,encode,demos}.sh`, [3d-media.md](3d-media.md) |
| Recordings: H.264 fMP4 segments, frames by time (`recording_frame`), input events and markers (`record_mark`, `recording_events`), playback in the window | docs/api.md "Recordings", `desktop/src/player.rs:527-560` |
| An in-process H.264 encoder on every host and an fMP4 muxer | `crates/sim-encode/src/stream.rs:124-160` (`Clock`, `run_with_clock`), `crates/sim-core/src/fmp4.rs:1-6`, used by `crates/sim-api/src/record/segments.rs:16` |
| Waiting on the device: `wait_idle` (iOS), `settle`, `observe` and `watch` (UI state, diffs) | docs/api.md, [observe.md](../observe.md) |

So the post's "project the 2D frame into 3D" and "render on a virtual clock" each exist, but
not together: the virtual clock is Rune's headless tooling, and the timeline is the API's.

## Gap 1: depth of field on the scene, focus pulls, and studio light exposed to scripts

**What is there.** Only the backdrop behind the device is defocused, by a constant circle of
confusion from fixed lens constants (`BACKDROP_LENS_MM`, `BACKDROP_F_NUMBER`, `BACKDROP_M`;
`desktop/src/scene/environment.rs:488-511`), and only when an environment is on
(`desktop/src/scene/gpu.rs:1214-1220`). The body itself is always sharp. The camera has no lens:
the vertical field of view is a constant 24 degrees (`crates/sim-body/src/scene/camera.rs:120`,
used at `:253`), and the face-on 1:1 framing is solved from it. The studio that lights a body is
WGSL constants fixed to the camera (`desktop/src/scene/scene.wgsl:111-117`). The MSAA depth
target is discarded at the end of the pass (`gpu.rs:1207`), so no later pass can read depth.

**Options.**

1. *Post-process DoF in the live compositor.* Resolve or store depth, compute a circle of
   confusion per pixel from focus distance and f-number, and gather-blur the resolved color.
   Cheap enough to consider for the live view; edges between a sharp screen and a blurred band
   need care (the usual foreground-bleed artifacts).
2. *Aperture accumulation for capture.* Render the frame N times with the eye jittered over the
   lens disc (the view re-aimed at the focus plane) and average. Exact for an offline render,
   no new blur shader, artifact-free at depth edges, but N draws per output frame. Capture isn't
   real time, so the cost is render time only.
3. *Backdrop only (today).* Keep the body sharp and expose the backdrop's lens to scripts.

**Lens as a camera parameter.** Whatever the blur, a focus pull needs a lens: `lens_mm` (or
`fov_deg`) on `CameraPose`, flowing through `sim_body::scene::camera` so `scene_describe`,
`scene_locate` and the window's picker use the same projection (they share `camera.rs` today, so
taps stay exact). `focus` is a distance in millimeters or a target (`screen`, `device`, a point
of the slot cast through `pick`), and `f_number` sets the blur. A lens change at a fixed 1:1
framing is a dolly zoom, which the existing `one_to_one` solve gives for free.

**Light and material.** `environment` and `device_finish` are API methods but not timeline
steps. Proposed: a step may carry `environment` (the method's parameters) and `finish`, applied
when the step starts; and a `studio` object (key, fill and rim intensity, a key direction,
exposure, the stage color) moved from WGSL constants into the frame uniform
(`scene.wgsl:7-30` already carries per-frame values). Shader editing as in the post is out of
scope: shaders are code, reviewed like code.

**Recommendation.** Add the lens (`lens_mm`, `focus`, `f_number`) to the camera in `sim-core`
first, since it changes the projection every consumer shares. Use aperture accumulation for
capture (option 2), and leave live DoF (option 1) until a demo needs it in the window. Expose
`environment`, `finish` and a small `studio` object as step fields.

## Gap 2: the desktop app's own UI as a textured plane in 3D

**What is there.** The 3D view already samples Rune's own pixels: it puts an effect slot over the
stage with `El::effect_backdrop(true)` and samples the flat screen element's rect of that copy
(`desktop/src/scene/mod.rs:5-12`, `gpu/compositor.rs:143`, `gpu.rs:779`). Rune's backdrop is a viewport-size
copy of everything painted before the slot (Rune `render.rs:281`), and `Frame::ui` can draw
complete painter scopes into any target (Rune `compose.rs:114-118`,
`Renderer::draw_target_range_with`, `render.rs:566`). So a compositor can already render the
whole window's UI into a texture it owns and draw that texture on a plane, a tilted card, or a
laptop body's screen, in the same pass that draws device bodies. No Rune change is needed for a
first cut.

**What Rune lacks or leaves open** (proposed anomalyco/rune issues, not filed; each would get a
linked simee tracking issue, per the Rune convention):

1. *Render the UI at a chosen scale into an app-owned texture.* The UI is laid out and its text
   rasterized at the window's scale. A close-up of a tilted UI plane needs more texels than the
   window has; headless `--scale` covers headless runs only. Ask: draw a frame's instances into a
   target at a scale factor independent of the window's (text atlas included).
2. *A per-frame readiness gate on the virtual clock.* Fixed in Rune `a047e57` (anomalyco/rune#4086):
   `--settle` now waits on `App::settle_ready` before every `--video`, `--frames`, `--out` and
   `--strip` frame, at that frame's virtual time, and reports per-frame timeouts in the run's
   summary, so a scripted render needs no synchronous-decode workaround (simee #2163). What the
   gap was: `App::settle_ready` applied to `--snap` and `--tree` only (Rune `flags.rs:164-167`). A `--video` or `--frames` run should be able to hold
   the virtual clock until the app says a frame is ready (an asynchronously decoded recording
   frame, a texture upload), so frame N always shows the content for time N.
3. *An in-process frame sink.* `--video` pipes into the host's ffmpeg (Rune
   `tooling/record.rs:1-2`). An app that has its own encoder (simee's `sim-encode`) should be
   able to receive each read-back frame with its virtual time, and a live window should be able
   to render N frames at a fixed step offscreen without presenting them.
4. *Pointer input through a transformed presentation.* Only for an interactive studio: when the
   app draws its UI on a 3D plane, Rune's hit testing needs an app-supplied inverse mapping from
   window points to UI points. Capture needs none of this.
5. *Native overlays.* Native pop-up menus (Rune `popup_menu/macos.rs`) and other OS windows are
   not in the painter stream, so they are not in the texture. `--desktop` composites visible
   windows over a backdrop in headless runs; a scripted capture that opens a menu would need the
   same in an app-rendered texture.

**Options.** (a) A whole-window backdrop slot as the last child: smallest change, but the copy is
window-sized and the slot hides the live UI while capturing. (b) `draw_target_range_with` into an
app-owned texture, then draw the 3D scene into `f.target`: a clean "capture mode" with the
texture at whatever size Rune allows. (c) Headless only: the existing headless scenes at
`--scale 3`, the UI drawn into the texture, synthetic device screens.

**Recommendation.** Option (b), headless first (option c's scenes supply deterministic content),
as an `app` body kind in the scene: a flat panel (or a laptop body, generated from dimensions
like every other body, no vendor mesh) whose screen is the UI texture. File Rune issue 1 and 2
when the first cut hits them; 3 belongs with gap 4.

## Gap 3: real device frames on a virtual clock

**What is there.** Headless renders show synthetic screens: a headless scene has no API socket
(the window follows the API's scene only when it serves one, `desktop/src/main.rs:2421`) and no
recording can open (`desktop/src/player.rs:605,622`). `scene_play` runs on the wall clock
(`crates/sim-api/src/scene_play.rs:132-183`, `Instant::now()`), and the window eases each change
on its own clock from whenever it polls. The environment's sway runs on the wall clock too
(`desktop/src/scene/envfx.rs:210-213`, `started.elapsed()`) unless `motion_time` pins it,
and `render_quality: auto` lets the governor change quality with frame time. A live device runs
in real time; Android's guest clock control (#187) is open and iOS has none.

**Options.**

A. *Replay a recorded take, frame-exact.* A recording holds every frame with its time and the
   input events and markers. A renderer at virtual time `t` shows the frame at or before `t`
   (`recording_frame`'s rule). In the API this is synchronous by construction. In the desktop the
   player decodes on a thread (`player.rs`' `PlaybackSession::tick`); a headless capture settles
   every frame on it (`settle_ready` is `Player::settled`, simee #2163), so the decoded frame for
   time t is the one captured at t. The take's input events can draw touch
   ripples, as Rune's `--pointer` does for scripted presses.
B. *Step a live device.* A storyboard step performs an action (`tap`, `swipe`, `type`, `key`,
   `launch`) and waits for an event before the next step: `wait_idle` on iOS, `settle`, or a
   `watch` condition on the UI tree (a node with a text appears). The virtual clock stands still
   during the wait, so the video doesn't show it. But the device's own animations still run at
   real speed inside a step, so frames captured live are only as smooth as the capture keeps up.
C. *Freeze and step the guest clock* (#187): true lockstep for Android only. Large, and out of
   scope here.

**Recommendation.** Do B, then A, as two passes. Pass 1, *perform*: drive the live device
through the storyboard's device steps, waiting on events between them, while a recording runs
and each step drops a `record_mark`. Pass 2, *render*: replay the take frame-exact on the virtual
clock, with each scene step aligned to its marker (`at_mark`) instead of a fixed time. The video
then shows the device as it really ran, the camera moves as scripted, and a rerun of pass 2 is
byte-for-byte repeatable. For capture, pin `motion_time` and `render_quality` (or have the
capture path pin them).

## Gap 4: a render-to-video API method

**What is there.** Video is a desktop CLI flag (`--video`, via ffmpeg) driven by a Rune input
script of orbit drags (`scripts/media/loops.sh:40-48`). An MCP client can play a timeline
(`scene_play`) but gets no file.

**Options.**

1. *Software path in the API process.* For each output frame: the scene state at `t` (the
   timeline's plan evaluated with the step's ease, which needs `Ease` and `Motion` moved from
   `desktop/src/scene/motion.rs` into `sim_body::scene`), the screen frame at `t` (a recording via
   `recording_frame`, or a live screenshot), `sim_body::scene::raster::render`, then
   `sim-encode` (VideoToolbox on macOS, OpenH264 elsewhere) into `sim_recording::fmp4`. No window, no
   GPU, no ffmpeg; works on Linux. The pixels are `scene_render`'s, without environment effects.
2. *GPU path in the window's process.* The window serves the API, so `scene_record` there renders
   the compositor's scene offscreen at each virtual time (the `Motion` tracks are pure functions
   of time, so any `t` can be drawn), reads it back and encodes it. Needs Rune issue 3 (or a
   compositor-side offscreen loop), and is macOS-first.
3. *Spawn the headless desktop* with a timeline flag and `--video`. GPU pixels, but synthetic
   screens and ffmpeg.

**Recommendation.** One method, `scene_record`, a `LONG_RUNNING` task, with `renderer:
auto|gpu|software`: the GPU path when a window serves the API, the software path otherwise, and
the answer says which ran. Build the software path first (any host, testable without a GPU).
Output: an MP4 (fMP4 through `sim_recording::fmp4`, H.264 through `sim-encode`), optionally the PNG
sequence. Per AGENTS.md: the method goes in sim-api's table, its parameters get types in
`schema.rs`, it joins `tools::LONG_RUNNING`, and `docs/mcp.md`'s tool table gets its row.

## Gap 5: per-step easing and GPU-matching API renders

Both are in docs/api.md's "Not yet" (line 2655).

**Easing.** The desktop has `Ease` (linear, in-out cubic, out cubic) and `Motion::go_with`, but
nothing outside tests calls `go_with`: the window's follow path calls `go`, which picks the ease
itself (`desktop/src/scene/follow.rs:31-44`), and `Step` has no ease field
(`crates/sim-body/src/scene/timeline.rs:50-70`, `deny_unknown_fields`). Proposed: `ease` on a
step and on `scene_set` (`linear`, `in_out_cubic`, `out_cubic`, `in_cubic`, and later a cubic
Bezier as four numbers), carried in `sim_body::scene::Scene` beside `duration_ms` and applied by
`follow::apply` through `go_with`. Move `Ease` into `sim_body::scene` so the software recorder
eases the same way.

**GPU-matching renders.** Options: (a) route `scene_render` to the window's process when one
serves the API and render offscreen with the compositor, answering `renderer: gpu`; (b) spawn
the headless desktop per render (GPU pixels, start-up cost, synthetic screen unless a screen PNG
is passed in); (c) move the WGSL and a wgpu device into sim-api: a second GPU stack in the API,
rejected. Recommendation: (a), sharing the offscreen path with `scene_record`'s GPU renderer,
with the software render as the fallback.

## Gap 6: a studio preview

**What #254 already plans.** A play control in the window with built-in demos, and the API and
CLI paths (built). The window's play control is not built.

**What the post's studio adds:** a storyboard timeline, camera keyframes set from the view,
scrubbing with a live preview, and editing animation and shaders.

**Options.**

1. *A full editor in the window:* lanes, keyframe handles, curve editors, a shader panel. Large,
   and it makes the window the source of truth.
2. *Scripts stay the source of truth, the window previews them.* A Storyboard pane: the
   script's steps as bars on lanes (one lane per track: camera, turn, hinge, lens, device
   actions), play, pause and scrub, "set this step's camera from the current view" (`scene_get`
   gives the pose), and reload on file change, so an agent edits the JSON and the preview
   follows. The recordings timeline under the player already draws lanes, hover, seek, drag to
   select and wheel zoom (`desktop/src/timeline.rs`, `sim_recording::timeline::lanes`, #1066).
   Scrubbing is cheap for the drawn tracks (`Motion::at` reads any time); a scrub must never fold
   the guest (hinge steps preview the drawn angle only), and device-action steps preview from the
   perform pass's recording.

**Recommendation.** Option 2. The agent is the editor; the window is the viewfinder. One
storyboard file per demo, checked in beside `scripts/media/`, rendered by `scene_record` or the
headless flag, previewed and nudged in the pane. A shader panel stays out.

## Example storyboard

A `scene_play` script with the proposed fields. Fields already accepted today: `name`, `device`,
`steps`, and in a step `view`, `yaw`, `pitch`, `zoom`, `pan_x`, `pan_y`, `one_to_one`, `flip`,
`spin`, `hinge`, `reset`, `duration_ms`, `at_ms`, `with_previous`, `wait_ms`, `device`.

```json
{
  "name": "settings tour",
  "device": "emulator-5554",
  "output": {"fps": 60, "size": [1920, 1080], "renderer": "auto"},
  "source": {"recording": "perform"},
  "studio": {"key": 1.0, "fill": 0.4, "rim": 0.8, "stage": "#101418"},
  "steps": [
    {"view": "face", "lens_mm": 50, "focus": "screen", "f_number": 4, "duration_ms": 0},
    {"do": {"method": "launch", "app": "com.android.settings"}, "until": {"idle": true}, "mark": "settings"},
    {"at_mark": "settings", "yaw": -28, "pitch": 12, "zoom": 0.3, "duration_ms": 1800, "ease": "in_out_cubic"},
    {"focus_mm": 240, "f_number": 1.8, "duration_ms": 900, "with_previous": true, "ease": "out_cubic"},
    {"do": {"method": "tap", "x": 540, "y": 1210}, "until": {"watch": {"text": "Display"}}, "mark": "display"},
    {"at_mark": "display", "environment": {"name": "night_city", "motion_time": 2.0}, "duration_ms": 0},
    {"flip": true, "duration_ms": 2000, "ease": "in_out_cubic"},
    {"flip": false, "duration_ms": 2000},
    {"wait_ms": 500}
  ]
}
```

| Field | Status |
| --- | --- |
| `output` (`fps`, `width`, `height`, `renderer`, `path`, `frames_dir`) | built, software path (#2155; `width` and `height` as `scene_render` takes them, `gpu` refused until phase 4) |
| `source` (`synthetic`, `live`, `{"recording": "<id>"}`) | built (#2155); `{"recording": "perform"}` proposed (gap 3) |
| `studio` | proposed (gap 1) |
| step `lens_mm`, `focus`, `focus_mm`, `f_number` | built in `scene_set`, steps, `scene_render` and `scene_record` (#2156; software depth of field by aperture accumulation); the window takes the lens but draws no depth of field yet |
| step `ease` | proposed (gap 5) |
| step `environment`, `finish` | proposed (gap 1); the methods exist |
| step `do` (an allowlist: `tap`, `swipe`, `type`, `key`, `launch`), `until` (`idle`, `settle`, `watch`), `mark`, `at_mark` | proposed (gap 3) |

## Proposed API and MCP surface

- `scene_set` and timeline steps gain `ease`, `lens_mm`, `focus`, `focus_mm`, `f_number`, and
  steps gain `environment`, `finish`, `studio`, `do`, `until`, `mark`, `at_mark`. `scene_get`,
  `scene_describe` and `scene_locate` report and use the lens.
- `scene_record {script | demo, device?, output?, source?, dry_run?, status?, stop?}`: new,
  `LONG_RUNNING`. Answers `{path, frames_dir?, frames, duration_ms, renderer, recording?,
  warnings}`. With `source: {"recording": "perform"}` it runs the perform pass first and returns
  the take's id, so a rerun can render from it.
- `scene_render` gains `renderer: auto|gpu|software` and answers which one ran.
- The desktop gains a headless flag that plays a timeline on Rune's virtual clock
  (`--scene-script FILE`), pinning environment motion and render quality.
- MCP: no code in `sim-mcp` beyond `scene_record` in `LONG_RUNNING`; new parameter names typed in
  `crates/sim-api/src/schema.rs`; `docs/mcp.md` and docs/api.md updated with each.

## Phased plan

1. **Timeline on the virtual clock, headless.** `--scene-script` plays a `scene_play` script in a
   headless desktop on `tx.clock()`, with `motion_time` and `render_quality` pinned, through
   Rune's `--video` and `--out`. Add `ease`. The smallest useful demo: `phone_tour` and
   `foldable_tour` as 1080p MP4s from one command, replacing the orbit-drag input scripts in
   `scripts/media/loops.sh`. Synthetic screens.
2. **`scene_record`, software path** (done, #2155: `sim_body::scene::motion` and `::record`, `sim_encode::offline`, `sim-api`'s `scene_record.rs`; docs/api.md "Recording a timeline"). Move `Ease` and `Motion` to `sim_body::scene`; evaluate the
   plan per frame, raster, encode with `sim-encode`, mux with `sim_recording::fmp4`. Sources:
   synthetic and a recording (frame-exact). An MCP client gets a video on any host.
3. **Lens and depth of field.** `lens_mm`, `focus`, `f_number` in `sim_body::scene::camera`;
   aperture accumulation in both renderers; focus pulls as steps. `studio`, `environment` and
   `finish` as step fields.
4. **GPU path.** `scene_record` and `scene_render` in the window's process, offscreen on the
   virtual clock; Rune frame sink and readiness gate issues filed if hit.
5. **Perform pass.** `do`, `until`, `mark`, `at_mark`; record a take while performing; render it.
6. **The app's UI in the scene,** and several devices in one storyboard (needs #155 part 3).
7. **Storyboard pane** in the desktop, built on the recordings timeline's lanes; completes #254's
   play control.

## Issues

Filed 2026-12-06 as simee #2153 to #2161 (below). Upstream Rune gaps: anomalyco/rune#4085 (UI texture at its own scale; simee #2162), anomalyco/rune#4086 (per-frame readiness gate for `--video`; simee #2163), anomalyco/rune#4087 (in-process frame sink; simee #2164), anomalyco/rune#4088 (pointer input through a transformed plane; simee #2165). In-window popup menus are already on Rune `dev`; simee #2166 adopts them with a rev bump.

1. (#2153) **desktop 3D: play a scene timeline on the headless virtual clock (`--scene-script`)**
   Plays a `scene_play` script on Rune's capture clock with environment motion and quality pinned, so `--video` renders a timeline frame-exact.
   Part of #151; builds on #254; replaces the orbit-drag input scripts in `scripts/media/loops.sh`.
2. (#2154) **scene: per-step easing in `scene_set` and timelines**
   Adds `ease` to steps and `scene_set`, carried in the scene and applied through `Motion::go_with`; moves `Ease` into `sim_body::scene`.
   Closes the "per-step easing" item in docs/api.md's "Not yet"; part of #254 and #156.
3. (#2155) **scene_record: render a timeline to MP4 and PNGs from the API and MCP (software path)**
   A `LONG_RUNNING` method that evaluates the plan per frame, rasterizes with `sim_body::scene::raster`, and encodes with `sim-encode` into fMP4.
   Part of #156 and #254; GPU path is a follow-up.
4. (#2156) **scene: a camera lens, focus and aperture, with focus pulls and depth of field**
   `lens_mm`, `focus`, `f_number` on the camera, shared by describe, locate and the picker; aperture-accumulated DoF for capture.
   Part of #151; extends #1530's backdrop bokeh to the whole scene.
5. (#2157) **scene: studio light, environment and finish as timeline steps**
   Moves the studio's key, fill and rim from WGSL constants into the frame uniform and lets steps set `environment` and `finish`.
   Part of #254; uses the existing `environment` and `device_finish` methods.
6. (#2158) **scene_record and scene_render on the GPU in the window's process**
   Renders the compositor's scene offscreen at virtual times when a window serves the API; answers `renderer: gpu`.
   Closes "a render that matches the desktop's GPU pixels" in docs/api.md; part of #156.
7. (#2159) **scene_record: perform a storyboard on a live device, then render the take frame-exact**
   Device steps (`do`, `until` on `wait_idle`, `settle` or `watch`) run while a recording takes marks; scene steps align to them with `at_mark`.
   Part of #254; uses #1031's recordings and #2112's `watch`.
8. (#2160) **desktop 3D: the app's own UI as a textured plane in the scene**
   Draws the window's painter output into an app-owned texture (`Renderer::draw_target_range_with`) and shows it on a panel body beside devices.
   Part of #151 and #155; tracks the Rune issues for scale-independent UI textures and the per-frame readiness gate.
9. (#2161) **desktop: a Storyboard pane previewing timeline scripts**
   Steps as lanes on the recordings timeline widget, play and scrub, set a step's camera from the view, reload on file change.
   Completes #254's play control; scripts stay the source of truth.

## Not yet measured

- Software raster time per frame at 1080p and 4K, and so `scene_record`'s software throughput.
- Aperture accumulation: render time per output frame against the number of lens samples, on
  the GPU and in the software raster.
- Live post-process DoF: GPU time per frame in the window.
- `sim-encode` throughput for offline (not real-time) encoding on each host.
- The GPU offscreen render and readback rate in a live window, and its effect on the window's
  own frame pacing.
- Memory and GPU time of a whole-window UI texture at 2x and 3x.
- The perform pass: how far a recorded take's frame rate falls behind the device's during heavy
  animation (decides whether pass 2 shows stutter the device didn't have).

None of these is a `docs/benchmarks.md` row; a phase that lands one adds its row under the
quiet-host protocol ([bench-protocol.md](bench-protocol.md)).
