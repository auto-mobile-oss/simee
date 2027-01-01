// The player's 3D view in the pinned headless Chrome, on WebGPU in software, as player.test.mjs runs the rest: after
// player/build.sh; CHROME_FLAGS="" draws on the machine's graphics card. With PLAYER_SHOTS=<folder> the pictures it compares are kept there.
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test, { after, before } from "node:test";
import { launch } from "../chrome.mjs";
import { serve } from "../server.mjs";
import { SOFTWARE } from "../webgpu.mjs";
import { build } from "./build.mjs";

const corpus = path.resolve(import.meta.dirname, "../../../crates/sim-recording/testdata/recordings/v1");
const CSP = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; style-src 'self'; base-uri 'none'; form-action 'none'";
const [, unfolded] = JSON.parse(readFileSync(path.join(corpus, "fold-duo/manifest.json"))).video.pictures;

let [dir, server, chrome] = [];
let asked = [];
before(async () => {
  dir = mkdtempSync(path.join(tmpdir(), "player-scene-"));
  await build(dir);
  server = await serve(dir, {
    headers: { "Content-Security-Policy": CSP },
    answer: async (name) => {
      asked.push(name);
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

/** A page of its own for a test: `run` calls a function there, `shot` keeps what is on screen by a name. */
async function open(t, errors = []) {
  asked = [];
  const tab = await chrome.open(`${server.url}/index.html`);
  const run = (f, ...args) => tab.read(`window.page && (${f})(window.page, ...${JSON.stringify(args)}).then((v) => v ?? "nothing")`, 200_000);
  t.after(async () => {
    const bad = await tab.read("({ violations: page.violations, errors: page.errors })").finally(() => tab.close());
    assert.deepEqual(bad, { violations: [], errors }, "what the page logged");
  });
  await run(async (page) => {
    window.shots = {};
    // The most to wait for what a graphics card does at once: software on a small machine takes its time.
    window.SLOW_MS = 40_000;
    window.mount3d = async (options) => {
      window.one = await page.mount({ view: "3d", ...options });
      await one.until((s) => s.view === "3d" || s.flat || s.asked === "2d", SLOW_MS);
      return one;
    };
    /** Waits until the scene rests: it drew nothing in the last frames of the page, however long those took. */
    window.still = async () => {
      let [draws, since, frames] = [-1, 0, 0];
      for (const end = performance.now() + SLOW_MS; frames < 5 || performance.now() - since < 300; frames++) {
        await new Promise(requestAnimationFrame);
        const now = one.p.stats().draws;
        if (now !== draws) [draws, since, frames] = [now, performance.now(), 0];
        if (performance.now() > end) throw new Error(`still drawing: ${draws}`);
      }
    };
    /** The share of pixels that differ by more than a little between two shots. */
    window.differ = (a, b) => {
      const [x, y] = [shots[a], shots[b]];
      let n = 0;
      for (let i = 0; i < x.length; i += 4) n += [0, 1, 2].some((k) => Math.abs(x[i + k] - y[i + k]) > 24);
      return n / (x.length / 4);
    };
  });
  const shot = async (name, view = "3d") => {
    const clip = await run(async (_, view) => {
      // What was asked for last is on screen then.
      await still();
      if (one.p.getState().view !== view) throw new Error(`not ${view}: ${JSON.stringify(one.p.getState().flat)}`);
      const { x, y, width, height } = one.p.stage.getBoundingClientRect();
      return { x: x + scrollX, y: y + scrollY, width, height, scale: 1 };
    }, view);
    const { data } = await tab.send("Page.captureScreenshot", { format: "png", clip });
    if (process.env.PLAYER_SHOTS) writeFileSync(path.join(process.env.PLAYER_SHOTS, `${t.name.replaceAll(/\W+/g, "-")}-${name}.png`), data, "base64");
    await run(async (_, key, png) => {
      const bitmap = await createImageBitmap(new Blob([Uint8Array.from(atob(png), (c) => c.charCodeAt(0))]));
      const g = new OffscreenCanvas(bitmap.width, bitmap.height).getContext("2d");
      g.drawImage(bitmap, 0, 0);
      shots[key] = g.getImageData(0, 0, bitmap.width, bitmap.height).data;
    }, name, data);
  };
  return { tab, run, shot, differ: (a, b) => run(async (_, x, y) => differ(x, y), a, b) };
}

test("the device folds: shut, half open and open look different, and a seek back looks the same", { timeout: 240_000 }, async (t) => {
  const { run, shot, differ } = await open(t);
  const first = await run(async (page) => {
    const one = await page.mount({ src: "/r/fold-duo", view: "3d" });
    const atReady = one.p.getState().view;
    await one.until((s) => s.view === "3d" || s.flat, SLOW_MS);
    window.one = one;
    return { atReady, state: one.p.getState(), events: one.events.filter(([type]) => type !== "select").map(([type, e]) => [type, e.view]), stats: one.p.stats() };
  });
  assert.equal(first.state.flat, null, JSON.stringify(first.state.flat));
  assert.equal(first.atReady, "2d", "ready doesn't wait");
  assert.deepEqual(first.events, [["ready", undefined], ["viewchange", "3d"]].map((e) => e.map((v) => v ?? null)));
  assert.ok(first.stats.gpuBytes > 0);
  for (const [name, at] of [["shut", 0], ["half", unfolded.t_ns], ["open", 3.05e9], ["again", 0]]) {
    await run((_, tNs) => one.p.seek(tNs), at);
    await shot(name);
  }
  for (const [a, b] of [["shut", "half"], ["half", "open"], ["open", "shut"]]) assert.ok((await differ(a, b)) > 0.02, `${a} and ${b}: ${await differ(a, b)}`);
  assert.ok((await differ("shut", "again")) < 0.002, `${await differ("shut", "again")}`);
  const drawn = await run(async (page) => {
    await still();
    const before = one.p.stats().draws;
    await page.sleep(500);
    return one.p.stats().draws - before;
  });
  assert.equal(drawn, 0, "nothing is drawn at rest");
});

test("a pause looks like a seek to the same time, flat and in 3D", { timeout: 240_000 }, async (t) => {
  const { run, shot, differ } = await open(t);
  for (const view of ["3d", "2d"]) {
    const at = await run(async (_, view, from) => {
      if (!window.one) await mount3d({ src: "/r/fold-duo" });
      await one.p.setView(view);
      await one.p.seek(from - 3e8);
      one.p.play();
      await one.until((s) => s.tNs > from + 1e8, SLOW_MS);
      one.p.pause();
      await still();
      return one.p.getState().tNs;
    }, view, unfolded.t_ns);
    await shot(`${view}-pause`, view);
    await run(async (_, tNs) => {
      await one.p.seek(0);
      await one.p.seek(tNs);
    }, at);
    await shot(`${view}-seek`, view);
    const d = await differ(`${view}-pause`, `${view}-seek`);
    assert.ok(d < 0.002, `${view}: ${d}`);
  }
});

test("the view changes while it plays, and flat is what was there before 3D", { timeout: 240_000 }, async (t) => {
  const { run, shot, differ } = await open(t);
  const got = await run(async (page) => {
    await mount3d({ src: "/r/fold-duo", view: "2d" });
    const before = one.p.stats().gpuBytes;
    one.p.play();
    const seen = [];
    for (const view of ["3d", "2d", "3d", "2d"]) {
      await one.p.setView(view);
      const { tNs } = one.p.getState();
      // Until software has drawn its first pictures, Chrome's GPU process decodes none.
      await one.until((s) => s.tNs > tNs, SLOW_MS);
      const s = one.p.getState();
      seen.push([s.view, s.playing, one.p.stats().gpuBytes > 0]);
    }
    one.p.pause();
    return { seen, before };
  });
  assert.equal(got.before, 0);
  assert.deepEqual(got.seen, ["3d", "2d", "3d", "2d"].map((view) => [view, true, view === "3d"]));
  await shot("flat", "2d");
  await run((page) => {
    const { tNs } = one.p.getState();
    one.p.dispose();
    return mount3d({ src: "/r/fold-duo", view: "2d" }).then(() => one.p.seek(tNs));
  });
  await shot("only-flat", "2d");
  assert.ok((await differ("flat", "only-flat")) < 0.002);
});

test("3D is fetched when it is first shown, and not for software where the player may choose", { timeout: 240_000, skip: process.env.CHROME_FLAGS === "" && "for a browser without a graphics card" }, async (t) => {
  const { run } = await open(t);
  const flat = await run(async () => (await mount3d({ src: "/r/webm", view: "auto" })).p.getState().flat);
  assert.equal(flat.reason, "software");
  assert.ok(!asked.some((name) => name.includes("scene_web")), `${asked}`);
  const now = await run(async () => {
    await one.p.setView("3d");
    return one.p.getState();
  });
  assert.ok(asked.some((name) => name.includes("scene_web")));
  assert.ok(now.view === "3d" || now.flat.reason === "no-body", JSON.stringify(now.flat));
});

test("a lost GPU device leaves the flat picture playing, and 3D comes back when asked", { timeout: 240_000 }, async (t) => {
  const { run } = await open(t);
  const got = await run(async (page) => {
    const devices = [];
    const own = GPUAdapter.prototype.requestDevice;
    GPUAdapter.prototype.requestDevice = async function (...a) {
      const d = await own.apply(this, a);
      devices.push(d);
      return d;
    };
    await mount3d({ src: "/r/fold-duo" });
    one.p.play();
    await one.until((s) => s.tNs > 3e8, SLOW_MS);
    devices.at(-1).destroy();
    await one.until((s) => s.flat, SLOW_MS);
    const lost = one.p.getState();
    await one.until((s) => s.tNs > lost.tNs + 3e8, SLOW_MS);
    const number = one.glasses()[0].number;
    await one.p.setView("3d");
    return { lost, number, back: one.p.getState(), devices: devices.length, status: page.host.querySelector("[role=status]").textContent };
  });
  assert.deepEqual([got.lost.view, got.lost.flat.reason, got.lost.playing, got.lost.error], ["2d", "device-lost", true, null]);
  assert.notEqual(got.number, null);
  assert.deepEqual([got.back.view, got.back.flat, got.devices, got.status], ["3d", null, 2, ""]);
});

test("of several players only those in sight have a scene, on one device", { timeout: 240_000 }, async (t) => {
  const { run } = await open(t);
  const got = await run(async (page) => {
    let devices = 0;
    const own = GPUAdapter.prototype.requestDevice;
    GPUAdapter.prototype.requestDevice = function (...a) {
      devices++;
      return own.apply(this, a);
    };
    const all = Array.from({ length: 4 }, () => {
      const at = page.host.appendChild(document.createElement("div"));
      Object.assign(at.style, { width: "600px", height: "100vh" });
      return page.player.mountPlayer(at, { src: "/r/fold-duo", view: "3d" });
    });
    page.host.style.height = "auto";
    const holds = () => all.map((p) => p.stats().gpuBytes > 0);
    const until = async (f) => {
      for (const end = performance.now() + SLOW_MS; !f(); await page.sleep(20)) if (performance.now() > end) throw new Error(`${f}: ${holds()}`);
    };
    await until(() => all[0].getState().view === "3d");
    await page.sleep(500);
    const top = holds();
    all[3].stage.scrollIntoView();
    await until(() => holds()[3] && !holds()[0]);
    const bottom = holds();
    const views = all.map((p) => p.getState().view);
    for (const p of all) p.dispose();
    return { top, bottom, views, devices };
  });
  assert.deepEqual([got.top[0], got.top[2], got.top[3]], [true, false, false]);
  assert.deepEqual([got.bottom[0], got.bottom[1], got.bottom[3]], [false, false, true]);
  assert.equal(got.views[0], "3d", "it is 3D still, out of sight");
  assert.equal(got.devices, 1);
});

test("the camera turns by hand, by keys, by name and by script, and the page still scrolls", { timeout: 240_000 }, async (t) => {
  const { tab, run, shot, differ } = await open(t);
  await run(async () => void (await mount3d({ src: "/r/fold-duo" })));
  await shot("auto");
  const { x, y } = await run(async () => {
    const r = one.p.stage.getBoundingClientRect();
    return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
  });
  const mouse = (type, dx = 0, more = {}) => tab.send("Input.dispatchMouseEvent", { type, x: x + dx, y, button: "left", buttons: 1, clickCount: 1, ...more });
  await mouse("mousePressed");
  for (const dx of [20, 60, 120]) await mouse("mouseMoved", dx);
  await mouse("mouseReleased", 120);
  await shot("dragged");
  const free = await run(async () => one.p.getState());
  assert.deepEqual([free.camera, free.playing], ["free", false]);
  assert.ok((await differ("auto", "dragged")) > 0.02);
  const wheel = await run(async () => {
    const turn = (ctrlKey) => !one.p.stage.dispatchEvent(new WheelEvent("wheel", { deltaY: -40, ctrlKey, bubbles: true, cancelable: true }));
    return [turn(false), turn(true)];
  });
  assert.deepEqual(wheel, [false, true], "whether the page's scrolling was stopped");
  const seen = await run(async (page) => {
    const moves = [];
    one.p.on("camerachange", (e) => moves.push(e.mode));
    one.p.stage.focus();
    one.p.stage.dispatchEvent(new KeyboardEvent("keydown", { key: "4", bubbles: true, cancelable: true }));
    await still();
    return { view: one.p.getState().cameraView, moves: moves.length, touch: getComputedStyle(one.p.stage).touchAction };
  });
  assert.deepEqual([seen.view, seen.touch], ["back", "pan-y"]);
  assert.ok(seen.moves > 0);
  await shot("back");
  assert.ok((await differ("dragged", "back")) > 0.02);
  const script = await run(async (page) => {
    one.p.setCamera({ script: { name: "turn", steps: [{ at_ms: 0, duration_ms: 1000, yaw: 70 }, { hinge: 20, finish: "gold" }] } });
    await one.p.seek(0);
    // From the back it glides to where the script has it.
    await still();
    return one.p.getState();
  });
  assert.deepEqual([script.camera, script.cameraScript.name, script.error], ["script", "turn", null]);
  assert.ok(script.cameraScript.skipped.some((s) => /finish/.test(s)), JSON.stringify(script.cameraScript));
  await shot("script-0");
  await run(() => one.p.seek(9e8));
  await shot("script-9");
  await run(() => one.p.seek(0));
  await shot("script-again");
  assert.ok((await differ("script-0", "script-9")) > 0.02);
  assert.ok((await differ("script-0", "script-again")) < 0.002, `${await differ("script-0", "script-again")}`);
});

test("a release outside the stage ends the drag, and a finger that scrolls the page leaves the camera as it was", { timeout: 240_000 }, async (t) => {
  const { tab, run } = await open(t);
  const at = await run(async (page) => {
    await mount3d({ src: "/r/fold-duo" });
    // Room beside the stage, and below the page.
    Object.assign(page.host.style, { width: "600px", height: "400px", margin: "100px" });
    document.body.style.height = "3000px";
    await still();
    const r = one.p.stage.getBoundingClientRect();
    return { x: r.x, y: r.y + r.height / 2 };
  });
  const mouse = (type, x, buttons) => tab.send("Input.dispatchMouseEvent", { type, x: at.x + x, y: at.y, button: buttons || type !== "mouseMoved" ? "left" : "none", buttons, clickCount: 1 });
  await mouse("mousePressed", 2, 1);
  await mouse("mouseMoved", -40, 1);
  await mouse("mouseReleased", -40, 0);
  for (const x of [20, 80, 160]) await mouse("mouseMoved", x, 0);
  const camera = () => run(async () => {
    await still();
    return [one.p.getState().camera, one.p.getState().playing, scrollY > 0];
  });
  assert.deepEqual(await camera(), ["auto", false, false]);
  await tab.send("Emulation.setTouchEmulationEnabled", { enabled: true });
  /** Scrolls with a finger from there, and waits for the page to have heard of it; what it saw until then is the answer. */
  const scroll = async (x) => {
    await run(async () => {
      scrollTo(0, 0);
      await page.sleep(100);
      window.saw = [];
      window.seeing?.abort();
      window.seeing = new AbortController();
      const since = performance.now();
      for (const type of ["pointerdown", "pointermove", "pointerup", "pointercancel", "scroll"]) {
        addEventListener(type, (e) => saw.push([Math.round(performance.now() - since), type, e.pointerType ?? "", Math.round(e.clientX ?? 0), Math.round(e.clientY ?? 0), Math.round(scrollY)].join(" ")), { capture: true, passive: true, signal: seeing.signal });
      }
    });
    await tab.send("Input.synthesizeScrollGesture", { x, y: at.y, yDistance: -150, speed: 400, gestureSourceType: "touch" });
    return run(async () => {
      const gone = performance.now();
      // The gesture is over for the browser before a slow page has heard of all of it.
      while (scrollY === 0 && performance.now() - gone < 10_000) await page.sleep(50);
      return { scrolled: scrollY > 0, waited: Math.round(performance.now() - gone), touchAction: getComputedStyle(one.p.stage).touchAction, room: document.documentElement.scrollHeight - innerHeight, saw };
    });
  };
  /** A finger that sets out a little sideways, as one does; whether the page scrolled. */
  const finger = async () => {
    await run(async () => {
      scrollTo(0, 0);
      await page.sleep(100);
    });
    const touch = (type, ...touchPoints) => tab.send("Input.dispatchTouchEvent", { type, touchPoints });
    const from = { x: at.x + 200, y: at.y };
    await touch("touchStart", from);
    for (const [x, y] of [[5, -3], [8, -14], [9, -40], [9, -80], [9, -130]]) {
      await touch("touchMove", { x: from.x + x, y: from.y + y });
      await run(() => page.sleep(30));
    }
    await touch("touchEnd");
    return run(async () => {
      for (const end = performance.now() + 10_000; scrollY === 0 && performance.now() < end; ) await page.sleep(50);
      return scrollY > 0;
    });
  };
  const over = await scroll(at.x + 200);
  // Where it didn't, whether the page scrolls beside the player, and with another kind of touch, tells whose fault it is.
  if (!over.scrolled) {
    const [beside, touched] = [await scroll(at.x - 50), await finger()];
    assert.fail(`the page doesn't scroll over the player: ${JSON.stringify(over)}; beside it: ${JSON.stringify(beside)}; over it with touch events: ${touched}`);
  }
  const seen = JSON.stringify(over);
  assert.ok(over.saw.some((s) => s.includes("pointerdown touch")), seen);
  assert.deepEqual(await camera(), ["auto", false, true], seen);
  t.diagnostic(`scrolled over the player: ${seen}`);
  await finger();
  assert.deepEqual(await camera(), ["auto", false, true], "a finger that sets out a little sideways");
});

test("the camera goes where a page sets it, and says so", { timeout: 240_000 }, async (t) => {
  const { run, shot, differ } = await open(t);
  const place = { yaw: 35, pitch: 5, zoom: 0.25, panX: 0.05, panY: -0.1 };
  const told = await run(async (_, place) => {
    await mount3d({ src: "/r/fold-duo" });
    await still();
    let camera;
    one.p.on("camerachange", (e) => (camera = e.camera));
    one.p.setCamera(place);
    await still();
    return { camera, state: one.p.getState().cameraPlace };
  }, place);
  assert.deepEqual(told.state, place);
  const { yaw, pitch, zoom, panX, panY } = told.camera;
  for (const [is, was] of [[yaw, 35], [pitch, 5], [zoom, 0.25], [panX, 0.05], [panY, -0.1]]) assert.ok(Math.abs(is - was) < 1e-3, JSON.stringify(told));
  await shot("placed");
  await run(async () => one.p.setCamera({ lensMm: 24 }));
  await shot("wide");
  assert.ok((await differ("placed", "wide")) > 0.01, `${await differ("placed", "wide")}`);
});

test("in React a script written anew at each render leaves the camera in the viewer's hand", { timeout: 240_000 }, async (t) => {
  const { run } = await open(t);
  const got = await run(async (page) => {
    const { createElement: h, createRoot, useState } = page.react;
    const out = {};
    function Own() {
      const [name, set] = useState("one");
      const [count, again] = useState(0);
      Object.assign(out, { set, again, count });
      return h(page.hooks.SimeePlayer, { src: "/r/fold-duo", view: "2d", cameraScript: { name, steps: [{ yaw: 30 }] }, onPlayer: (p) => (out.p = p) });
    }
    createRoot(page.host).render(h(Own));
    const until = async (f) => {
      for (const end = performance.now() + SLOW_MS; !f(); await page.sleep(10)) if (performance.now() > end) throw new Error(`never: ${f}`);
    };
    await until(() => out.p?.getState().status === "ready");
    const camera = () => [out.p.getState().camera, out.p.getState().cameraScript.name];
    const first = camera();
    out.p.setCamera("free");
    out.again(1);
    await until(() => out.count === 1);
    await page.sleep(50);
    const kept = camera();
    out.set("two");
    await until(() => camera()[1] === "two");
    return { first, kept, last: camera() };
  });
  assert.deepEqual(got, { first: ["script", "one"], kept: ["free", "one"], last: ["script", "two"] });
});

test("less motion: the camera is there at once", { timeout: 240_000 }, async (t) => {
  const { tab, run } = await open(t);
  await tab.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-reduced-motion", value: "reduce" }] });
  const moves = await run(async (page) => {
    await mount3d({ src: "/r/fold-duo" });
    await still();
    const all = [];
    one.p.on("camerachange", (e) => all.push(e.camera.yaw));
    one.p.setCamera("back");
    await still();
    return all.length;
  });
  assert.equal(moves, 1);
});

test("a tap is drawn on the glass that was touched", { timeout: 240_000 }, async (t) => {
  const { run, shot } = await open(t);
  const painted = (at) => run(async (page, tNs) => {
    if (!window.one) await mount3d({ src: "/r/fold-duo" });
    await one.p.seek(tNs);
    await still();
    const over = one.p.stage.querySelector("canvas[aria-hidden]");
    if (!over.width) return 0;
    return over.getContext("2d").getImageData(0, 0, over.width, over.height).data.reduce((n, v, i) => n + (i % 4 === 3 && v > 60 ? 1 : 0), 0);
  }, at);
  assert.equal(await painted(0), 0);
  const tap = await painted(4.6e8);
  assert.ok(tap > 20, `${tap} pixels`);
  await shot("tap");
  assert.ok((await painted(3.5e9)) > 0, "a swipe on the inner screen");
  await shot("swipe");
  assert.equal(await painted(2.5e9), 0);
});

test("opening and closing 30 players in 3D leaves nothing", { timeout: 240_000 }, async (t) => {
  const { run } = await open(t);
  const got = await run(async (page) => {
    const live = new Set();
    const own = GPUDevice.prototype.createTexture;
    GPUDevice.prototype.createTexture = function (...a) {
      const texture = own.apply(this, a);
      live.add(texture);
      const destroy = texture.destroy.bind(texture);
      texture.destroy = () => {
        live.delete(texture);
        destroy();
      };
      return texture;
    };
    const flats = [];
    for (let i = 0; i < 30; i++) {
      const p = page.player.mountPlayer(page.host, { src: ["/r/fold-duo", "/r/fold-pixel"][i % 2], view: "3d" });
      p.on("viewchange", (e) => e.reason && flats.push(e.reason));
      if (i % 3 === 0) await page.sleep((i * 37) % 400);
      else for (const end = performance.now() + SLOW_MS; p.getState().view !== "3d" && !p.getState().flat && performance.now() < end; ) await page.sleep(10);
      if (i % 3 === 1) p.play();
      p.dispose();
      p.dispose();
    }
    // Those that were closed while they opened free theirs once the browser answers.
    for (const end = performance.now() + SLOW_MS; (live.size || page.open.decoders || page.open.frames) && performance.now() < end; ) await page.sleep(50);
    return { live: live.size, flats, open: page.open, children: page.host.childElementCount };
  });
  assert.deepEqual([got.live, got.flats, got.open.decoders, got.open.frames, got.children], [0, [], 0, 0, 0]);
});
