// The engine's 3D view on a stand-in for its module: when it opens, what it is given, and when it gives way to the flat
// picture. Run after a build.
import assert from "node:assert/strict";
import test, { beforeEach } from "node:test";
import { codecs, encoded, files, manifest, player, pointer, queries, sight, sleep, until } from "../page.mjs";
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
const THEME = {
  dark: false, background: "#ffffff", foreground: "#000000", muted: "#eeeeee", mutedForeground: "#666666", border: "#cccccc", primary: "#000000",
  destructive: "#ff0000", charts: ["#111111", "#222222", "#333333", "#444444", "#555555"], fontFamily: "x",
};
const glass = (p, name) => p.stage.children.find((c) => c.attributes["aria-label"]?.includes(`${name} screen`));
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
  for (const [view, found, reason] of [["3d", null, "no-webgpu"], ["auto", { info: { isFallbackAdapter: true } }, "software"], ["3d", { info: { isFallbackAdapter: true } }, null]]) {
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
  // As the desktop app's ⌘1, ⌘2, ⌘4 and ⌘5.
  for (const [i, view] of ["three_quarter", "front", "face", "side", "back"].entries()) {
    assert.ok(key(p, String(i + 1)));
    assert.deepEqual([camera(), scene.calls.at(-1)], [["free", view], ["look", view]]);
  }
  assert.ok(!key(p, "6"));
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
  assert.deepEqual([p.getState().camera, p.getState().cameraScript.name, p.getState().error.code], ["script", "tour", "format"]);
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

test("a press that was released outside the stage turns nothing when the pointer is back", async (t) => {
  const { p, scene } = await solid(t);
  const on = p.stage;
  pointer(p, "pointerdown", 2, { on });
  // The button went up where the stage doesn't hear of it.
  for (const x of [60, 120]) pointer(p, "pointermove", x, { on, buttons: 0 });
  assert.ok(!scene.calls.some(([name]) => name === "orbit"), JSON.stringify(scene.calls));
  assert.equal(p.getState().camera, "auto");
});

test("a finger that scrolls the page leaves the camera alone, and one that goes sideways turns it", async (t) => {
  const { p, scene } = await solid(t);
  const touch = (type, x, y) => pointer(p, type, x, { on: p.stage, y, pointerType: "touch" });
  touch("pointerdown", 100, 100);
  for (const y of [90, 70, 50]) touch("pointermove", 103, y);
  touch("pointercancel", 103, 50);
  // One that sets out a little sideways, and a pen.
  touch("pointerdown", 100, 100);
  for (const [x, y] of [[105, 97], [108, 86], [109, 60]]) touch("pointermove", x, y);
  touch("pointercancel", 109, 60);
  const pen = (type, x, y) => pointer(p, type, x, { on: p.stage, y, pointerType: "pen" });
  pen("pointerdown", 100, 100);
  pen("pointermove", 101, 80);
  pen("pointercancel", 101, 80);
  assert.ok(!scene.calls.some(([name]) => name === "orbit"));
  assert.equal(p.getState().camera, "auto");
  touch("pointerdown", 100, 100);
  touch("pointermove", 120, 104);
  // Once it turns, it goes where the finger does.
  touch("pointermove", 120, 140);
  touch("pointerup", 120, 140);
  assert.deepEqual(scene.calls.slice(-2), [["orbit", 20, 4], ["orbit", 0, 36]]);
});

test("until a seek's frame is there the whole scene stays with the one on the glass", async (t) => {
  const { p, scene } = await solid(t);
  await until(() => scene.drawn.at(-1).tNs === 0);
  codecs.auto = false;
  t.after(() => (codecs.auto = true));
  let there = false;
  const sought = p.seek(LATE).then(() => (there = true));
  await sleep(100);
  // As a page that redraws it meanwhile.
  p.setTheme({ ...THEME, background: "#102030" });
  await until(() => p.getState().tNs === LATE);
  await sleep(60);
  const { tNs, live, hinge } = scene.drawn.at(-1);
  assert.deepEqual([there, tNs, live, hinge], [false, 0, "outer", scene.drawn[0].hinge]);
  while (!there) {
    codecs.release();
    await sleep(5);
  }
  await sought;
  await until(() => scene.drawn.at(-1).tNs === LATE);
  assert.equal(scene.drawn.at(-1).live, "inner");
  codecs.auto = true;
  // The same frame still, whose time goes on all the same.
  await p.seek(LATE + 1);
  await until(() => scene.drawn.at(-1).tNs === LATE + 1);
});

test("a page that goes flat in the middle of a drawing, or while 3D opens, gets what it asked for", async (t) => {
  const { p, scene } = await solid(t);
  p.on("camerachange", () => void p.setView("2d"));
  p.setCamera({ yaw: 50 });
  await until(() => p.getState().asked === "2d");
  await sleep(50);
  assert.deepEqual([p.getState().view, scene.holds, scene.canvas.removed], ["2d", false, true]);
  p.dispose();

  const other = await player(t, "fold-duo", { view: "3d", cameraScript: {}, wait: false });
  other.p.on("error", () => void other.p.setView("2d"));
  await until(() => other.p.getState().error);
  await sleep(100);
  assert.deepEqual([other.p.getState().view, stage.scenes.at(-1).holds, other.p.stats().gpuBytes], ["2d", false, 0]);
  await other.p.setView("3d");
  assert.deepEqual([other.p.getState().view, other.p.getState().camera], ["3d", "auto"]);
});

test("whoever hears that the picture is flat may ask for 3D again at once", async (t) => {
  const { p } = await solid(t);
  let again;
  p.subscribe(() => {
    if (p.getState().flat) again ??= p.setView("3d");
  });
  lose(stage.gpus[0]);
  await again;
  assert.deepEqual([p.getState().view, p.getState().flat, stage.gpus.length], ["3d", null, 2]);
});

test("a screen that joins a running recording leaves the one in use as it is", async (t) => {
  const own = files("fold-duo-segments");
  const whole = { ...manifest(own), state: "recording" };
  const [first, second] = whole.video.pictures;
  const pictures = [{ ...first, display: "inner" }, { ...second, display: "outer" }];
  const says = (pictures) => encoded({ ...whole, video: { ...whole.video, pictures } });
  own["manifest.json"] = says(pictures.slice(0, 1));
  // The wait before a live recording is read again.
  const real = globalThis.setTimeout;
  t.mock.method(globalThis, "setTimeout", (f, ms, ...a) => real(f, ms >= 9000 ? 50 : ms, ...a));
  const { p, scene } = await solid(t, { own });
  assert.equal(scene.drawn.at(-1).live, "inner");
  own["manifest.json"] = says(pictures);
  await until(() => p.getState().video.length === 2);
  const { length } = scene.drawn;
  p.setCamera("side");
  await until(() => scene.drawn.length > length);
  assert.deepEqual([p.getState().playing, scene.drawn.at(-1).live], [false, "inner"]);

  own["manifest.json"] = says(pictures.slice(0, 1));
  const flat = await player(t, "fold-duo-segments", { own, view: "2d" });
  own["manifest.json"] = says(pictures);
  await until(() => flat.p.getState().video.length === 2);
  assert.equal(glass(flat.p, "inner").attributes["aria-label"], "The inner screen");
  assert.ok(glass(flat.p, "inner").shown);
});

test("another pixel ratio is drawn at once", async (t) => {
  const { scene } = await solid(t);
  // Nothing else asks for a frame then: the timeline watches the pixels for the whole player.
  await sleep(200);
  const { width } = scene.drawn.at(-1);
  globalThis.devicePixelRatio = 2;
  t.after(() => (globalThis.devicePixelRatio = 1));
  const query = queries.findLast((q) => q.media.includes("resolution"));
  query.dispatchEvent(new Event("change"));
  await until(() => scene.asked.width === 2 * width);
  assert.notEqual(queries.findLast((q) => q.media.includes("resolution")), query, "the next one is watched");
});

test("a page sets the camera by its fields and reads them back", async (t) => {
  const place = { yaw: 30, zoom: 0.5, panX: 0.1, lensMm: 85, durationMs: 0 };
  const { p, events, scene } = await solid(t, { camera: place });
  const camera = () => [p.getState().camera, p.getState().cameraView, p.getState().cameraPlace];
  assert.deepEqual([camera(), scene.calls.at(-1)], [["free", null, place], ["place", { yaw: 30, zoom: 0.5, pan_x: 0.1, lens_mm: 85, duration_ms: 0 }]]);
  p.setCamera("side");
  assert.deepEqual(camera(), ["free", "side", null]);
  p.setCamera({ yaw: 10 });
  key(p, "a");
  assert.deepEqual(camera(), ["free", null, null], "a hand took it from there");
  // What is told can be set again.
  let told;
  p.on("camerachange", (e) => (told = e.camera));
  p.setCamera({ yaw: 20 });
  await until(() => told);
  p.setCamera(told);
  assert.deepEqual(camera(), ["free", null, told]);
  assert.deepEqual(events.slice(1), ["3d"]);
  assert.match(p.stage.attributes["aria-label"], /W, A, S and D/);
});

test("a camera that is wrong is an error of the page's, and leaves the one there was", async (t) => {
  const script = { name: "one", steps: [] };
  for (const view of ["3d", "2d"]) {
    const { p } = await player(t, "fold-duo", { view });
    if (view === "3d") await until(() => p.getState().view === "3d");
    const errors = [];
    p.on("error", (e) => errors.push(e.message));
    const wrong = [
      [null, /`null` is no camera/], ["left", /`left` is no camera/], [{ pan_x: 1 }, /no `pan_x`; it has .*panX/], [{ yaw: NaN }, /`yaw` must be a number, not NaN/],
      [{ zoom: Infinity }, /`zoom` must be/],
      // Only the scene knows these.
      ...(view === "3d" ? [[{ lensMm: 999 }, /`lensMm` is too much/], [{ script: {} }, /script: steps/]] : []),
    ];
    for (const good of ["auto", "side", { yaw: 5 }, { script }]) {
      p.setCamera(good);
      const { camera, cameraView, cameraPlace, cameraScript } = p.getState();
      for (const [mode, says] of wrong) {
        p.setCamera(mode);
        assert.match(errors.pop() ?? "nothing", says);
        const now = p.getState();
        assert.deepEqual([now.camera, now.cameraView, now.cameraPlace, now.cameraScript], [camera, cameraView, cameraPlace, cameraScript], `${JSON.stringify(mode)} after ${JSON.stringify(good)}`);
      }
      assert.equal(errors.length, 0);
    }
    p.dispose();
  }
});

test("after a seek that failed the scene stays with the frame on the glass, until another one is there", async (t) => {
  const { p, scene } = await solid(t);
  const redrawn = async () => {
    const { length } = scene.drawn;
    p.setCamera("side");
    await until(() => scene.drawn.length > length);
    await sleep(60);
    return [scene.drawn.at(-1).tNs, scene.drawn.at(-1).live];
  };
  assert.deepEqual(await redrawn(), [0, "outer"]);
  codecs.breaks = () => true;
  t.after(() => (codecs.breaks = () => false));
  await assert.rejects(p.seek(LATE));
  assert.deepEqual(await redrawn(), [0, "outer"]);
  codecs.breaks = () => false;
  await p.seek(LATE);
  assert.deepEqual(await redrawn(), [LATE, "inner"]);
});
