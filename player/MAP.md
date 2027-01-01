# player: map

<!-- One bullet per part, sorted by name. Each crate's modules are in its own MAP.md, which scripts/check-map.py checks against its `src/`. -->

The web player for recordings (#6293): Rust compiled to wasm under a React and shadcn interface, 3D where the browser has WebGPU and flat video elsewhere. A Cargo workspace of its own, on the same Rune rev as `desktop/` and `website/`, and one npm package. Nothing in it is published. How to build and check it: `docs/development.md` "The web player".

- `build.sh`: both wasm modules, then the package's JavaScript, into `js/`; refuses a module that builds Rune's interface code; ends with the size check. `--wasm` needs no npm package
- `core-web/`: the core wasm module, without 3D; [core-web/MAP.md](core-web/MAP.md)
- `js/`: the npm package. Its name is in `js/package.json` alone (and the lock file npm writes from it): scripts and tests read it from there. `src/` is TypeScript that `tsc` compiles to `dist/`; `wasm/` is what `build.sh` leaves; git ignores both
- `scene-web/`: the 3D wasm module, fetched only once a WebGPU adapter is found; [scene-web/MAP.md](scene-web/MAP.md)
- `scene/`: the 3D device scene, one copy for the desktop, the website and the player; [scene/MAP.md](scene/MAP.md)
- `size.json`: the most gzipped bytes each part may have
- `test/`: Node's own test runner and no package (`*.test.mjs` run in ci.yml's `checks` too): `packages.mjs` (what `js/` may install), `size.mjs` (the size check), `server.mjs` and `chrome.mjs` (a page server and the pinned headless Chrome), `webgpu.mjs` with `webgpu.html` (whether that Chrome can draw with WebGPU), `recording.mjs` (reads a recording's folder as a page does), `corpus.json` (what the native reader makes of the committed recordings), `built/` (the package after a build; `core.test.mjs` compares the core module with `corpus.json`)
