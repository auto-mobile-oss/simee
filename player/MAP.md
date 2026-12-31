# player: map

<!-- One bullet per part, sorted by name. Each crate's modules are in its own MAP.md, which scripts/check-map.py checks against its `src/`. -->

The web player for recordings (#6293): Rust compiled to wasm under a React and shadcn interface, 3D where the browser has WebGPU and flat video elsewhere. A Cargo workspace of its own, on the same Rune rev as `desktop/` and `website/`, and one npm package. Nothing in it is published. How to build and check it: `docs/development.md` "The web player".

- `build.sh`: both wasm modules, then the package's JavaScript, into `js/`; refuses a module that builds Rune's interface code; ends with the size check. `--wasm` needs no npm package
- `core-web/`: the core wasm module, without 3D; [core-web/MAP.md](core-web/MAP.md)
- `example/`: a page of a test dashboard (Vite, React, Tailwind, shadcn's default theme) around the parts of `registry/`, on the committed recordings; for development and the browser tests, never published. It has no packages of its own: `packages.mjs` takes `js/`'s, `build.mjs` builds it, `app/components/ui/` are shadcn's components (MIT, `LICENSE.md` there)
- `js/`: the npm package. Its name is in `js/package.json` (and the lock file npm writes from it), where scripts and tests read it, and in the imports of `registry/` and `example/`; `test/registry.test.mjs` compares the registry's with it. `src/` is TypeScript that `tsc` compiles to `dist/`; `wasm/` is what `build.sh` leaves; git ignores both
- `js/src/decode.ts`: the video as decoded frames, WebCodecs over the core module's index: seeks that become one, frames decoded ahead, frames that came too late told apart from ones the browser gave no animation frame for, the still for the glass that is off
- `js/src/element.ts`: `<simee-player>`, for a page without React
- `js/src/engine.ts`: the player behind the `Player` interface: opening, the one animation-frame loop, seeking, keys, the state, a recording that grows or was replaced, `dispose`
- `js/src/errors.ts`: `PlayerError` with its codes, and `visible`, which writes out the characters that hide or turn around text
- `js/src/events.ts`: listeners
- `js/src/files.ts`: a recording's files over HTTP or a page's own `RecordingSource`: ranges in blocks, retries, abort, tracks as they come in, a file that changed; `signedSource`
- `js/src/index.ts`: the public entry; `js/src/react.tsx`: the React one (`SimeePlayer`, `usePlayer`, `usePlayerState`, `useTick`)
- `js/src/lanes.ts`: the timeline's two canvases, painted from the core module's drawing, and the pointer over them
- `js/src/modules.ts`: loads the two wasm modules, once
- `js/src/mount.ts`: picture, timeline and the browser's own controls, for the element and `SimeePlayer`
- `js/src/page.ts`: the page's shadcn colors, and when something was painted
- `js/src/scene.ts`: the seam for the 3D view, which says why the picture is flat until there is one
- `js/src/stage.ts`: the flat picture: each screen the recording shows, side by side, the one that is off dimmed
- `js/src/types.ts`: the public types
- `registry/`: the player's React and shadcn parts as source that a dashboard copies with shadcn's CLI and owns. `registry.json` lists the one item, `recording-player`, with its files and the shadcn components it needs; `build.mjs` writes the file that the CLI installs. The parts take a `Player` and import only the npm package, lucide's icons and shadcn's components
- `registry/recording-player/`: `recording-player.tsx` (all of it in its layout, the keys), `recording-stage.tsx` (the picture, loading, failure), `recording-transport.tsx`, `recording-slider.tsx`, `recording-view.tsx` (2D, 3D, camera), `recording-volume.tsx`, `recording-keys.tsx`, `recording-timeline.tsx`, `recording-range.tsx`, `recording-details.tsx`, `describe-row.ts` (a row in words), `use-recording.tsx` (one part of the state, a key's work, times)
- `scene-web/`: the 3D wasm module, fetched only once a WebGPU adapter is found; [scene-web/MAP.md](scene-web/MAP.md)
- `scene/`: the 3D device scene, one copy for the desktop, the website and the player; [scene/MAP.md](scene/MAP.md)
- `size.json`: the most gzipped bytes each part may have
- `test/`: Node's own test runner and no package (`*.test.mjs` run in ci.yml's `checks` too): `packages.mjs` (what `js/` may install), `size.mjs` (the size check), `registry.test.mjs` (the registry's list, imports and colors against its files), `server.mjs` and `chrome.mjs` (a page server and the pinned headless Chrome), `webgpu.mjs` with `webgpu.html` (whether that Chrome can draw with WebGPU), `recording.mjs` (reads a recording's folder as a page does), `corpus.json` (what the native reader makes of the committed recordings), `source.mjs` (imports `js/src` without a build), `fakes.mjs` (a WebCodecs and a server in memory), `page.mjs` (just enough of a page for the engine to run in Node), `built/` (the package after a build; `core.test.mjs` compares the core module with `corpus.json`, `decode.test.mjs` decodes the committed recordings, `engine.test.mjs` runs the engine on them in `page.mjs`, `stopped.test.mjs` has the core module panic, `parts.test.mjs` type-checks the parts and the example), `browser/` (the player in the pinned Chrome, bundled by Vite under a strict Content-Security-Policy, `parts.test.mjs`: the parts in the example, with real clicks and keys, and `measure.mjs`)
