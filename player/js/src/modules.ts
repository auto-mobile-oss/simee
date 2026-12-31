// Loads the package's two wasm modules. `scene` is a file of its own that nothing fetches until `loadScene` runs, so a
// page without WebGPU, or one that never opens the 3D view, doesn't download it. Importing this file touches no
// browser API, so a server can render a page that uses the player.

export type CoreModule = typeof import("../wasm/core/core_web.js");
export type SceneModule = typeof import("../wasm/scene/scene_web.js");

let core: Promise<CoreModule> | undefined;
let scene: Promise<SceneModule> | undefined;

/** The reader and timeline module, loaded once for the page. A failed load can be tried again. */
export function loadCore(): Promise<CoreModule> {
  core ??= import("../wasm/core/core_web.js").then(async (m) => {
    await m.default();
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
