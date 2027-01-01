# player: map

<!-- One bullet per part, sorted by name. Each crate's modules are in its own MAP.md, which scripts/check-map.py checks against its `src/`. -->

The web player for recordings (#6293): Rust compiled to wasm under a React and shadcn interface, 3D where the browser has WebGPU and flat video elsewhere. A Cargo workspace of its own, on the same Rune rev as `desktop/` and `website/`, and one npm package, which releases publish once npm is set up (`docs/release-packages.md` "Web player"). How to build and check it: `docs/development.md` "The web player".

- `build.sh`: both wasm modules, then the package's JavaScript, into `js/`; refuses a module that builds Rune's interface code; ends with the size check. `--wasm` needs no npm package
- `consumer/`: two pages as somebody else would write them, for the packed tarball: `react/` (Vite, React, TypeScript, a lock file of its own) and `element/` (the custom element, no bundler)
- `core-web/`: the core wasm module, without 3D; [core-web/MAP.md](core-web/MAP.md)
- `js/`: the npm package. Its name is in `js/package.json` alone (and the lock file npm writes from it): scripts and tests read it from there. `src/` is TypeScript that `tsc` compiles to `dist/`; `wasm/` is what `build.sh` leaves; git ignores both
- `js/src/decode.ts`: the video as decoded frames, WebCodecs over the core module's index: seeks that become one, frames decoded ahead (more for a decoder that is slow but works on many at a time), frames that came too late told apart from ones the browser gave no animation frame for, the still for the glass that is off
- `js/src/element.ts`: `<simee-player>`, for a page without React
- `js/src/engine.ts`: the player behind the `Player` interface: opening, the one animation-frame loop, seeking, keys, the state, a recording that grows or was replaced, `dispose`
- `js/src/errors.ts`: `PlayerError` with its codes, and `visible`, which writes out the characters that hide or turn around text
- `js/src/events.ts`: listeners
- `js/src/files.ts`: a recording's files over HTTP or a page's own `RecordingSource`: ranges in blocks, retries, a request that hangs made again, abort, tracks as they come in, a file that changed; `signedSource`
- `js/src/index.ts`: the public entry; `js/src/react.tsx`: the React one (`SimeePlayer`, `usePlayer`, `usePlayerState`, `useTick`)
- `js/src/lanes.ts`: the timeline's two canvases, painted from the core module's drawing, and the pointer over them
- `js/src/modules.ts`: loads the two wasm modules, once
- `js/src/mount.ts`: picture, timeline and the browser's own controls, for the element and `SimeePlayer`
- `js/src/page.ts`: the page's shadcn colors, and when something was painted
- `js/src/scene.ts`: the seam for the 3D view, which says why the picture is flat until there is one
- `js/src/sound.ts`: the sound in time with the picture: Opus through WebCodecs or PCM as buffers on the page's audio clock, which the playhead follows while it sounds; when the browser lets it play, silence for what is missing or damaged
- `js/src/stage.ts`: the flat picture: each screen the recording shows, side by side, the one that is off dimmed
- `js/src/types.ts`: the public types
- `pack.mjs`: the npm tarball, from what `build.sh` left: the published `package.json`, the licenses of the crates in the wasm, the README. Publishes nothing
- `scene-web/`: the 3D wasm module, fetched only once a WebGPU adapter is found; [scene-web/MAP.md](scene-web/MAP.md)
- `scene/`: the 3D device scene, one copy for the desktop, the website and the player; [scene/MAP.md](scene/MAP.md)
- `size.json`: the most gzipped bytes each part may have
- `test/`: Node's own test runner and no package (`*.test.mjs` run in ci.yml's `checks` too): `packages.mjs` (what `js/` may install), `size.mjs` (the size check), `server.mjs` and `chrome.mjs` (a page server and the pinned headless Chrome), `webgpu.mjs` with `webgpu.html` (whether that Chrome can draw with WebGPU), `recording.mjs` (reads a recording's folder as a page does), `corpus.json` (what the native reader makes of the committed recordings), `source.mjs` (imports `js/src` without a build), `fakes.mjs` (a WebCodecs, a Web Audio and a server in memory), `page.mjs` (just enough of a page for the engine to run in Node), `consumer/` (the packed tarball installed in copies of `consumer/`'s pages outside the repository, type-checked, built, and played in Chrome under a strict Content-Security-Policy), `built/` (the package after a build; `core.test.mjs` compares the core module with `corpus.json`, `decode.test.mjs` decodes the committed recordings, `engine.test.mjs` runs the engine on them in `page.mjs`, `sound.test.mjs` plays their sound on a made-up audio clock, `stopped.test.mjs` has the core module panic), `browser/` (the player in the pinned Chrome, bundled by Vite under a strict Content-Security-Policy, and `measure.mjs`)
