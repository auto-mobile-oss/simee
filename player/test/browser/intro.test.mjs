// The committed recording of a fold with the camera script beside it (#6297), in the pinned headless Chrome as scene.test.mjs runs:
// the camera and the fold at each moment of `fold-pixel.intro.camera.json`, which `scene_record`'s own test of the same recording and
// script (crates/sim-api/src/scene_record/tests.rs) finds there too.
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test, { after, before } from "node:test";
import { launch } from "../chrome.mjs";
import { serve } from "../server.mjs";
import { SOFTWARE } from "../webgpu.mjs";
import { build } from "./build.mjs";

const recordings = path.resolve(import.meta.dirname, "../../../crates/sim-recording/testdata/recordings");
const read = (name) => JSON.parse(readFileSync(path.join(recordings, name)));
const corpus = path.join(recordings, "v1");

let [dir, server, chrome] = [];
before(async () => {
  dir = mkdtempSync(path.join(tmpdir(), "player-intro-"));
  await build(dir);
  server = await serve(dir, {
    answer: async (name) => {
      const at = path.join(corpus, name.slice(3));
      return name.startsWith("/r/") && at.startsWith(corpus + path.sep) ? { body: readFileSync(at) } : undefined;
    },
  });
  chrome = await launch(process.env.CHROME_FLAGS?.split(" ").filter(Boolean) ?? SOFTWARE);
}, { timeout: 240_000 });
after(async () => {
  await chrome?.close();
  await server?.close();
  if (dir) rmSync(dir, { recursive: true, force: true });
});

test("a recorded fold with its camera script is the scripted intro, as scene_record has it", { timeout: 240_000 }, async (t) => {
  const [script, { moments }] = [read("fold-pixel.intro.json"), read("fold-pixel.intro.camera.json")];
  const tab = await chrome.open(`${server.url}/index.html`);
  t.after(() => tab.close());
  const run = (f, ...args) => tab.read(`window.page && (${f})(window.page, ...${JSON.stringify(args)})`, 200_000);
  const got = await run(async (page, cameraScript, times) => {
    const SLOW_MS = 40_000;
    const one = await page.mount({ src: "/r/fold-pixel", view: "3d", cameraScript });
    let [camera, device] = [null, null];
    one.p.on("camerachange", (e) => (camera = e.camera));
    one.p.onTick((tick) => (device = tick.device));
    await one.until((s) => s.view === "3d" || s.flat, SLOW_MS);
    /** Waits until nothing was drawn for a while. */
    const still = async () => {
      let [draws, since, frames] = [-1, 0, 0];
      for (const end = performance.now() + SLOW_MS; frames < 5 || performance.now() - since < 300; frames++) {
        await new Promise(requestAnimationFrame);
        const now = one.p.stats().draws;
        if (now !== draws) [draws, since, frames] = [now, performance.now(), 0];
        if (performance.now() > end) throw new Error(`still drawing: ${draws}`);
      }
    };
    const at = async (tNs) => {
      await one.p.seek(tNs);
      await still();
      return { camera, device };
    };
    // Somewhere else first: the camera is told only when it moved.
    await at(2e9);
    const sought = [];
    for (const ms of times) sought.push(await at(ms * 1e6));
    // Played there, it is where a seek to the same time has it.
    await at(0);
    one.p.play();
    await one.until((s) => s.tNs > 1.3e9, SLOW_MS);
    one.p.pause();
    await still();
    const played = { tNs: one.p.getState().tNs, camera };
    await at(0);
    const again = (await at(played.tNs)).camera;
    return { sought, played, again, state: one.p.getState(), errors: page.errors };
  }, script, moments.map((m) => m.t_ms));
  assert.deepEqual([got.state.view, got.state.flat, got.state.error, got.errors], ["3d", null, null, []]);
  assert.deepEqual([got.state.camera, got.state.cameraScript], ["script", { name: script.name, skipped: [] }]);
  const near = (is, want, what) => {
    for (const k of Object.keys(want)) assert.ok(Math.abs(is[k] - want[k]) < 1e-3, `${what}: ${JSON.stringify(is)}, not ${JSON.stringify(want)}`);
  };
  for (const [i, { t_ms, screen, hinge, yaw, pitch, zoom, pan_x: panX, pan_y: panY }] of moments.entries()) {
    const { camera, device } = got.sought[i];
    near(camera, { yaw, pitch, zoom, panX, panY }, `the camera at ${t_ms} ms`);
    // The recording's first row comes a little after its start.
    near({ hinge: device?.angle ?? 0 }, { hinge }, `the hinge at ${t_ms} ms`);
    assert.equal(device?.display ?? "outer", screen.toLowerCase(), `the screen at ${t_ms} ms`);
  }
  near(got.again, got.played.camera, `a seek to ${got.played.tNs} ns`);
});
