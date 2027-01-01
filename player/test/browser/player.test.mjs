// The player in the pinned headless Chrome, bundled as a page would have it, on the committed recordings and under a
// strict Content-Security-Policy. After player/build.sh:
//   CHROME_BIN=$(scripts/chrome-fetch.sh) node --test 'player/test/browser/*.test.mjs'
// With CHROME_FLAGS="--disable-gpu --disable-accelerated-video-decode" a machine with a graphics card runs them in software,
// as CI's does.
import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test, { after, before } from "node:test";
import { initSync, Recording, Video } from "../../js/wasm/core/core_web.js";
import { launch } from "../chrome.mjs";
import { folder, frames, openVideo } from "../recording.mjs";
import { serve } from "../server.mjs";
import { build } from "./build.mjs";

const corpus = path.resolve(import.meta.dirname, "../../../crates/sim-recording/testdata/recordings/v1");
const CSP = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; style-src 'self'; base-uri 'none'; form-action 'none'";
const names = readdirSync(corpus).sort();
const of = (name, file) => readFileSync(path.join(corpus, name, file));
const manifest = (name) => JSON.parse(of(name, "manifest.json"));

let [dir, server, chrome] = [];
/** Answers for a test, by the path after `/r/`: a function gets the request. The corpus answers the rest. */
let special = {};
let asked = [];

before(async () => {
  dir = mkdtempSync(path.join(tmpdir(), "player-page-"));
  await build(dir);
  server = await serve(dir, {
    headers: { "Content-Security-Policy": CSP },
    answer: async (name, request) => {
      if (!name.startsWith("/r/")) return undefined;
      const file = name.slice(3);
      asked.push(request.headers.range ? `${file} ${request.headers.range}` : file);
      const own = special[file];
      const answer = typeof own === "function" ? await own(request) : own;
      if (answer) return answer;
      const at = path.join(corpus, file);
      return at.startsWith(corpus + path.sep) ? { body: readFileSync(at) } : { status: 404 };
    },
  });
  chrome = await launch(process.env.CHROME_FLAGS?.split(" "));
}, { timeout: 120_000 });
after(async () => {
  await chrome?.close();
  await server?.close();
  if (dir) rmSync(dir, { recursive: true, force: true });
});

/** When a recording's frames are, read here without the player. */
function frameTimes(name) {
  initSync({ module: readFileSync(new URL("../../js/wasm/core/core_web_bg.wasm", import.meta.url)) });
  const file = folder(path.join(corpus, name));
  const recording = new Recording(file("manifest.json"));
  return Array.from(frames(openVideo({ Video }, recording, file), file), ([, , tNs]) => tNs);
}

/** Runs `f(page, ...args)` in a page of its own; the page must see no error and no refused style or script. */
async function inPage(f, args = [], { answers = {}, errors = [], drive } = {}) {
  [special, asked] = [answers, []];
  const tab = await chrome.open(`${server.url}/index.html`);
  try {
    const value = tab.read(`window.page && (${f})(window.page, ...${JSON.stringify(args)}).then((v) => v ?? "nothing")`, 60_000);
    if (drive) await drive(tab);
    const got = await value;
    const bad = await tab.read("({ violations: page.violations, errors: page.errors })");
    assert.deepEqual(bad, { violations: [], errors }, "what the page logged");
    return got;
  } finally {
    await tab.close();
  }
}

test("every committed recording opens and shows the frame of each time asked for", { timeout: 180_000 }, async (t) => {
  for (const name of names) {
    await t.test(name, async () => {
      const m = manifest(name);
      const span = m.span.t1_ns;
      const changes = (m.video.pictures ?? []).slice(1).flatMap((p) => [p.t_ns, p.t_ns - 1]);
      const times = [0, span, span / 2, span / 3, span * 0.9, ...changes].map(Math.floor);
      const got = await inPage(async (page, src, all) => {
        const one = await page.mount({ src });
        const seen = [];
        for (const t of all) {
          const { frameTNs, superseded } = await one.p.seek(t);
          seen.push({ t, frameTNs, superseded, on: one.glasses().find((g) => g.opacity === "1") });
        }
        const state = one.p.getState();
        one.p.dispose();
        return { events: one.events, state, seen, open: page.open };
      }, [`/r/${name}`, times]);
      assert.equal(got.state.status, "ready", JSON.stringify(got.state.error));
      assert.equal(got.state.error, null);
      assert.deepEqual(got.events.map(([type]) => type), ["ready"]);
      assert.ok(got.events[0][1].rows > 0);
      const frameAt = frameTimes(name);
      assert.ok(frameAt.length > 30);
      const shift = got.seen[0].on.number - Math.round(got.seen[0].frameTNs / (1e9 / 30));
      for (const { t, frameTNs, superseded, on } of got.seen) {
        assert.equal(superseded, false);
        assert.equal(frameTNs, frameAt.findLast((at) => at <= t) ?? frameAt[0], `the frame at ${t}`);
        assert.equal(on.number, Math.round(frameTNs / (1e9 / 30)) + shift, `the picture at ${t}`);
      }
      assert.deepEqual([got.open.decoders, got.open.frames], [0, 0]);
    });
  }
});

test("playing goes to the end, with at most 9 frames open, and the time in the state isn't told every frame", async () => {
  const got = await inPage(async (page) => {
    const one = await page.mount({ src: "/r/fold-duo" });
    const numbers = new Set();
    let [ticks, states] = [0, 0];
    one.p.onTick(() => {
      ticks++;
      numbers.add(one.glasses().find((g) => g.opacity === "1")?.number);
    });
    one.p.subscribe(() => states++);
    one.p.play();
    await one.until((s) => s.playing);
    await one.until((s) => !s.playing, 20_000);
    await one.p.seek(one.p.getState().tNs);
    return { state: one.p.getState(), ticks, states, numbers: numbers.size, stats: one.p.stats(), most: page.open.most, glasses: one.glasses() };
  });
  assert.equal(got.state.tNs, got.state.durationNs);
  // How many is the machine's speed; measure.mjs measures it.
  assert.ok(got.numbers > 20, `${got.numbers} pictures of 195 seen`);
  assert.ok(got.states < 60, `${got.states} changes of state in ${got.ticks} frames`);
  assert.ok(got.most <= 9, `${got.most} frames open`);
  assert.equal(got.glasses.length, 2);
});

test("a folding recording shows both screens, and the one that is off has its last picture", async () => {
  for (const name of ["fold-duo", "fold-duo-segments", "fold-pixel"]) {
    const [, inner, outer] = manifest(name).video.pictures;
    const got = await inPage(async (page, src, times) => {
      const one = await page.mount({ src });
      const seen = [];
      for (const t of times) {
        await one.p.seek(t);
        await page.sleep(400);
        seen.push(one.glasses());
      }
      return { seen, displays: one.p.getState().displays };
    }, [`/r/${name}`, [0, inner.t_ns + 5e8, outer.t_ns + 5e8, inner.t_ns - 1, 0]]);
    assert.deepEqual([...got.displays].sort(), ["inner", "outer"]);
    const [start, unfolded, folded, justBefore, again] = got.seen;
    const [OUTER, INNER] = [0, 1];
    assert.deepEqual([start[OUTER].opacity, start[INNER].opacity, start[INNER].number], ["1", "0.45", null], `${name}: the inner one is dark at first`);
    assert.match(start[INNER].label, /inner screen, off/);
    assert.deepEqual([unfolded[INNER].opacity, unfolded[OUTER].opacity], ["1", "0.45"]);
    assert.equal(unfolded[OUTER].number, justBefore[OUTER].number, `${name}: the outer one keeps the last frame before the change`);
    assert.equal(folded[OUTER].opacity, "1");
    assert.ok(folded[INNER].number > unfolded[INNER].number);
    assert.equal(again[INNER].number, null, `${name}: dark again before it was ever lit`);
  }
});

test("seeks made in a burst end at the last, and say which were replaced", async () => {
  const got = await inPage(async (page) => {
    const one = await page.mount({ src: "/r/fold-duo-segments" });
    const all = await Promise.all(Array.from({ length: 40 }, (_, i) => one.p.seek((i * 6.4e9) / 40)));
    return { all, tNs: one.p.getState().tNs };
  });
  assert.equal(got.tNs, (39 * 6.4e9) / 40);
  assert.equal(got.all.at(-1).superseded, false);
  assert.ok(got.all.at(-1).frameTNs > got.tNs - 4e7);
  assert.ok(got.all.filter((s) => s.superseded).length > 30);
});

test("the keys act in the player, and never in a text field", async () => {
  const got = await inPage(async (page) => {
    const one = await page.mount({ src: "/r/fold-duo" });
    const out = {};
    const press = async (key, on = one.p.stage, more = {}) => {
      const e = new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...more });
      on.dispatchEvent(e);
      await page.sleep(120);
      return e.defaultPrevented;
    };
    const { tNs: t = 0 } = await one.p.seek(3e9);
    const frame = async () => (await one.p.seek(one.p.getState().tNs)).frameTNs;
    const from = await frame();
    // A step ends when its frame is there, however long the decoder takes; a seek before that would end it.
    const moved = async (key) => {
      const { tNs } = one.p.getState();
      const used = await press(key);
      await one.until((s) => s.tNs !== tNs);
      return used;
    };
    out.right = [await moved("ArrowRight"), (await frame()) - from];
    out.left = [await moved("ArrowLeft"), (await frame()) - from];
    await press("Home");
    out.home = one.p.getState().tNs;
    await press("End");
    out.end = one.p.getState().tNs === one.p.getState().durationNs;
    await press("PageDown");
    out.page = one.p.getState().tNs / one.p.getState().durationNs;
    await press("]");
    out.rate = one.p.getState().rate;
    await press("Home");
    await press("ArrowRight", one.p.stage, { shiftKey: true });
    out.event = one.p.getState().tNs > 0;
    // Step by step over the events, those of one time one by one: each is selected, and none twice.
    out.steps = [];
    for (let n = 0; n < 200; n++) {
      const { track, row, tNs } = one.p.getState().selected;
      out.steps.push([track, row, tNs]);
      one.p.stage.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", shiftKey: true, bubbles: true, cancelable: true }));
      await page.sleep(5);
      const now = one.p.getState().selected;
      if (now.track === track && now.row === row) break;
    }
    out.events = one.p.getState().lanes.filter((l) => ["input", "device", "app"].includes(l.name)).reduce((n, l) => n + l.count, 0);
    await press("Escape");
    await press("i");
    await press("End");
    await press("o");
    out.range = !!one.p.getState().range;
    out.escape = [await press("Escape"), one.p.getState().range];
    await press("Home");
    await press(" ");
    out.space = one.p.getState().playing;
    await press(" ");
    out.paused = !one.p.getState().playing;
    const field = document.createElement("textarea");
    one.p.stage.parentElement.append(field);
    out.field = [await press("Home", field), await press(" ", field)];
    out.other = [await press("Tab"), await press("Home", one.p.stage, { metaKey: true }), await press("q")];
    return { ...out, t };
  });
  assert.deepEqual(got.right, [true, got.right[1]]);
  assert.ok(Math.abs(got.right[1] - 1e9 / 30) < 2e6, `${got.right[1]}`);
  assert.deepEqual(got.left, [true, 0]);
  assert.deepEqual([got.home, got.end, Math.round(got.page * 10), got.rate, got.event, got.range], [0, true, 9, 1.5, true, true]);
  assert.deepEqual(got.escape, [true, null]);
  assert.equal(got.steps.length, got.events);
  assert.equal(new Set(got.steps.map(([track, row]) => `${track} ${row}`)).size, got.events);
  assert.ok(got.steps.every(([, , t], i) => i === 0 || t >= got.steps[i - 1][2]));
  assert.deepEqual([got.space, got.paused, got.field, got.other], [true, true, [false, false], [false, false, false]]);
});

test("the timeline is dragged, clicked and zoomed with the pointer", async () => {
  let at;
  const ready = new Promise((done) => (at = done));
  const got = await inPage(async (page) => {
    const one = await page.mount({ src: "/r/fold-duo" });
    const { x, y, width } = one.p.timeline.getBoundingClientRect();
    const input = one.p.getState().lanes.find((l) => l.name === "input");
    const out = { hovers: 0 };
    one.p.onHover((h) => h && (out.hovers = h.text));
    // The first row of the lane: a click there selects it.
    let first;
    one.p.select({ track: "input", row: 0 });
    await one.until((s) => s.selected);
    first = one.p.getState().selected;
    one.p.select(null);
    window.where = { x, y, width, rowX: x + (first.tNs / one.p.getState().durationNs) * width, rowY: y + input.place.y + input.place.height / 2 };
    await one.until(() => window.dragged);
    await page.sleep(200);
    out.tNs = one.p.getState().tNs;
    out.share = (window.dragged - x) / width;
    window.next = 1;
    await one.until((s) => s.selected);
    out.selected = one.p.getState().selected;
    out.picked = { track: "input", row: 0, tNs: first.tNs };
    window.next = 2;
    await one.until((s) => !s.span.whole);
    out.span = one.p.getState().span;
    window.next = 3;
    await one.until((s) => s.range);
    return { ...out, painted: [...one.p.timeline.querySelectorAll("canvas")].map((c) => c.getContext("2d").getImageData(0, 0, c.width, c.height).data.some((v) => v > 0)) };
  }, [], {
    drive: async (tab) => {
      const where = await tab.read("window.where");
      at(where);
      const mouse = (type, x, y, more = {}) => tab.send("Input.dispatchMouseEvent", { type, x, y, button: "left", buttons: type === "mouseReleased" ? 0 : 1, clickCount: 1, ...more });
      const y = where.y + 8;
      await mouse("mousePressed", where.x + 100, y);
      for (let i = 1; i <= 20; i++) await mouse("mouseMoved", where.x + 100 + i * 15, y);
      await mouse("mouseReleased", where.x + 400, y);
      await tab.read(`window.dragged = ${where.x + 400}`);
      await tab.read("window.next === 1 || undefined");
      await mouse("mouseMoved", where.rowX, where.rowY, { buttons: 0, button: "none" });
      await mouse("mousePressed", where.rowX, where.rowY);
      await mouse("mouseReleased", where.rowX, where.rowY);
      await tab.read("window.next === 2 || undefined");
      // A pinch arrives as a wheel with ctrl.
      await tab.send("Input.dispatchMouseEvent", { type: "mouseWheel", x: where.x + 300, y: where.y + 40, deltaX: 0, deltaY: -120, modifiers: 2 });
      await tab.read("window.next === 3 || undefined");
      await mouse("mousePressed", where.x + 200, where.y + 40, { modifiers: 8 });
      await mouse("mouseMoved", where.x + 500, where.y + 40, { modifiers: 8 });
      await mouse("mouseReleased", where.x + 500, where.y + 40, { modifiers: 8 });
    },
  });
  await ready;
  assert.ok(Math.abs(got.tNs / 6.5e9 - got.share) < 0.01, `${got.tNs} for ${got.share}`);
  assert.deepEqual({ track: got.selected.track, row: got.selected.row, tNs: got.selected.tNs }, got.picked);
  assert.ok(got.selected.count > 1 && got.selected.json);
  assert.equal(typeof got.hovers, "string");
  assert.deepEqual(got.painted, [true, true]);
});

test("asked for 3D without WebGPU, the picture is flat and says why", async () => {
  for (const gpu of [true, false]) {
    const got = await inPage(async (page, has) => {
      Object.defineProperty(navigator, "gpu", { value: has ? {} : undefined, configurable: true });
      const one = await page.mount({ src: "/r/webm", view: "3d" });
      await one.until((s) => s.flat);
      const says = () => page.host.querySelector("[role=status]").textContent;
      const [state, status, on] = [one.p.getState(), says(), one.glasses()[0].number];
      // A reason for no sound hides none for the flat picture.
      delete window.AudioContext;
      one.p.play();
      await one.until((s) => s.sound.message);
      return { state, events: one.events.filter(([t]) => t === "viewchange"), status, both: says(), on };
    }, [gpu]);
    const reason = "no-webgpu";
    assert.deepEqual([got.state.view, got.state.flat.reason, got.events], ["2d", reason, [["viewchange", { view: "2d", reason }]]]);
    assert.match(got.status, /^Flat view\. /);
    assert.ok(got.both.startsWith(`${got.status} No sound: `), got.both);
    assert.notEqual(got.on, null);
  }
});

const broken = (name, file, change) => {
  const bytes = Buffer.from(of(name, file));
  return { [`${name}/${file}`]: { body: change(bytes) ?? bytes } };
};

test("a manifest that can't be read fails with its code", async () => {
  const cases = [
    ["format", broken("webm", "manifest.json", (b) => b.subarray(0, 200))],
    ["version", { "webm/manifest.json": { body: Buffer.from(JSON.stringify({ ...manifest("webm"), schema_version: 99 })) } }],
    ["limit", { "webm/manifest.json": { body: Buffer.alloc(5 << 20, 32) } }],
    ["missing", { "webm/manifest.json": { status: 404 } }],
    ["fetch", { "webm/manifest.json": { status: 403 } }],
  ];
  for (const [code, answers] of cases) {
    const got = await inPage(async (page) => {
      const one = await page.mount({ src: "/r/webm" });
      const sought = await one.p.seek(1e9).then(() => "shown", (e) => e.name);
      const said = page.host.querySelector("[role=status]").textContent;
      one.p.dispose();
      return { state: one.p.getState(), events: one.events, sought, said };
    }, [], { answers });
    assert.deepEqual([got.state.status, got.state.error.code, got.events.map(([t, e]) => [t, e.code]), got.sought], ["failed", code, [["error", code]], "PlayerError"], code);
    assert.equal(got.said, got.state.error.message);
  }
});

test("a damaged video is an error, and its rows and the rest of it still show", async () => {
  // The last of the segments, and a WebM whose start is noise.
  const got = await inPage(async (page) => {
    const one = await page.mount({ src: "/r/segments" });
    const early = one.glasses()[0].number;
    const bad = await one.p.seek(2.5e9).then(() => "shown", (e) => e.code);
    await one.p.seek(0);
    return { early, bad, events: one.events.map(([t, e]) => [t, e?.code ?? null]), after: one.glasses()[0].number, state: one.p.getState() };
  }, [], { answers: broken("segments", "video/seg-000001.m4s", (b) => void b.fill(0xa5, 0, b.length)) });
  assert.ok(["format", "decode"].includes(got.bad), got.bad);
  assert.deepEqual(got.events, [["ready", null], ["error", got.bad]]);
  assert.deepEqual([got.after, got.state.error, got.state.status], [got.early, null, "ready"]);

  const none = await inPage(async (page) => {
    const one = await page.mount({ src: "/r/webm" });
    one.p.play();
    await one.until((s) => s.tNs > 5e8);
    return { state: one.p.getState(), events: one.events.map(([t, e]) => [t, e?.code ?? null]) };
  }, [], { answers: broken("webm", "video.webm", (b) => void b.fill(0, 0, 4000)) });
  assert.equal(none.state.status, "ready");
  assert.deepEqual(none.events, [["error", "format"], ["ready", null]]);
  assert.ok(none.state.lanes.some((l) => l.count > 0));
});

test("a track that can't be fetched leaves the others, and a host that recovers is no error", async () => {
  const lost = await inPage(async (page) => {
    const one = await page.mount({ src: "/r/webm" });
    return { state: one.p.getState(), events: one.events.map(([t, e]) => [t, e?.code ?? null]), shown: one.glasses()[0].number };
  }, [], { answers: { "webm/network/flows.jsonl": { status: 403 } } });
  assert.deepEqual(lost.events, [["error", "fetch"], ["ready", null]]);
  assert.notEqual(lost.shown, null);
  const count = (s, name) => s.lanes.find((l) => l.name === name).count;
  assert.equal(lost.state.error.code, "fetch", "which a picture doesn't take away");
  assert.equal(count(lost.state, "network"), 0);
  assert.ok(count(lost.state, "logs") > 0);

  let failures = 2;
  const flaky = await inPage(async (page) => {
    const one = await page.mount({ src: "/r/webm" });
    return { state: one.p.getState(), events: one.events.map(([t]) => t) };
  }, [], { answers: { "webm/video.webm": () => (failures-- > 0 ? { status: 503 } : undefined) } });
  assert.deepEqual(flaky.events, ["ready"]);
  assert.ok(failures < 0, "it was asked again");
});

test("a host without ranges, a source of the page's own and a slow one work", async () => {
  const whole = await inPage(async (page) => {
    const one = await page.mount({ src: "/r/fold-duo" });
    const { frameTNs } = await one.p.seek(5e9);
    return { frameTNs, error: one.p.getState().error };
  }, [], { answers: { "fold-duo/video.webm": { status: 200, body: of("fold-duo", "video.webm") } } });
  assert.ok(whole.frameTNs > 4.9e9 && whole.error === null);
  assert.equal(asked.filter((a) => a.startsWith("fold-duo/video.webm")).length, 1);

  const signed = await inPage(async (page) => {
    let n = 0;
    const src = page.player.signedSource(async (p) => `/r/webm/${p}?sig=${++n}`);
    const one = await page.mount({ src });
    return { n, state: one.p.getState() };
  });
  assert.equal(signed.state.status, "ready");
});

test("a bundle shows the frames that its recording's folder does: from its address, as a picked file and in the element", async () => {
  const name = "fold-duo-segments";
  const bundle = path.resolve(corpus, `../../bundles/${name}.tar`);
  const times = [0, 2.5e9, 6e9];
  const got = await inPage(async (page, folder, times) => {
    const see = async (one) => {
      const seen = [];
      for (const t of times) {
        const { frameTNs } = await one.p.seek(t);
        // Every pixel of the screen that is on.
        const canvas = [...one.p.stage.querySelectorAll("canvas")].find((c) => c.style.opacity === "1");
        const { data } = canvas.getContext("2d").getImageData(0, 0, canvas.width, canvas.height);
        seen.push({ frameTNs, number: page.numberIn(canvas), sum: data.reduce((h, b) => Math.imul(h ^ b, 0x01000193), 0), size: [canvas.width, canvas.height] });
      }
      return seen;
    };
    const all = {};
    const file = new File([await (await fetch("/r/one.tar")).blob()], "one.tar");
    for (const [how, options] of Object.entries({ folder: { src: folder }, address: { src: "/r/one.tar", bundle: true }, file: { src: file } })) {
      const one = await page.mount(options);
      all[how] = { seen: await see(one), events: one.events, error: one.p.getState().error };
      one.p.dispose();
    }
    page.player.defineSimeePlayer();
    const el = document.createElement("simee-player");
    for (const [k, v] of [["view", "2d"], ["bundle", ""], ["src", "/r/one.tar"]]) el.setAttribute(k, v);
    page.host.append(el);
    for (let i = 0; i < 500 && el.player.getState().status === "loading"; i++) await page.sleep(10);
    all.element = el.player.getState().status;
    el.remove();
    return all;
  }, [`/r/${name}`, times], { answers: { "one.tar": { body: readFileSync(bundle) } } });
  assert.equal(got.folder.error, null);
  assert.equal(new Set(got.folder.seen.map((s) => s.sum)).size, 3, "three pictures");
  assert.ok(got.folder.seen.every((s) => s.number !== null));
  const [[, { rows }]] = got.folder.events;
  for (const { seen, events, error } of [got.address, got.file]) {
    assert.deepEqual([seen, error], [got.folder.seen, null]);
    // The export leaves out the attachment, a trace, and with it the three signposts that are in it.
    assert.deepEqual(events.map(([type, e]) => [type, e.rows]), [["ready", rows - 4]]);
  }
  assert.equal(got.element, "ready");
});

test("closing while everything is still on its way stops the requests and says nothing", async () => {
  const stopped = [];
  const hang = (request) => new Promise((done) => request.socket.once("close", () => (stopped.push(request.url), done({ status: 500 }))));
  const got = await inPage(async (page) => {
    const one = await page.mount({ src: "/r/webm" }, { wait: false });
    const sought = one.p.seek(1e9);
    await page.sleep(500);
    one.p.dispose();
    return { events: one.events, sought: await sought, left: page.host.childElementCount, open: page.open };
  }, [], { answers: { "webm/video.webm": hang, "webm/events.jsonl": hang } });
  assert.deepEqual([got.events, got.sought.superseded, got.left, got.open.decoders, got.open.frames], [[], true, 0, 0, 0]);
  for (let i = 0; i < 50 && stopped.length < 2; i++) await new Promise((done) => setTimeout(done, 50));
  assert.equal(stopped.length, 2, "both requests were stopped");
});

test("segments that a WebM took the place of are played on from it, at the same time", async () => {
  const name = "both-video-forms";
  const now = manifest(name);
  const { file, ...video } = now.video;
  const early = { ...now, video: { ...video, state: "segments", codec: "h264" } };
  let replaced = false;
  const answers = { [`${name}/manifest.json`]: () => (replaced ? undefined : { body: Buffer.from(JSON.stringify(early)) }) };
  for (const f of ["index.jsonl", "init.mp4", "seg-000000.m4s", "seg-000001.m4s"]) answers[`${name}/video/${f}`] = () => (replaced ? { status: 404 } : undefined);
  const got = await inPage(async (page, src) => {
    const one = await page.mount({ src });
    const before = one.glasses()[0].number;
    await fetch("/r/switch");
    const { frameTNs } = await one.p.seek(2.4e9);
    return { before, frameTNs, tNs: one.p.getState().tNs, number: one.glasses()[0].number, events: one.events.map(([t]) => t), error: one.p.getState().error };
  }, [`/r/${name}`], { answers: { ...answers, switch: () => ((replaced = true), { status: 204 }) } });
  assert.equal(file, "video.webm");
  assert.ok(asked.some((a) => a.startsWith(`${name}/video.webm`)));
  assert.deepEqual([got.tNs, got.events, got.error], [2.4e9, ["ready"], null]);
  assert.ok(got.frameTNs > 2.35e9 && got.number > 60, JSON.stringify(got));
});

test("a recording that is still being made grows, rows and video, and the playhead stays", { timeout: 60_000 }, async () => {
  const whole = manifest("segments");
  let done = false;
  const early = (file) => {
    const bytes = of("segments", file);
    return () => (done ? undefined : { body: file.startsWith("video/") ? bytes.subarray(0, bytes.indexOf(10) + 1) : bytes.subarray(0, bytes.length >> 1) });
  };
  const got = await inPage(async (page) => {
    const one = await page.mount({ src: "/r/segments" });
    await one.p.seek(1e9);
    const before = one.p.getState();
    const logs = (s) => s.lanes.find((l) => l.name === "logs").count;
    await fetch("/r/switch");
    await one.until((s) => !s.live, 20_000);
    await one.until((s) => logs(s) > logs(before));
    const after = one.p.getState();
    const { frameTNs } = await one.p.seek(after.durationNs);
    return { before, after, logs: [logs(before), logs(after)], frameTNs, events: one.events.map(([t]) => t) };
  }, [], {
    answers: {
      switch: () => ((done = true), { status: 204 }),
      "segments/manifest.json": () => (done ? undefined : { body: Buffer.from(JSON.stringify({ ...whole, state: "recording", span: { t0_ns: 0, t1_ns: 0 } })) }),
      ...Object.fromEntries(["video/index.jsonl", "logs/logcat.jsonl", "logs/unified-log.jsonl", "events.jsonl"].filter((f) => existsSync(path.join(corpus, "segments", f))).map((f) => [`segments/${f}`, early(f)])),
    },
  });
  assert.equal(got.before.live, true);
  assert.ok(got.before.durationNs > 1.5e9 && got.before.durationNs < whole.span.t1_ns, `${got.before.durationNs}`);
  assert.deepEqual([got.after.tNs, got.after.durationNs, got.events], [1e9, whole.span.t1_ns, ["ready"]]);
  assert.ok(got.logs[1] > got.logs[0], `${got.logs}`);
  assert.ok(got.frameTNs > 2.5e9, `${got.frameTNs}`);
});

test("a running recording's clients have lanes in time with the picture, and choosing a row hands it to the page", { timeout: 60_000 }, async () => {
  const whole = manifest("segments");
  const track = (name, label, color) => ({ name, label, file: `client/${name}.jsonl`, count: 0, color });
  const lines = (...rows) => Buffer.from(rows.map((r) => `${JSON.stringify(r)}\n`).join(""));
  const first = [
    { t: 2e8, kind: "text", role: "user", body: "Save it" },
    { t: 1e9, kind: "call", d: 5e8, title: "tap", ok: true, args: { x: 5, api_key: "hunter2" } },
  ];
  let more = false;
  const client = () => [track("agent", "Agent", "#3366ff"), ...(more ? [track("steps", "Steps", "#22aa66")] : [])];
  const got = await inPage(async (page) => {
    const one = await page.mount({ src: "/r/segments" });
    const lane = (name) => one.p.getState().lanes.find((l) => l.name === name);
    // How many pixels of a lane have a color.
    const painted = (name, color) => {
      const c = one.p.timeline.querySelector("canvas");
      const scale = c.width / c.getBoundingClientRect().width;
      const { y, height } = lane(name).place;
      const { data } = c.getContext("2d").getImageData(0, Math.round(y * scale), c.width, Math.round(height * scale));
      let n = 0;
      for (let i = 0; i < data.length; i += 4) n += data[i + 3] > 200 && color.every((v, k) => Math.abs(v - data[i + k]) < 4) ? 1 : 0;
      return n;
    };
    await page.sleep(100);
    const start = await one.p.seek(0);
    const shift = one.glasses()[0].number - Math.round(start.frameTNs / (1e9 / 30));
    const out = { shift, before: one.p.getState().lanes.filter((l) => l.name.startsWith("client:")), names: page.host.textContent, blue: painted("client:agent", [0x33, 0x66, 0xff]) };
    // The clients' lanes are the last, under the fold of a small page.
    one.p.timeline.scrollIntoView({ block: "end" });
    const { x, y, width } = one.p.timeline.getBoundingClientRect();
    const { place } = lane("client:agent");
    window.where = { x: x + (1.2e9 / one.p.getState().durationNs) * width, y: y + place.y + (3 * place.height) / 4 };
    await one.until((s) => s.selected);
    const chosen = one.p.getState().selected;
    const { frameTNs } = await one.p.seek(chosen.tNs);
    Object.assign(out, { chosen, event: one.events.find(([type]) => type === "select")[1], tNs: one.p.getState().tNs, frameTNs, number: one.glasses()[0].number });
    await page.sleep(100);
    out.status = page.host.querySelector("[role=status]").textContent;
    await fetch("/r/switch");
    await one.until(() => lane("client:steps")?.count > 0, 20_000);
    await page.sleep(100);
    return { ...out, after: one.p.getState(), green: painted("client:steps", [0x22, 0xaa, 0x66]), names2: page.host.textContent };
  }, [], {
    answers: {
      switch: () => ((more = true), { status: 204 }),
      "segments/manifest.json": () => ({ body: Buffer.from(JSON.stringify({ ...whole, state: "recording", tracks: { ...whole.tracks, client: client() } })) }),
      "segments/client/agent.jsonl": () => ({ body: lines(...first, ...(more ? [{ t: 2e9, kind: "log", level: "warn", body: "slow" }] : [])) }),
      "segments/client/steps.jsonl": () => ({ body: lines({ t: 5e8, kind: "span", d: 1e9, title: "1: open" }) }),
    },
    drive: async (tab) => {
      const { x, y } = await tab.read("window.where");
      await tab.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
      for (const type of ["mousePressed", "mouseReleased"]) await tab.send("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1 });
      await tab.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 1, y: 1 });
    },
  });
  assert.deepEqual(got.before.map(({ name, label, color, count }) => [name, label, color, count]), [["client:agent", "Agent", "#3366ff", 2]]);
  assert.ok(got.names.includes("Agent") && !got.names.includes("Steps") && got.names2.includes("Steps"));
  assert.ok(got.blue > 20 && got.green > 20, `${got.blue} ${got.green}`);
  const { track: on, row, tNs, endNs, kind } = got.chosen;
  assert.deepEqual([on, row, tNs, endNs, kind, got.chosen.client.title, got.chosen.client.args], ["client:agent", 1, 1e9, 1.5e9, "call", "tap", { x: 5, api_key: "[redacted]" }]);
  assert.deepEqual([got.event, got.tNs, got.status], [got.chosen, 1e9, "Agent: tap"]);
  const at = frameTimes("segments").findLast((t) => t <= 1e9);
  assert.equal(got.frameTNs, at);
  assert.equal(got.number, Math.round(at / (1e9 / 30)) + got.shift, "the picture of the row's time");
  const agent = got.after.lanes.find((l) => l.name === "client:agent");
  assert.deepEqual([agent.count, got.after.selected.row, got.after.selected.count, got.after.tNs], [3, 1, 3, 1e9]);
});

test("opening and closing 60 players leaves no decoder, frame, listener or memory", { timeout: 120_000 }, async () => {
  const got = await inPage(async (page) => {
    const sizes = [];
    let most = 0;
    const [add, remove] = [document.addEventListener, document.removeEventListener];
    const listeners = new Set();
    document.addEventListener = function (type, f, o) {
      listeners.add(f);
      // That takes it away too.
      o?.signal?.addEventListener("abort", () => listeners.delete(f));
      return add.call(this, type, f, o);
    };
    document.removeEventListener = function (type, f, o) {
      listeners.delete(f);
      return remove.call(this, type, f, o);
    };
    for (let i = 0; i < 60; i++) {
      const one = await page.mount({ src: ["/r/fold-duo", "/r/fold-duo-segments", "/r/webm"][i % 3] }, { wait: i % 4 !== 0 });
      if (i % 4 === 0) await page.sleep((i * 7) % 150);
      if (i % 4 === 1) one.p.play();
      if (i % 4 === 2) void one.p.seek(3e9);
      if (i % 2) await page.sleep((i * 13) % 200);
      most = Math.max(most, page.open.decoders);
      sizes.push(one.p.stats().wasmBytes);
      one.p.dispose();
      one.p.dispose();
    }
    await page.sleep(500);
    return { open: page.open, sizes, most, children: page.host.childElementCount, listeners: listeners.size };
  });
  assert.deepEqual([got.open.decoders, got.open.frames, got.children, got.listeners], [0, 0, 0, 0]);
  assert.ok(got.most >= 1 && got.most <= 2, `${got.most} decoders at once`);
  const late = got.sizes.slice(20).filter(Boolean);
  assert.equal(Math.max(...late), Math.max(...got.sizes.slice(0, 20)), `wasm memory ${got.sizes}`);
});

test("in React the player mounts once under StrictMode, follows its options and isn't drawn anew for each frame", async () => {
  const got = await inPage(async (page) => {
    const { createElement: h, StrictMode, createRoot, useRef, useState } = page.react;
    const { SimeePlayer, usePlayer, usePlayerState, useTick } = page.hooks;
    const out = { renders: 0, ticks: 0, players: [] };
    let set;
    function Own() {
      const [src, setSrc] = useState("/r/webm");
      const [muted, setMuted] = useState(false);
      set = { setSrc, setMuted };
      const player = usePlayer({ src, muted, view: "2d" });
      const state = usePlayerState(player);
      const time = useRef(null);
      useTick(player, (t) => {
        out.ticks++;
        if (time.current) time.current.textContent = t.time;
      });
      if (player && out.players.at(-1) !== player) out.players.push(player);
      out.renders++;
      out.state = state;
      return h("div", null, h("span", { ref: time }), h("div", { style: { width: 400, height: 300 }, ref: (el) => player && el?.append(player.stage) }));
    }
    const root = createRoot(page.host);
    root.render(h(StrictMode, null, h(Own)));
    const until = async (f) => {
      for (let i = 0; !f(); i++) {
        if (i > 1000) throw new Error(`never: ${f} ${JSON.stringify(out.state)}`);
        await page.sleep(10);
      }
    };
    await until(() => out.state?.status === "ready");
    set.setMuted(true);
    await until(() => out.state.muted);
    const [renders, ticks] = [out.renders, out.ticks];
    out.players.at(-1).play();
    await page.sleep(2000);
    const played = { renders: out.renders - renders, ticks: out.ticks - ticks };
    set.setSrc("/r/fold-duo");
    await until(() => out.state?.status === "ready" && out.state.displays.length === 2);
    const own = [];
    root.render(h(StrictMode, null, h(SimeePlayer, { src: "/r/segments", view: "2d", onPlayer: (p) => own.push(!!p) })));
    await until(() => page.host.querySelector("button")?.disabled === false);
    root.unmount();
    await page.sleep(100);
    return { played, own, players: out.players.length, open: page.open, left: page.host.childElementCount };
  });
  // StrictMode draws each change twice, and the time changes four times a second.
  assert.ok(got.played.ticks > 25, `${got.played.ticks} ticks`);
  assert.ok(got.played.renders < 30, `${got.played.renders} renders for ${got.played.ticks} frames`);
  assert.equal(got.own.at(-1), false);
  assert.equal(got.players, 2, "one for each recording");
  assert.deepEqual([got.open.decoders, got.open.frames, got.left], [0, 0, 0]);
});

test("in React an option that changes while the player is being made isn't lost", async () => {
  const got = await inPage(async (page) => {
    const { createElement: h, createRoot, useEffect, useState } = page.react;
    let player;
    function Page() {
      const [muted, setMuted] = useState(false);
      const [volume, setVolume] = useState(1);
      // As a theme provider does; the player's own effect ran before it.
      useEffect(() => (setMuted(true), setVolume(0.5)), []);
      return h(page.hooks.SimeePlayer, { src: "/r/webm", view: "2d", muted, volume, onPlayer: (p) => (player = p ?? player) });
    }
    const root = createRoot(page.host);
    root.render(h(Page));
    while (player?.getState().status !== "ready") await page.sleep(10);
    const { muted, volume } = player.getState();
    root.unmount();
    return { muted, volume };
  });
  assert.deepEqual(got, { muted: true, volume: 0.5 });
});

test("in React `bundle` opens the tar, a `File` stays open from render to render, and `bundle` from undefined to false changes nothing", async () => {
  const got = await inPage(async (page) => {
    const { createElement: h, createRoot } = page.react;
    const file = new File([await (await fetch("/r/one.tar")).blob()], "one.tar");
    const players = [];
    const root = createRoot(page.host);
    const show = async (props) => {
      const before = players.length;
      root.render(h(page.hooks.SimeePlayer, { view: "2d", onPlayer: (p) => p && players.push(p), ...props }));
      await page.sleep(200);
      for (let i = 0; players.at(-1)?.getState().status !== "ready"; i++) {
        if (i > 500) throw new Error(JSON.stringify(players.at(-1)?.getState()));
        await page.sleep(10);
      }
      return players.length - before;
    };
    const opened = [
      await show({ src: "/r/webm" }), await show({ src: "/r/webm", bundle: false }), await show({ src: "/r/one.tar", bundle: true }),
      await show({ src: file }), await show({ src: file, muted: true }),
    ];
    root.unmount();
    return opened;
  }, [], { answers: { "one.tar": { body: readFileSync(path.resolve(corpus, "../../bundles/fold-duo-segments.tar")) } } });
  assert.deepEqual(got, [1, 0, 1, 1, 0]);
});

test("after a click on the timeline, the keys of <simee-player> go on from the row", async () => {
  const got = await inPage(async (page) => {
    page.player.defineSimeePlayer();
    page.host.innerHTML = '<simee-player src="/r/webm" view="2d"></simee-player>';
    const el = page.host.firstChild;
    while (el.player?.getState().status !== "ready") await page.sleep(10);
    el.player.timeline.focus();
    const focused = document.activeElement === el.player.timeline;
    const press = async (key) => {
      document.activeElement.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
      await page.sleep(100);
      return el.player.getState().selected?.row ?? null;
    };
    return { focused, first: await press("ArrowDown"), next: await press("ArrowDown"), none: await press("Escape") };
  });
  assert.deepEqual([got.focused, got.next - got.first, got.none], [true, 1, null]);
});

test("<simee-player> plays, moves, follows its attributes and has names for assistive technology", async () => {
  const got = await inPage(async (page) => {
    page.player.defineSimeePlayer();
    page.player.defineSimeePlayer();
    page.host.innerHTML = '<simee-player src="/r/webm" view="2d" muted></simee-player><p></p>';
    const el = page.host.firstChild;
    const until = async (f) => {
      for (let i = 0; !f(); i++) {
        if (i > 1000) throw new Error(`never: ${f}`);
        await page.sleep(10);
      }
    };
    await until(() => el.player?.getState().status === "ready");
    const first = el.player;
    page.host.lastChild.append(el);
    await page.sleep(50);
    const kept = el.player === first;
    const button = el.querySelector("button");
    button.click();
    await until(() => button.textContent === "Pause");
    button.click();
    await until(() => button.textContent === "Play");
    const names = [...el.querySelectorAll("[role],[aria-label]")].filter((e) => !e.getAttribute("aria-label") && e.getAttribute("role") !== "status").length;
    const { muted } = el.player.getState();
    el.setAttribute("src", "/r/fold-duo");
    await until(() => el.player?.getState().displays.length === 2);
    // Another recording while it is out of the page, for less than it takes to notice.
    const parent = el.parentElement;
    const duo = el.player;
    el.remove();
    el.setAttribute("src", "/r/segments");
    parent.append(el);
    await until(() => el.player?.getState().status === "ready");
    const other = el.player !== duo && el.player.getState().displays.length === 1;
    el.remove();
    await page.sleep(50);
    return { other, kept, names, muted, gone: el.player, open: page.open };
  });
  assert.deepEqual([got.other, got.kept, got.names, got.muted, got.gone, got.open.decoders, got.open.frames], [true, true, 0, true, null, 0, 0]);
});

test("sound waits for a click where the browser wants one, then plays in time with the picture; Opus and PCM", async () => {
  for (const [name, first] of [["webm", null], ["audio-pcm", 0.445]]) {
    const got = await inPage(async (page, src) => {
      const given = [];
      const { start } = AudioBufferSourceNode.prototype;
      AudioBufferSourceNode.prototype.start = function (when, offset) {
        const { currentTime, outputLatency, baseLatency } = this.context;
        const data = this.buffer.getChannelData(0);
        given.push({ when, offset, seconds: this.buffer.duration, loud: Math.max(...data.subarray(0, 4000).map(Math.abs)), heard: currentTime - (outputLatency || baseLatency), at: performance.now() });
        return start.call(this, when, offset);
      };
      const one = await page.mount({ src });
      const errors = one.events.filter(([type]) => type === "error").length;
      let tick;
      one.p.onTick((t) => (tick = { tNs: t.tNs, at: performance.now() }));
      one.p.play();
      await one.until((s) => s.sound.status === "blocked");
      const blocked = { ...one.p.getState(), before: given.length, says: page.host.querySelector("[role=status]").textContent };
      window.clickNow = true;
      await one.until((s) => s.sound.status === "ready");
      one.p.pause();
      await one.p.seek(0);
      given.length = 0;
      await page.sleep(600);
      one.p.play();
      const apart = [];
      while (given.length === 0) await page.sleep(20);
      for (let i = 0; i < 40; i++) {
        await page.sleep(40);
        const g = given[0];
        const now = given.at(-1);
        // What is due at the first buffer's start, on the recording's clock as it is now: it must stay the same.
        const heard = now.heard + (performance.now() - now.at) / 1000;
        if (i > 5) apart.push(tick.tNs / 1e9 + (performance.now() - tick.at) / 1000 + (g.when - g.offset - heard));
      }
      const gaps = given.slice(1).map((g, i) => g.when - g.offset - (given[i].when - given[i].offset + given[i].seconds));
      const playing = one.p.getState();
      one.p.setMuted(true);
      const unmute = [...page.host.querySelectorAll("button")].map((b) => b.textContent);
      one.p.dispose();
      return { blocked, errors, apart, gaps, given: given.length, loud: Math.max(...given.map((g) => g.loud)), sound: playing.sound, stats: one.p.stats(), unmute };
    }, [`/r/${name}`], {
      drive: async (tab) => {
        await tab.read("window.clickNow", 20_000);
        for (const type of ["mousePressed", "mouseReleased"]) await tab.send("Input.dispatchMouseEvent", { type, x: 5, y: 5, button: "left", clickCount: 1 });
      },
    });
    assert.deepEqual([got.blocked.playing, got.blocked.before, got.errors], [true, 0, 0], "the picture played without it");
    assert.match(got.blocked.says, /No sound/);
    assert.ok(got.blocked.tNs > 0);
    assert.deepEqual(got.sound, { status: "ready", message: null });
    assert.ok(got.loud > 0.05, `${name}: ${got.loud}, silence was played`);
    assert.ok(Math.max(...got.apart) - Math.min(...got.apart) < 0.06, `${name}: ${got.apart}`);
    if (first === null) assert.ok(got.given > 40 && got.gaps.every((g) => Math.abs(g) < 1e-4), `${got.gaps}`);
    else assert.ok(Math.abs(got.apart[0] - first) < 0.05, `${got.apart[0]}`);
    assert.ok(got.unmute.includes("Unmute"));
  }
});

test("the timeline follows the page's theme", async () => {
  const got = await inPage(async (page) => {
    const one = await page.mount({ src: "/r/fold-duo" });
    const paint = () => one.p.timeline.querySelector("canvas").getContext("2d").getImageData(0, 0, 2000, 60).data.reduce((s, v) => s + v, 0);
    await page.sleep(100);
    const light = paint();
    document.documentElement.classList.add("dark");
    await page.sleep(200);
    return { light, dark: paint() };
  });
  assert.notEqual(got.light, got.dark);
});
