# Ray tracing for High in the desktop's wgpu renderer

Issue #2667, under the High-tier epic #2666. Related: #2668 (the reflection skybox,
[environment-maps.md](environment-maps.md)), #2010 (the Windows renderer), #2155 (the software
preview). **Status: partly done.** The support matrix and the fallback decision below come from
source and release notes read on 2026-12-08 on a Linux host with no Apple GPU, no KVM and
lavapipe only. **Nothing here is measured.** The measured cost on an M1/M2 and an M3+ Mac, and the
lavapipe/WARP snapshot check, are still open (section 5).

## 1. What ray queries are in wgpu 30.0.2

The desktop takes wgpu through `rune::wgpu` (30.0.2 in `desktop/Cargo.lock`).

- Ray queries sit behind `Features::EXPERIMENTAL_RAY_QUERY`, which also turns on acceleration
  structures (BLAS and TLAS). Shaders say `enable wgpu_ray_query;`, and
  `wgpu_ray_query_vertex_return` to read a hit triangle's vertices.
- The feature is experimental: an acceleration structure can't be refit, only rebuilt.
- Ray tracing pipelines (`trace_rays`) arrived in wgpu 31 (2026-12-04) and are Vulkan first. Ray
  queries from a fragment or compute shader are the path that fits `scene.wgsl`; pipelines are not
  considered further.

## 2. Support matrix

"Reported" is what wgpu-hal's adapter code requires, read from the source, not a run.

| Renderer | Ray queries | Requirement | Measured here |
| --- | --- | --- | --- |
| macOS, Rune's native Metal (default) | No | `rune-gpu`'s Metal device answers `create_blas`/`create_tlas` with `unsupported!("ray tracing")`; its `FEATURES` lack the ray-query bit | no |
| macOS, wgpu Metal (`SIMEE_GPU_BACKEND=wgpu`), M1/M2 | Reported | `supportsRaytracing` and `supportsRaytracingFromRender` both true; traversal runs in shader code | no |
| macOS, wgpu Metal, M3+ / A17 Pro+ | Reported | same; hardware ray tracing | no |
| Windows DX12 | Reported | `D3D12_RAYTRACING_TIER_1_1` | no |
| Windows DX12 WARP | Depends on the WARP build | DXR 1.1 arrived in the `Microsoft.Direct3D.WARP` NuGet 1.0.8; the image's built-in WARP may be older (#2010) | no |
| Vulkan | Reported | `VK_KHR_ray_query` + `VK_KHR_acceleration_structure` | no |
| Linux lavapipe | Depends on the Mesa version | `VK_KHR_ray_query` since Mesa 24.1; the desktop-linux job installs the runner's `mesa-vulkan-drivers`, so the runner's Ubuntu decides | no |
| GL / WebGL | No | none | no |

The software preview (`scene_render`, `sim_core::scene::raster`, `scene_record`'s software path)
has no environment effects and needs none of this.

## 3. Decisions

**Fallback where `EXPERIMENTAL_RAY_QUERY` is missing: the prefiltered environment cube map from
#2668 plus no screen-space reflections.** Reasons:

- The cube map is the reflection skybox High already needs. Every adapter that runs High has it,
  so the fallback costs no new asset or pass.
- Screen-space reflections need a depth/color pre-pass of the stage, which the scene's single
  forward pass doesn't have. They would add a second path to maintain for adapters (native Metal
  today) that we expect to leave the list.
- The ray-queried High is the cube map's miss answer (environment-maps.md section 4): a ray that
  hits nothing samples the map. So the fallback is the same shader with the trace skipped, not a
  different look.

High must still cost more than Medium where the trace is absent. The cube map's trilinear sample,
the SH diffuse and the 12-tap backdrop already do (environment-maps.md section 4); the settings
need no "unavailable" state on a missing ray-query adapter. If an adapter's measured High is not
above Medium, the settings say High is unavailable there and the governor caps at Medium.

**Rune's part: file the Rune issue for acceleration structures and ray queries in the native Metal
backend; don't switch High to wgpu on Macs.** The native backend is the default and the wgpu
backend costs a little more per frame (docs/desktop.md, docs/benchmarks.md), so switching the
window's backend for one quality level would tax every Mac. Until Rune ships it, Macs run the
fallback; `SIMEE_GPU_BACKEND=wgpu` is the way to try the traced path. The API Rune needs: BLAS
creation from a vertex/index buffer pair, TLAS creation from instances with transforms, build and
rebuild commands, and `rayQuery` in MSL generation with `wgpu_ray_query` semantics. Filing it needs
the owner's access to the Rune tracker, so it is listed in section 5, not filed from here.

## 4. Scope of the traced work (design, not measured)

- One BLAS per body mesh and per static scene mesh; one TLAS over them. A body turning or folding
  changes its instance transform, so only the TLAS rebuilds. A hinge moving changes geometry, so
  that BLAS rebuilds too. Because structures can't be refit, a moving hinge costs a rebuild per
  frame while it moves, which the measurement must show.
- One reflection ray per glass and metal pixel from `scene.wgsl`'s fragment shader; a miss samples
  the #2668 cube map. Contact shadows and screen-light bounce are later steps, after the
  reflection ray's cost is known.

## 5. Not done yet

1. **Measure** on an M1 or M2 and on an M3 or later, with `SIMEE_GPU_BACKEND=wgpu`: BLAS/TLAS build
   time, per-frame GPU time from `gputime.rs`, TLAS rebuild rate, under the quiet-host protocol
   ([bench-protocol.md](bench-protocol.md)). No number is published until then (docs/benchmarks.md
   "Not yet measured").
2. **Check lavapipe** on the desktop-linux runner (`vulkaninfo` for `VK_KHR_ray_query`) and WARP on
   the Windows image, then decide whether `tests/environment_snaps.rs` renders a traced High scene
   or pins the fallback there.
3. **File the issues**: the Rune native-Metal issue (section 3), and the implementation issues
   (BLAS/TLAS in `desktop/src/scene/`, the traced reflection in `scene.wgsl`, a feature check that
   selects the fallback, the settings text).
