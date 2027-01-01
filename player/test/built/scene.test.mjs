// The engine's 3D view on a stand-in for its module: when it opens, what it is given, and when it gives way to the flat
// picture. Run after a build.
import assert from "node:assert/strict";
import test, { beforeEach } from "node:test";
import { codecs, files, manifest, player, pointer, queries, sight, sleep, until } from "../page.mjs";
import { failure, lose, stage } from "../scene.mjs";

const [, unfolded] = manifest(files("fold-duo")).video.pictures;
const LATE = unfolded.t_ns + 5e8;
let adapter = {};
Object.defineProperty(navigator, "gpu", { configurable: true, value: { requestAdapter: async () => adapter } });

beforeEach(() => {
  Object.assign(stage, { scenes: [], gpus: [], handles: 0, before: {}, displays: ["outer", "inner"] });
  adapter = {};
});

const shows = (p, view = "3d") => until(() => p.getState().view === view);
const glass = (p, name) => p.stage.children.find((c) => c.attributes["aria-label"].includes(`${name} screen`));
const key = (p, key, { shiftKey = false } = {}) => p.key(Object.assign(new Event("keydown"), { key, shiftKey }));
async function solid(t, options = {}) {
  const got = await player(t, "fold-duo", { view: "3d", ...options });
  await shows(got.p);
  return { ...got, scene: stage.scenes.at(-1) };
}

test("3D opens once the recording is there, and takes every picture from the flat view", async (t) => {
  const { p, events } = await player(t, "fold-duo", { view: undefined });
  assert.deepEqual([p.getState().asked, p.getState().view], ["auto", "2d"], "ready doesn't wait for it");
  await shows(p);
  assert.deepEqual(events, ["ready", "3d"]);
  const [scene] = stage.scenes;
  await p.seek(LATE);
  await until(() => scene.drawn.at(-1).pictures.outer !== undefined && scene.drawn.at(-1).live === "inner");
  const before = glass(p, "inner").shown;
  await p.seek(LATE + 5e8);
  await until(() => scene.drawn.at(-1).tNs === LATE + 5e8);
  assert.equal(glass(p, "inner").shown, before, "nobody sees the flat one");
  const { hinge, on, playing, width, height } = scene.drawn.at(-1);
  assert.ok(hinge > 90, `${hinge}`);
  assert.deepEqual([on, playing, width, height], [true, false, 600, 400]);
  assert.ok(p.stats().gpuBytes > 0 && p.stats().draws > 0);
  await p.setView("2d");
  assert.notEqual(glass(p, "inner").shown, before, "the flat one has the picture of now");
  assert.deepEqual([p.getState().view, p.getState().flat, p.stats().gpuBytes, scene.canvas.removed], ["2d", null, 0, true]);
  assert.deepEqual(events, ["ready", "3d", "2d"]);
  await p.setView("3d");
  assert.deepEqual([p.getState().view, stage.scenes.length], ["3d", 1], "the scene goes on, with its camera");
  assert.deepEqual(Object.keys(scene.drawn.at(-1).pictures).sort(), ["inner", "outer"]);
});

test("at rest nothing is drawn, and after playing the pictures are those of a seek", async (t) => {
  const { p, scene } = await solid(t);
  await p.seek(unfolded.t_ns - 2e8);
  p.play();
  await until(() => p.getState().tNs > unfolded.t_ns + 2e8);
  p.pause();
  await until(() => !p.getState().playing);
  await sleep(200);
  const rest = scene.drawn.at(-1);
  const drawings = scene.drawn.length;
  await sleep(150);
  assert.equal(scene.drawn.length, drawings);
  await p.seek(0);
  await p.seek(rest.tNs);
  await until(() => scene.drawn.at(-1).tNs === rest.tNs && Object.keys(scene.drawn.at(-1).pictures).length === 2);
  assert.deepEqual(rest.pictures, scene.drawn.at(-1).pictures);
});

test("a frame that came too late doesn't stay on the glass that went off", async (t) => {
  const { p, scene } = await solid(t);
  await p.seek(unfolded.t_ns - 3e8);
  let blocked = false;
  // No animation frame comes for the last picture before the screens change.
  p.onTick(({ tNs }) => {
    if (blocked || tNs < unfolded.t_ns - 6e7) return;
    blocked = true;
    for (const end = performance.now() + 90; performance.now() < end; );
  });
  p.play();
  await until(() => scene.drawn.at(-1).live === "inner");
  const { outer } = scene.drawn.at(-1).pictures;
  p.pause();
  await until(() => !p.getState().playing);
  await sleep(200);
  const { tNs, pictures } = scene.drawn.at(-1);
  await p.seek(0);
  await p.seek(tNs);
  await until(() => scene.drawn.at(-1).tNs === tNs && scene.drawn.at(-1).pictures.outer);
  assert.ok(outer < pictures.outer, `${outer} was the last one shown, and ${pictures.outer} is the last there is`);
  assert.deepEqual(pictures, scene.drawn.at(-1).pictures);
});

test("without what 3D needs the picture is flat, with the reason, and the scene isn't fetched", async (t) => {
  for (const [view, found, reason] of [["3d", null, "no-webgpu"], ["auto", { info: { isFallbackAdapter: true } }, "no-webgpu"], ["3d", { info: { isFallbackAdapter: true } }, null]]) {
    adapter = found;
    stage.scenes = [];
    const { p, events } = await player(t, "fold-duo", { view });
    await until(() => p.getState().view === "3d" || p.getState().flat);
    assert.equal(p.getState().flat?.reason ?? null, reason);
    assert.equal(stage.scenes.length, reason ? 0 : 1);
    assert.deepEqual(events, ["ready", reason ? `2d ${reason}` : "3d"]);
    assert.equal(p.getState().error, null);
    p.dispose();
  }
});

test("a device without a 3D model, or one with other screens, is flat", async (t) => {
  stage.before.scene = () => {
    throw failure("no-body", "no model");
  };
  const { p } = await player(t, "fold-duo", { view: "3d" });
  await until(() => p.getState().flat);
  assert.deepEqual(p.getState().flat, { reason: "no-body", message: "no model" });
  stage.before = {};
  stage.displays = ["inner"];
  await p.setView("3d");
  assert.equal(p.getState().flat.reason, "no-body");
  assert.ok(stage.scenes[0].freed);
  p.dispose();
  await until(() => stage.handles === 0);
});

test("a lost device leaves the flat picture playing, and asking again opens another", async (t) => {
  const { p, events, scene } = await solid(t);
  p.play();
  await until(() => p.getState().tNs > 2e8);
  lose(stage.gpus[0]);
  assert.deepEqual([p.getState().view, p.getState().flat.reason, p.getState().playing], ["2d", "device-lost", true]);
  const { tNs } = p.getState();
  await until(() => p.getState().tNs > tNs + 3e8);
  assert.ok(glass(p, "outer").shown);
  assert.equal(p.getState().error, null);
  await p.setView("3d");
  assert.deepEqual([p.getState().view, p.getState().flat, stage.gpus.length, stage.scenes.length], ["3d", null, 2, 1]);
  assert.ok(scene.drawn.length > 0);
  assert.deepEqual(events, ["ready", "3d", "2d device-lost", "3d"]);
});

test("a 3D module that stops ends the view and not the player", async (t) => {
  const { p } = await solid(t);
  stage.before.draw = () => {
    throw new WebAssembly.RuntimeError("unreachable");
  };
  await p.seek(LATE);
  await until(() => p.getState().flat);
  assert.deepEqual([p.getState().flat.reason, p.getState().status, p.getState().error], ["gpu-error", "ready", null]);
  stage.before = {};
  const { frameTNs } = await p.seek(LATE + 5e8);
  assert.ok(frameTNs > LATE);
  await p.setView("3d");
  assert.equal(p.getState().flat.reason, "gpu-error");
});

test("out of sight for a while, a player gives its GPU memory back and says nothing", async (t) => {
  const { p, events, scene } = await solid(t);
  sight(p.stage, false);
  await sleep(300);
  assert.ok(scene.holds, "a page scrolled by a little keeps it");
  sight(p.stage, true);
  sight(p.stage, false);
  await until(() => !scene.holds);
  assert.deepEqual([p.getState().view, p.stats().gpuBytes], ["3d", 0]);
  await p.seek(LATE);
  sight(p.stage, true);
  await until(() => scene.holds && scene.drawn.at(-1).tNs === LATE && scene.drawn.at(-1).pictures.inner);
  document.hidden = true;
  document.dispatchEvent(new Event("visibilitychange"));
  await until(() => !scene.holds);
  document.hidden = false;
  document.dispatchEvent(new Event("visibilitychange"));
  await until(() => scene.holds);
  assert.deepEqual(events, ["ready", "3d"]);
});

test("players of a page share one device, which goes with the last of them", async (t) => {
  const all = await Promise.all([0, 1, 2].map(() => solid(t)));
  assert.equal(stage.gpus.length, 1);
  assert.equal(stage.scenes.length, 3);
  lose(stage.gpus[0]);
  await Promise.all(all.map(({ p }) => p.setView("3d")));
  assert.equal(stage.gpus.length, 2);
  for (const { p } of all) p.dispose();
  await until(() => stage.handles === 0);
  assert.ok(stage.scenes.every((s) => s.freed));
});

test("closed or set to flat while 3D is on its way, nothing of it is left", async (t) => {
  for (const at of ["gpu", "scene"]) {
    for (const how of ["dispose", "flat"]) {
      stage.scenes = [];
      stage.before = { [at]: () => sleep(80) };
      const { p, events } = await player(t, "fold-duo", { view: "3d" });
      await sleep(30);
      if (how === "dispose") p.dispose();
      else await p.setView("2d");
      await sleep(150);
      assert.ok(stage.scenes.every((s) => s.freed), `${at} ${how}`);
      assert.deepEqual(events, ["ready"]);
      p.dispose();
      await until(() => stage.handles === 0);
    }
  }
});

test("the camera follows what the page and the viewer ask for", async (t) => {
  const { p, scene } = await solid(t);
  const camera = () => [p.getState().camera, p.getState().cameraView];
  const moves = [];
  p.on("camerachange", (e) => moves.push(e));
  assert.deepEqual(camera(), ["auto", null]);
  p.setCamera("back");
  assert.deepEqual([camera(), scene.calls.at(-1)], [["free", "back"], ["look", "back"]]);
  assert.ok(key(p, "3"));
  assert.deepEqual(camera(), ["free", "side"]);
  assert.ok(key(p, "a"));
  assert.deepEqual([camera(), scene.calls.at(-1)], [["free", null], ["orbit", -12, 0]]);
  assert.ok(key(p, "D", { shiftKey: true }));
  assert.equal(scene.calls.at(-1)[0], "pan");
  await until(() => moves.length > 0);
  assert.deepEqual([moves[0].mode, moves[0].camera.yaw], ["free", -12]);
  assert.ok(key(p, "c"));
  assert.deepEqual(camera(), ["auto", null]);
  await p.setView("2d");
  assert.equal(key(p, "a"), false, "not a key of the flat picture");
});

test("a drag turns the device, a click plays, and the page keeps its wheel", async (t) => {
  const { p, scene } = await solid(t);
  const on = p.stage;
  const wheel = (o) => {
    const e = Object.assign(new Event("wheel", { cancelable: true }), { deltaY: 10, deltaMode: 0, ctrlKey: false, metaKey: false, ...o });
    on.dispatchEvent(e);
    return e.defaultPrevented;
  };
  pointer(p, "pointerdown", 100, { on });
  pointer(p, "pointermove", 102, { on });
  assert.equal(scene.calls.at(-1)[0], "setCamera", "a hand isn't that still");
  pointer(p, "pointermove", 130, { on });
  assert.deepEqual(scene.calls.at(-1), ["orbit", 30, 0]);
  pointer(p, "pointerup", 130, { on });
  // That the drag's click plays nothing takes a browser's order of listeners (browser/scene.test.mjs).
  pointer(p, "pointerdown", 100, { on, id: 1 });
  pointer(p, "pointerdown", 200, { on, id: 2 });
  pointer(p, "pointermove", 300, { on, id: 2 });
  assert.deepEqual(scene.calls.slice(-2), [["zoom", 1], ["pan", 50, 0]]);
  pointer(p, "pointerup", 300, { on, id: 2 });
  pointer(p, "pointerup", 100, { on, id: 1 });
  pointer(p, "pointerdown", 100, { on });
  pointer(p, "pointerup", 100, { on });
  on.dispatchEvent(new Event("click"));
  await until(() => p.getState().playing);
  const calls = scene.calls.length;
  assert.equal(wheel({}), false);
  assert.equal(scene.calls.length, calls);
  assert.equal(wheel({ ctrlKey: true }), true);
  assert.equal(scene.calls.at(-1)[0], "zoom");
});

test("a script moves the camera until a hand does, and a wrong one is an error of the page's", async (t) => {
  const cameraScript = { name: "tour", steps: [{ view: "back" }, { finish: "gold" }] };
  const { p, events, scene } = await solid(t, { cameraScript });
  assert.deepEqual([p.getState().camera, p.getState().cameraScript], ["script", { name: "tour", skipped: ["step 1: finish"] }]);
  assert.equal(typeof scene.hinge, "number");
  key(p, "w");
  assert.equal(p.getState().camera, "free");
  key(p, "c");
  assert.equal(p.getState().camera, "script");
  p.setCamera({ script: {} });
  assert.deepEqual([p.getState().camera, p.getState().cameraScript, p.getState().error.code], ["auto", null, "format"]);
  assert.match(p.getState().error.message, /script: steps/);
  assert.deepEqual(events.slice(1), ["3d", "format"]);
  assert.equal(p.getState().view, "3d");
});

test("a viewer who asks for less motion gets it, and the theme is the background", async (t) => {
  const { p, scene } = await solid(t);
  assert.equal(scene.reduced, false);
  const query = queries.findLast((q) => q.media.includes("reduced-motion"));
  query.matches = true;
  query.dispatchEvent(new Event("change"));
  assert.equal(scene.reduced, true);
  assert.equal(scene.background.length, 3);
  assert.equal(codecs.decoders.length > 0 && p.getState().error, null);
});

test("the recording's touches are painted on the glass that is on", async (t) => {
  const { p, scene } = await solid(t);
  await p.seek(4.5e8);
  await until(() => scene.touched === "outer");
});
