// Loads the package's two wasm modules. `scene` is a file of its own that nothing fetches until `loadScene` runs, so a
// page without WebGPU, or one that never opens the 3D view, doesn't download it. Importing this file touches no
// browser API, so a server can render a page that uses the player.

import { PlayerError } from "./errors.js";

export type CoreModule = typeof import("../wasm/core/core_web.js");
export type SceneModule = typeof import("../wasm/scene/scene_web.js");

/** The package's own, as `package.json` has it: a test compares them. */
export const VERSION = "0.7.1";

let core: Promise<CoreModule> | undefined;
let scene: Promise<SceneModule> | undefined;

/** Why the core module can't be used any more: a panic stops it for every player of the page. */
let stopped: Error | undefined;

/** Whether `e`, or what caused it, says that the core module stopped; no player uses it from then on. */
export function stops(e: unknown): boolean {
  let cause = e;
  while (cause instanceof PlayerError) cause = cause.cause;
  if (!(cause instanceof WebAssembly.RuntimeError)) return false;
  stopped ??= new Error("the player's reader stopped; load the page again", { cause });
  return true;
}

/** The reader and timeline module, loaded once for the page. A failed load can be tried again. */
export function loadCore(): Promise<CoreModule> {
  if (stopped) return Promise.reject(stopped);
  core ??= import("../wasm/core/core_web.js").then(async (m) => {
    await m.default();
    // A cache or a bundler may serve files of two versions.
    if (m.version() !== VERSION) throw new PlayerError("version", `the player is ${VERSION} and its wasm module ${m.version()}`);
    return m;
  });
  core.catch(() => (core = undefined));
  return core;
}

/** The 3D module, loaded once for the page. Call it only after an adapter was found. */
export function loadScene(): Promise<SceneModule> {
  scene ??= import("../wasm/scene/scene_web.js").then(async (m) => {
    await m.default();
    return m;
  });
  scene.catch(() => (scene = undefined));
  return scene;
}
