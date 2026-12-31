// The shadcn parts in the example dashboard, in the pinned headless Chrome under a strict Content-Security-Policy, driven
// with real clicks and keys. After player/build.sh:
//   CHROME_BIN=$(scripts/chrome-fetch.sh) node --test player/test/browser/parts.test.mjs
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test, { after, before } from "node:test";
import { build } from "../../example/build.mjs";
import { launch } from "../chrome.mjs";
import { serve } from "../server.mjs";

const CSP = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; style-src 'self'; img-src data:; base-uri 'none'; form-action 'none'";
/** Everything a page may complain about; `bad` must stay empty. */
const WATCH = `
  window.bad = [];
  addEventListener("error", (e) => bad.push(e.message));
  addEventListener("unhandledrejection", (e) => bad.push("unhandled: " + e.reason));
  document.addEventListener("securitypolicyviolation", (e) => bad.push(e.violatedDirective + " " + e.blockedURI));
  for (const kind of ["error", "warn"]) {
    const say = console[kind];
    console[kind] = (...a) => { bad.push(a.join(" ")); say(...a); };
  }`;

let [dir, server, chrome] = [];
/** Answers in place of the committed recordings, by path. */
let special = {};

before(async () => {
  dir = mkdtempSync(path.join(tmpdir(), "player-parts-"));
  await build(dir);
  server = await serve(dir, { headers: { "Content-Security-Policy": CSP }, answer: (name) => special[name]?.() });
  chrome = await launch();
}, { timeout: 120_000 });
after(async () => {
  await chrome?.close();
  await server?.close();
  if (dir) rmSync(dir, { recursive: true, force: true });
});

const KEYS = { " ": ["Space", 32], Enter: ["Enter", 13], Escape: ["Escape", 27], Tab: ["Tab", 9], Home: ["Home", 36], End: ["End", 35], ArrowLeft: ["ArrowLeft", 37], ArrowUp: ["ArrowUp", 38], ArrowRight: ["ArrowRight", 39], ArrowDown: ["ArrowDown", 40] };

/** The example at `query`, once its player is there; what `f` left open is closed, and the page must have had no complaint. */
async function inPage(query, f, { width = 1280, height = 1200, media = [], ready = true } = {}) {
  const tab = await chrome.open("about:blank");
  const { read, send } = tab;
  try {
    await send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
    await send("Emulation.setEmulatedMedia", { features: media });
    await send("Page.enable");
    await send("Page.addScriptToEvaluateOnNewDocument", { source: WATCH });
    await send("Page.navigate", { url: `${server.url}/index.html${query}` });
    if (ready) await read("window.recording?.getState().status === 'ready' || null");
    const page = {
      read,
      send,
      state: () => read("(({ selected, ...s }) => ({ ...s, selected: selected && { track: selected.track, row: selected.row } }))(recording.getState())"),
      /** Waits until an expression is true. */
      until: (expression, ms = 10_000) => read(`(async () => !!(await (${expression})) || null)()`, ms),
      text: (selector) => read(`document.querySelector(${JSON.stringify(selector)})?.textContent ?? ""`),
      box: (selector) => read(`(({ x, y, width, height }) => ({ x, y, width, height }))(document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect())`),
      async press(key, modifiers = 0) {
        const [code, windowsVirtualKeyCode] = KEYS[key] ?? [`Key${key.toUpperCase()}`, key.toUpperCase().charCodeAt(0)];
        const text = key === " " ? " " : key === "Enter" ? "\r" : key.length === 1 ? key : undefined;
        await send("Input.dispatchKeyEvent", { type: "keyDown", key, code, windowsVirtualKeyCode, modifiers, text });
        await send("Input.dispatchKeyEvent", { type: "keyUp", key, code, windowsVirtualKeyCode, modifiers });
      },
      async mouse(points) {
        const at = ([x, y], type) => send("Input.dispatchMouseEvent", { type, x, y, button: "left", buttons: type === "mouseReleased" ? 0 : 1, clickCount: 1 });
        await at(points[0], "mousePressed");
        for (const p of points.slice(1)) await at(p, "mouseMoved");
        await at(points.at(-1), "mouseReleased");
      },
      async click(selector) {
        const { x, y, width, height } = await page.box(selector);
        await page.mouse([[x + width / 2, y + height / 2]]);
      },
      focus: (selector) => read(`(document.querySelector(${JSON.stringify(selector)}).focus({ focusVisible: true }), true)`),
    };
    await f(page);
    assert.deepEqual(await read("bad"), [], "what the page logged");
  } finally {
    await tab.close();
  }
}

const label = (name) => `[aria-label="${name}"]`;
const THUMB = '[data-slot=recording-scrubber] [role=slider]';
const DETAILS = "[data-slot=recording-details]";
const near = (a, b, by, what) => assert.ok(Math.abs(a - b) <= by, `${what}: ${a}, not about ${b}`);

test("the play button plays to the end, and the time and the slider go along", { timeout: 60_000 }, async () => {
  await inPage("?run=fold-duo", async (page) => {
    await page.click(label("Play"));
    await page.until("recording.getState().playing");
    await page.until(`document.querySelector('${label("Pause")}')`);
    await page.until("!recording.getState().playing", 20_000);
    await page.until(`document.querySelector('${label("Play")}')`);
    assert.equal(await page.text("[data-slot=recording-time]"), "0:06.50");
    assert.deepEqual(await page.read(`(({ ariaValueNow, ariaValueText, ariaLabel }) => [ariaLabel, ariaValueNow, ariaValueText])(document.querySelector('${THUMB}'))`), ["Time", "6500", "0:06.50 of 0:06.50"]);
    const [thumb, track] = [await page.box(THUMB), await page.box("[data-slot=slider-track]")];
    near(thumb.x + thumb.width, track.x + track.width, 1, "the thumb's right edge at the end");
  });
});

test("the slider seeks by drag, and by the player's own steps from the keyboard", async () => {
  await inPage("?run=fold-duo", async (page) => {
    const { x, y, width, height } = await page.box("[data-slot=slider-track]");
    const middle = y + height / 2;
    await page.mouse([[x + width * 0.1, middle], [x + width * 0.3, middle], [x + width * 0.5, middle]]);
    await page.until("recording.getState().tNs > 2.9e9");
    near((await page.state()).tNs, 3.25e9, 5e7, "half way");

    await page.focus(THUMB);
    // The frame shown when the drag ended; asked once, because a seek would take a step's place.
    const before = await page.read("recording.seek(recording.getState().tNs).then((s) => s.frameTNs)");
    const time = "recording.getState().tNs";
    const at = await page.read(time);
    await page.press("ArrowRight");
    await page.until(`${time} !== ${at}`);
    const next = await page.read(time);
    near(next, before + 1e9 / 30, 2e6, "the frame after");
    // A step back goes to the last moment of the frame before.
    await page.press("ArrowDown");
    await page.until(`${time} < ${next}`);
    assert.equal(await page.read("recording.seek(recording.getState().tNs).then((s) => s.frameTNs)"), before);
    await page.press("Home");
    await page.until("recording.getState().tNs === 0");
    await page.press("ArrowRight", 8);
    await page.until("recording.getState().tNs === 120000000");
    await page.press("End");
    await page.until("recording.getState().tNs === 6500000000");
  });
});

test("a click on the timeline selects the row under it, and its details can be read, stepped and closed", async () => {
  await inPage("?run=fold-duo", async (page) => {
    const lane = await page.read("recording.getState().lanes.find((l) => l.name === 'network').place");
    const box = await page.read("(({ x, y, width }) => ({ x, y, width }))(recording.timeline.getBoundingClientRect())");
    // The first request goes from 0.258 to 0.669 s, in the upper half of its lane.
    const at = [box.x + (0.45 / 6.5) * box.width, box.y + lane.y + 4];
    await page.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: at[0], y: at[1] });
    await page.until("document.querySelector('[data-slot=recording-hover]').textContent.includes('items')");
    await page.mouse([at]);
    await page.until("recording.getState().selected");
    assert.deepEqual((await page.state()).selected, { track: "network", row: 0 });
    assert.match(await page.text(DETAILS), /Request 1 of 8.*GET.*200.*api\.example\.com\/v1\/items.*Took411 ms/);
    await page.press("ArrowDown");
    await page.until("recording.getState().selected?.row === 1");
    await page.click(label("Row after"));
    await page.until("recording.getState().selected?.row === 2");
    await page.click(label("Close the row"));
    await page.until("!recording.getState().selected");
    // The keys still are the player's.
    await page.press("Home");
    await page.until("recording.getState().tNs === 0");
  });
});

test("without a pointer: a lane's name opens its rows, the keys go through them, and a menu keeps its own", async () => {
  await inPage("?run=fold-duo", async (page) => {
    await page.focus('[aria-label^="Logs, 60 rows"]');
    await page.press("Enter");
    await page.until("recording.getState().selected?.track === 'logs'");
    await page.press("ArrowDown");
    await page.press("ArrowDown");
    await page.until("recording.getState().selected?.row === 2");
    assert.match(await page.text(DETAILS), /Log line 3 of 60.*Error.*answered 500/);
    await page.press("Escape");
    await page.until("!recording.getState().selected");
    await page.press(" ", 0);
    await page.until("recording.getState().selected?.row === 0 && recording.getState().tNs === recording.getState().selected.tNs");

    const t = (await page.state()).tNs;
    await page.focus(label("Speed, 1×"));
    await page.press("Enter");
    await page.until("document.activeElement?.role === 'menuitemradio'");
    await page.press("ArrowDown");
    await page.press("End");
    await page.until("document.activeElement?.textContent.startsWith('4')");
    await page.press("Enter");
    await page.until("recording.getState().rate === 4");
    assert.equal((await page.state()).tNs, t, "the menu's arrows and End didn't move the playhead");
    await page.until(`document.activeElement?.ariaLabel === "Speed, 4×"`);
  });
});

test("the video's lane, which the player doesn't name yet, isn't an empty band", async () => {
  await inPage("?run=fold-duo", async (page) => {
    // The first lane stands right under the ruler, and every lane that is drawn has its name.
    await page.until("Math.min(...recording.getState().lanes.filter((l) => l.place).map((l) => l.place.y)) < 28");
    const places = await page.read("recording.getState().lanes.filter((l) => l.place).length");
    assert.equal(await page.read("document.querySelectorAll('[data-slot=recording-timeline] [aria-label$=\"read the first\"]').length"), places);
  });
});

test("the timeline's tools: zoom, fit, lanes and the range", async () => {
  await inPage("?run=fold-duo", async (page) => {
    await page.read("recording.seek(3.1e9).then(() => true)");
    await page.click(label("Zoom in"));
    await page.until("!recording.getState().span.whole");
    const { span } = await page.state();
    // `zoomTimeline` leaves a twentieth of room on each side.
    near(span.t1 - span.t0, 1.1 * 3.25e9, 2e7, "about half of the recording");
    near((3.1e9 - span.t0) / (span.t1 - span.t0), 3.1 / 6.5, 0.02, "the playhead stays in its place");
    await page.click(label("Zoom out"));
    await page.until("recording.getState().span.whole");
    await page.click(label("Zoom in"));
    await page.until("!recording.getState().span.whole");
    await page.click(label("Fit the whole recording"));
    await page.until("recording.getState().span.whole");

    await page.click(label("Lanes"));
    const item = (name) => `[...document.querySelectorAll("[role=menuitemcheckbox]")].find((i) => i.textContent.startsWith("${name}"))`;
    await page.until(item("Perf"));
    const high = (await page.box("[data-slot=recording-timeline]")).height;
    await page.read(`(${item("Perf")}.click(), true)`);
    await page.until("!recording.getState().lanes.find((l) => l.name === 'perf').place");
    assert.ok((await page.box("[data-slot=recording-timeline]")).height < high);
    await page.press("Escape");
    await page.click(label("Lanes, 1 hidden"));
    await page.until(item("Perf"));
    await page.read(`(${item("Perf")}.click(), true)`);
    await page.until("recording.getState().lanes.find((l) => l.name === 'perf').place");
    await page.press("Escape");

    const choose = async (name) => {
      await page.click('[aria-label^="Range"]');
      const one = `[...document.querySelectorAll("[role^=menuitem]")].find((i) => i.textContent.startsWith("${name}"))`;
      await page.until(one);
      await page.read(`(${one}.click(), true)`);
      await page.until(`!${one}`);
    };
    await choose("Start at");
    await page.until("recording.getState().range?.t0 === 3100000000");
    await choose("Loop");
    await page.until("recording.getState().range.loop");
    await page.until(`document.querySelector('${label("Range, 0:03.10 – 0:06.50")}')`);
    await choose("Clear");
    await page.until("!recording.getState().range");
  });
});

test("3D and the camera are off while the picture is flat, and the menu says why; the sound's controls only come with sound", async () => {
  await inPage("?run=fold-duo", async (page) => {
    await page.until("recording.getState().flat");
    await page.click(label("View, 2D"));
    await page.until("document.querySelector('[role=menu]')");
    const items = await page.read("[...document.querySelectorAll('[role=menuitemradio]')].map((i) => [i.textContent, i.ariaDisabled === 'true', i.ariaChecked])");
    assert.deepEqual(items, [["Flat video", false, "true"], ["3D device", true, "false"], ["Follow the device", true, "true"], ["Move by hand", true, "false"]]);
    const { message } = (await page.state()).flat;
    assert.equal(await page.read("document.getElementById(document.querySelector('[role=menu]').getAttribute('aria-describedby')).textContent"), message);
    assert.equal(await page.read("document.querySelector('[data-slot=recording-volume]') === null"), true);
  });
  await inPage("?run=audio-pcm", async (page) => {
    await page.click(label("Mute"));
    await page.until("recording.getState().muted");
    await page.until(`document.querySelector('${label("Volume")}')?.ariaValueNow === "0"`);
    await page.click(label("Mute"));
    await page.until("!recording.getState().muted");
  });
});

test("at phone width nothing is cut off, and the row that is chosen stands under the timeline", async () => {
  for (const width of [320, 375]) {
    await inPage("?run=fold-duo", async (page) => {
      await page.read("(recording.select({ track: 'network', row: 0 }), true)");
      await page.until("recording.getState().selected");
      assert.equal(await page.read("document.documentElement.scrollWidth"), width);
      const [slider, play, speed] = [await page.box("[data-slot=recording-scrubber]"), await page.box(label("Play")), await page.box('[aria-label^="Speed"]')];
      assert.ok(slider.y + slider.height <= play.y, "the slider has a row of its own");
      near(speed.y, play.y, 1, `the buttons are in one row at ${width}`);
      const [timeline, details] = [await page.box("[data-slot=recording-timeline]"), await page.box(DETAILS)];
      assert.ok(details.y >= timeline.y + timeline.height);
      const cut = await page.read(`[...document.querySelectorAll("[data-slot=recording-player] button")].filter((b) => {
        const { left, right } = b.getBoundingClientRect();
        return left < 0 || right > innerWidth;
      }).map((b) => b.ariaLabel ?? b.textContent)`);
      assert.deepEqual(cut, []);
    }, { width, height: 1600 });
  }
});

test("the page's dark theme reaches the parts and the timeline's canvases", async () => {
  await inPage("?run=fold-duo&theme=light", async (page) => {
    // The playhead has the primary color, in the canvas over the lanes.
    const playhead = `(() => {
      const [, over] = recording.timeline.querySelectorAll("canvas");
      const x = Math.round((recording.getState().tNs / recording.getState().durationNs) * over.width);
      // The most covered of the pixels it may be on.
      const { data } = over.getContext("2d").getImageData(x - 2, over.height - 20, 5, 1);
      return [0, 4, 8, 12, 16].map((i) => [...data.slice(i, i + 4)]).sort((a, b) => b[3] - a[3])[0];
    })()`;
    await page.read("recording.seek(3.25e9).then(() => true)");
    await page.until(`${playhead}[3] > 200 && ${playhead}[0] < 60`);
    await page.click(label("Dark theme"));
    await page.until(`${playhead}[3] > 200 && ${playhead}[0] > 200`);
  });
});

test("the example says nothing about a run it doesn't know", async () => {
  await inPage("?run=unknown-fields", async (page) => {
    assert.equal(await page.text("h1"), "Unknown run");
    assert.equal(await page.read("document.querySelector('main [data-slot=badge]') === null"), true);
  });
});

test("every control has a name, and every row of the recordings can be put in words", { timeout: 120_000 }, async () => {
  for (const run of ["fold-duo", "webm", "unknown-fields", "audio-pcm"]) {
    await inPage(`?run=${run}`, async (page) => {
      await page.send("Accessibility.enable");
      const { nodes } = await page.send("Accessibility.getFullAXTree");
      const roles = /^(button|slider|menuitem\w*|region|complementary|group|image|navigation|radio|checkbox)$/;
      const nameless = nodes.filter((n) => !n.ignored && roles.test(n.role?.value) && !n.name?.value).map((n) => n.role.value);
      assert.deepEqual(nameless, []);
      const odd = await page.read(`(async () => {
        const odd = [];
        for (const { name, count } of recording.getState().lanes) {
          if (name === "video" || name === "state") continue;
          for (let row = 0; row < Math.min(count, 12); row++) {
            recording.select({ track: name, row });
            for (const end = performance.now() + 3000; ; await new Promise((done) => setTimeout(done, 5))) {
              const now = recording.getState().selected;
              if (now?.track === name && now.row === row) break;
              if (performance.now() > end) { odd.push(name + " " + row + ": not selected"); break; }
            }
            await new Promise((done) => setTimeout(done, 5));
            const el = document.querySelector("${DETAILS}");
            if (!el.querySelector("h3")?.textContent || /undefined|NaN|\\[object/.test(el.textContent)) odd.push(name + " " + row + ": " + el.textContent);
          }
        }
        return odd;
      })()`, 60_000);
      assert.deepEqual(odd, []);
    });
  }
});

test("while it loads it says so without moving for who wants less motion; a failure is an alert, and trying again works", async () => {
  // The player asks, and the page around it does for the run's facts.
  const waiting = [];
  special = { "/v1/webm/manifest.json": () => new Promise((done) => waiting.push(done)) };
  try {
    await inPage("?run=webm", async (page) => {
      await page.until("document.querySelector('[data-slot=recording-stage] .animate-spin')");
      assert.match(await page.text("[data-slot=recording-player] > [role=status]"), /Loading/);
      const moving = "[...document.querySelectorAll('[data-slot=recording-player] *')].filter((e) => getComputedStyle(e).animationName !== 'none').length";
      assert.equal(await page.read(moving), 0);
      assert.equal(await page.read(`document.querySelector('${label("Play")}').disabled`), true);
      special = { "/v1/webm/manifest.json": () => ({ status: 404 }) };
      for (const answer of waiting) answer({ status: 404 });
      await page.until("document.querySelector('[role=alert]')");
      assert.match(await page.text("[role=alert]"), /can’t be played.*manifest\.json/);
      special = {};
      await page.read("([...document.querySelectorAll('[role=alert] button')][0].click(), true)");
      await page.until("recording?.getState().status === 'ready'");
      assert.equal(await page.read("document.querySelector('[role=alert]') === null"), true);
    }, { ready: false, media: [{ name: "prefers-reduced-motion", value: "reduce" }] });
  } finally {
    special = {};
  }
});
