# player/scene-web: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The web player's 3D wasm module: `simee-scene` on a browser canvas (#6293). `lib.rs` says what a drawing depends on.

- `bindings.rs` (wasm only: `Scene`, a canvas with a body, a picture on each glass, the camera and picking, and its TypeScript types)
- `checks.rs` (wasm with the `checks` feature only: `Scene.take`, the offscreen renderer's picture of the last drawing, which `tests/browser` compares with the canvas)
- `device.rs` (which body a recorded device is drawn as, from `core-web`'s `info()`; the player's names of the displays)
- `gpu.rs` (wasm only: `Gpu`, a WebGPU device that scenes share, who hears that it was lost, and the reasons there is no scene)
- `pace.rs` (when to draw: only a change, and between two pictures at most every 30 ms)
