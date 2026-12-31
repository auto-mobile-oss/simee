// The 3D module in headless Chrome, on WebGPU in software. $SCENE_CHECKS is the folder `player/build.sh --checks`
// prints, $CHROME_BIN the browser (scripts/chrome-fetch.sh).
import assert from "node:assert/strict";
import { copyFileSync } from "node:fs";
import path from "node:path";
import test, { after, before } from "node:test";
import { launch } from "../../../test/chrome.mjs";
import { serve } from "../../../test/server.mjs";
import { SOFTWARE } from "../../../test/webgpu.mjs";

let chrome;
let server;
before(async () => {
  const root = process.env.SCENE_CHECKS;
  assert.ok(root, "SCENE_CHECKS isn't set: SCENE_CHECKS=$(player/build.sh --checks | tail -n 1)");
  copyFileSync(path.join(import.meta.dirname, "scene.html"), path.join(root, "scene.html"));
  server = await serve(root);
  chrome = await launch(SOFTWARE);
});
after(async () => {
  await chrome?.close();
  await server?.close();
});

const check = (name, browser = chrome) =>
  browser.read(`${server.url}/scene.html`, `window.check?.("${name}")`, 120_000);

test("a foldable shut, half open and open: each glass has its picture, as the offscreen renderer draws it", async (t) => {
  const { rows, body, displays, held, stats } = await check("draws");
  t.diagnostic(JSON.stringify({ rows, stats }));
  assert.equal(body, "iPhone-Duo");
  assert.deepEqual([...displays].sort(), ["inner", "outer"]);
  assert.deepEqual(held, [5, 7]);
  for (const [name, r] of Object.entries(rows)) {
    assert.deepEqual([r.drew, r.again], ["drawn", "same"], name);
    assert.deepEqual(r.corner.map((v, k) => Math.abs(v - [40, 44, 52][k]) <= 1), [true, true, true], `${name}: the background, ${r.corner}`);
    assert.equal(r.beside, "none", name);
    // The canvas draws a mesh with fewer small parts on a software adapter, and the GPU makes its mips.
    assert.ok(r.far < 0.06 && r.mean < 2.5, `${name}: ${r.far} of the pixels are off, ${r.mean} on average`);
  }
  assert.ok(rows.folded.red > 5000 && rows.folded.blue === 0, JSON.stringify(rows.folded));
  assert.equal(rows.folded.middle.display, "outer");
  for (const name of ["half open", "open"]) {
    assert.ok(rows[name].blue > 5000 && rows[name].red === 0, JSON.stringify(rows[name]));
    const { display, u, v } = rows[name].middle;
    assert.equal(display, "inner");
    // Half open, the middle of the canvas is somewhere on the half that faces the camera.
    const reach = name === "open" ? 0.2 : 0.5;
    assert.ok(Math.abs(u - 0.5) < reach && Math.abs(v - 0.5) < 0.2, `${name}: ${u}, ${v}`);
  }
  assert.equal(stats.draws, 3);
  assert.ok(stats.cpuMs >= 0 && stats.gpuBytes > 1e6, JSON.stringify(stats));
});

test("a pause around the fold shows what a seek shows", async () => {
  const { differ, waits } = await check("pauses");
  assert.deepEqual(differ, []);
  assert.ok(waits > 0, "playing draws less often than the page's animation frames");
});

test("part of a frame, a closed frame and dark glass", async () => {
  const r = await check("pictures");
  const none = { red: 0, blue: 0 };
  assert.deepEqual(r.empty, none);
  assert.ok(r.right.blue > 5000 && r.right.red === 0, JSON.stringify(r.right));
  assert.ok(r.left.red > 5000 && r.left.blue === 0, JSON.stringify(r.left));
  assert.deepEqual(r.off, none);
  assert.deepEqual(r.on, r.left);
  assert.equal(r.closed, "Error");
  assert.deepEqual(r.after, [none, "none"]);
  assert.deepEqual(r.dark, none);
  assert.equal(r.unknown, "Error:undefined");
});

test("the camera by itself, by hand and by a script", async () => {
  const r = await check("camera");
  assert.deepEqual(r.moving, [true, false]);
  assert.ok(Math.abs(r.orbited.yaw - r.auto.yaw - 0.5 * (180 / Math.PI)) < 0.1, JSON.stringify(r));
  assert.deepEqual([r.mode, r.script], ["free", "script"]);
  assert.equal(r.skipped.length, 1);
  assert.match(r.wrong, /^step 1: `zoom`/);
});

test("30 scenes opened and freed leave no memory behind", async (t) => {
  const r = await check("mounts");
  t.diagnostic(JSON.stringify(r));
  assert.equal(r.late, r.early);
  assert.deepEqual(r.alive[1], r.alive[0], "textures and buffers that nothing destroyed");
  assert.equal(r.gpuBytes.length, 1);
  assert.equal(r.failed, "none");
});

test("a lost device is told once, and another takes over with the same camera", async () => {
  const r = await check("lost");
  assert.deepEqual(r.heard, ["device-lost"]);
  assert.equal(r.failed, "device-lost");
  assert.equal(r.draw, "SceneError:device-lost");
  assert.equal(r.second, "SceneError:device-lost");
  assert.equal(r.held, "none");
  assert.equal(r.drew, "drawn");
  assert.ok(r.colors.blue > 3000, JSON.stringify(r.colors));
  assert.ok(r.sameCamera);
  assert.deepEqual(r.heardAtEnd, ["device-lost"]);
});

test("a frame the browser can't copy to the GPU goes by a canvas and looks the same", async (t) => {
  const r = await check("ways");
  t.diagnostic(JSON.stringify(r));
  // This browser's own way is either; the page then takes the direct one away.
  assert.equal(new Set(r.first).size, 1);
  assert.deepEqual(r.second, ["canvas", "canvas"]);
  assert.equal(r.once, 1, "the direct way is tried once for a device");
  for (const far of r.differ) assert.ok(far < 0.02, `${far} of the pixels are off`);
  for (const lit of r.lit) assert.ok(lit > 5000, `${lit} pixels of the picture`);
  assert.ok(r.apart, "a part of the frame is another picture");
  assert.match(r.neither.error, /refused/);
  assert.deepEqual([r.neither.held, r.neither.copies, r.neither.lit], ["none", "direct", 0]);
});

test("wrong calls and a canvas others touch leave a scene that draws", async () => {
  const r = await check("robust");
  assert.deepEqual(r.wrong, ["TypeError:undefined", ...Array(6).fill("Error:undefined")]);
  assert.equal(r.after, "drawn");
  assert.deepEqual(r.waits, ["wait", true]);
  assert.deepEqual(r.resized, ["drawn", 320, "same"]);
  assert.deepEqual(r.unconfigured, ["drawn", true]);
  assert.equal(r.earlier, "Error:undefined");
  assert.deepEqual(r.later, ["drawn", true]);
  assert.deepEqual(r.heard, ["gpu-error"], "each scene hears of the end once, and a freed one doesn't");
});

test("no body and no WebGPU have their reasons", async () => {
  assert.deepEqual(await check("reasons"), {
    nobody: "SceneError:no-body",
    sizes: Array(3).fill("SceneError:no-body"),
    good: "drawn",
    junk: "SceneError:no-body",
  });
  const without = await launch(["--disable-features=WebGPU,WebGPUService", "--disable-blink-features=WebGPU"]);
  try {
    assert.deepEqual(await check("missing", without), { open: "SceneError:no-webgpu", gpu: "SceneError:no-webgpu" });
  } finally {
    await without.close();
  }
});
