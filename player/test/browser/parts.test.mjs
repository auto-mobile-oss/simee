// The shadcn parts in the example dashboard, on Base UI and on Radix, in the pinned headless Chrome under a strict Content-Security-Policy, driven
// with real clicks and keys. After player/build.sh:
//   CHROME_BIN=$(scripts/chrome-fetch.sh) node --test player/test/browser/parts.test.mjs
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { after, before, test as single } from "node:test";
import { build } from "../../example/build.mjs";
import { FLAVORS } from "../../example/packages.mjs";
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

const RECORDINGS = path.resolve(import.meta.dirname, "../../../crates/sim-recording/testdata/recordings/v1");
const recorded = (file) => readFileSync(path.join(RECORDINGS, file), "utf8");

let [dir, chrome] = [];
/** The example with each flavor's components, and the one that the test under way is about. */
const servers = {};
let server;
/** Answers in place of the committed recordings, by path. */
let special = {};

before(async () => {
  dir = mkdtempSync(path.join(tmpdir(), "player-parts-"));
  for (const flavor of FLAVORS) {
    await build(path.join(dir, flavor), flavor);
    servers[flavor] = await serve(path.join(dir, flavor), { headers: { "Content-Security-Policy": CSP }, answer: (name) => special[name]?.() });
  }
  chrome = await launch(process.env.CHROME_FLAGS?.split(" "));
}, { timeout: 240_000 });
after(async () => {
  await chrome?.close();
  for (const one of Object.values(servers)) await one.close();
  if (dir) rmSync(dir, { recursive: true, force: true });
});

/** The same test with each flavor's components: what the parts do doesn't depend on them. */
function test(name, ...rest) {
  const f = rest.pop();
  for (const flavor of FLAVORS) {
    single(`${flavor}: ${name}`, ...rest, async () => {
      [server, special] = [servers[flavor], {}];
      await f();
    });
  }
}

const KEYS = { " ": ["Space", 32], Enter: ["Enter", 13], Escape: ["Escape", 27], Tab: ["Tab", 9], PageUp: ["PageUp", 33], Home: ["Home", 36], End: ["End", 35], ArrowLeft: ["ArrowLeft", 37], ArrowUp: ["ArrowUp", 38], ArrowRight: ["ArrowRight", 39], ArrowDown: ["ArrowDown", 40] };

/** The example at `query`, once its player is there; what `f` left open is closed, and the page must have had no complaint. `first` runs before the page does. */
async function inPage(query, f, { width = 1280, height = 1200, media = [], ready = true, first = "" } = {}) {
  const tab = await chrome.open("about:blank");
  const { read, send } = tab;
  try {
    await send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
    // Linux has scrollbars that take 15 px of the page, a phone and a Mac have none that do.
    await send("Emulation.setScrollbarsHidden", { hidden: true });
    await send("Emulation.setEmulatedMedia", { features: media });
    await send("Page.enable");
    await send("Page.addScriptToEvaluateOnNewDocument", { source: `${WATCH};${first}` });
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
const SCRUBBER = "[data-slot=recording-scrubber] [role=slider]";
const TRACK = "[data-slot=recording-scrubber] [data-slot=recording-slider-track]";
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
    assert.deepEqual(await page.read(`(({ ariaValueNow, ariaValueText, ariaLabel }) => [ariaLabel, ariaValueNow, ariaValueText])(document.querySelector('${SCRUBBER}'))`), ["Time", "6500", "0:06.50 of 0:06.50"]);
    const [thumb, track] = [await page.box("[data-slot=recording-scrubber] [data-slot=recording-slider-thumb]"), await page.box(TRACK)];
    near(thumb.x + thumb.width, track.x + track.width, 1, "the thumb's right edge at the end");
  });
});

test("the slider seeks by drag, and by the player's own steps from the keyboard", async () => {
  await inPage("?run=fold-duo", async (page) => {
    const { x, y, width, height } = await page.box(TRACK);
    const middle = y + height / 2;
    await page.mouse([[x + width * 0.1, middle], [x + width * 0.3, middle], [x + width * 0.5, middle]]);
    await page.until("recording.getState().tNs > 2.9e9");
    near((await page.state()).tNs, 3.25e9, 5e7, "half way");

    await page.focus(SCRUBBER);
    // The frame shown when the drag ended; asked once, because a seek would take a step's place.
    const before = await page.read("recording.seek(recording.getState().tNs).then((s) => s.frameTNs)");
    const time = "recording.getState().tNs";
    const at = await page.read(time);
    await page.press("ArrowRight");
    await page.until(`${time} !== ${at}`);
    const next = await page.read(time);
    near(next, before + 1e9 / 30, 2e6, "the frame after");
    await page.press("ArrowDown");
    await page.until(`${time} < ${next}`);
    near(await page.read(time), before, 1, "the start of the frame before");
    await page.press("Home");
    await page.until("recording.getState().tNs === 0");
    await page.press("ArrowRight", 8);
    await page.until("recording.getState().tNs === 120000000");
    await page.press("End");
    await page.until("recording.getState().tNs === 6500000000");
    await page.press("Home");
    await page.until("recording.getState().tNs === 0");
    await page.press(" ");
    await page.until("recording.getState().playing");
    await page.press(" ");
    await page.until("!recording.getState().playing");
  });
});

test("a click on the timeline selects the row under it, and its details can be read, stepped and closed", async () => {
  await inPage("?run=fold-duo", async (page) => {
    // How the device was held stands over the row, and comes a moment after the rest.
    await page.until(`!document.querySelector("${DETAILS} dl").hidden`);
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
    await page.read("recording.seek(0).then(() => true)");
    await page.focus('[aria-label^="Logs, 60 rows"]');
    await page.press("Enter");
    await page.until("recording.getState().selected?.track === 'logs'");
    await page.press("ArrowDown");
    await page.press("ArrowDown");
    await page.until("recording.getState().selected?.row === 2 && recording.getState().tNs === recording.getState().selected.tNs");
    assert.match(await page.text(DETAILS), /Log line 3 of 60.*Error.*answered 500/);
    await page.press("Escape");
    await page.until("!recording.getState().selected");
    // The playhead is on the third line now, so that is the one its lane's name opens.
    await page.press(" ");
    await page.until("recording.getState().selected?.row === 2 && recording.getState().tNs === recording.getState().selected.tNs");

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

test("every lane that the player draws has its name beside it, the video's its screens and the perf lane its lines", async () => {
  await inPage("?run=fold-duo", async (page) => {
    await page.until("document.querySelector('[data-slot=recording-metrics]')");
    const { lanes, ruler, video, metrics } = await page.state();
    assert.equal(lanes[0].name, "video");
    const top = (await page.box("[data-slot=recording-timeline] canvas")).y;
    const names = await page.read(`(() => {
      const { left } = document.querySelector("[data-slot=recording-timeline] canvas").getBoundingClientRect();
      return [...document.querySelectorAll("[data-slot=recording-timeline] .border-t")].map((e) => {
        const { y, height, right } = e.getBoundingClientRect();
        return { text: e.textContent, y, height, beside: right <= left };
      });
    })()`);
    const drawn = lanes.filter((l) => l.place);
    assert.equal(names.length, drawn.length);
    drawn.forEach(({ name, label: text, place }, i) => {
      assert.ok(names[i].beside);
      if (name !== "perf") assert.ok(names[i].text.startsWith(text), `${names[i].text}, not ${text}`);
      assert.ok(names[i].y <= top + place.y + 1 && names[i].y + names[i].height >= top + place.y + place.height - 1, `${name} is beside its lane`);
    });
    assert.ok(names[0].y >= top + ruler - 1, "the first is under the ruler");
    assert.ok(video.length > 1);
    assert.match(names[0].text, /outer screen from 0:00\.\d\d, inner screen from/);
    assert.equal(metrics.length, 4);
    const lines = await page.read("[...document.querySelectorAll('[data-slot=recording-metrics] > *')].map((e) => [e.textContent, getComputedStyle(e.firstElementChild).backgroundColor])");
    assert.deepEqual(lines.map(([text]) => text), ["fps", "long frames", "cpu %", "memory"]);
    assert.equal(new Set(lines.map(([, color]) => color)).size, 4);
    assert.ok(lines.every(([, color]) => color !== "rgba(0, 0, 0, 0)"));
  });
});

test("the focused timeline takes the arrows, the loop button plays all of it over and over", async () => {
  await inPage("?run=fold-duo", async (page) => {
    // Away from the start, where the nearest row is the one attachment.
    await page.read("recording.seek(1.5e9).then(() => (recording.timeline.focus(), true))");
    await page.press("ArrowDown");
    await page.until("recording.getState().selected");
    const { track, row } = (await page.state()).selected;
    await page.press("ArrowDown");
    await page.until(`recording.getState().selected.row === ${row + 1}`);
    assert.equal((await page.state()).selected.track, track, "one key is one row");
    await page.press("Escape");
    await page.until("!recording.getState().selected");

    await page.click(label("Loop"));
    await page.until(`recording.getState().range?.loop && document.querySelector('${label("Loop")}').ariaPressed === "true"`);
    assert.equal(await page.read(`document.querySelector('${label("Range")}') !== null`), true, "all of it isn't a part");
    await page.read("recording.seek(6.3e9).then(() => (recording.play(), true))");
    await page.until("recording.getState().playing && recording.getState().tNs < 3e9");
    await page.click(label("Loop"));
    await page.until("!recording.getState().range?.loop");
  });
});

test("the timeline's tools: zoom, fit, lanes and the range", async () => {
  await inPage("?run=fold-duo", async (page) => {
    await page.read("recording.seek(3.1e9).then(() => true)");
    await page.click(label("Zoom in"));
    await page.until("!recording.getState().span.whole");
    const { span } = await page.state();
    near(span.t1 - span.t0, 3.25e9, 2e7, "half of the recording");
    near((3.1e9 - span.t0) / (span.t1 - span.t0), 3.1 / 6.5, 0.02, "the playhead stays in its place");
    await page.click(label("Zoom out"));
    await page.until("recording.getState().span.whole");
    await page.click(label("Zoom in"));
    await page.until("!recording.getState().span.whole");
    await page.click(label("Fit the whole recording"));
    await page.until("recording.getState().span.whole");

    await page.click(label("Lanes"));
    // Found and clicked at once: a menu that is just closing may still be there.
    const pick = (role, name) => page.read(`(() => {
      const one = [...document.querySelectorAll("[role^=${role}]")].find((i) => i.textContent.startsWith("${name}"));
      return one && !one.closest("[data-closed],[data-state=closed]") ? (one.click(), true) : null;
    })()`);
    // Closed is when its button has the focus again: Radix gives it back a moment later, which would close one opened meanwhile.
    const closed = () => page.until("!document.querySelector('[role=menu]') && document.activeElement?.ariaHasPopup === 'menu'");
    const high = (await page.box("[data-slot=recording-timeline]")).height;
    await pick("menuitemcheckbox", "Perf");
    await page.until("!recording.getState().lanes.find((l) => l.name === 'perf').place");
    assert.ok((await page.box("[data-slot=recording-timeline]")).height < high);
    await page.press("Escape");
    await closed();
    await page.click(label("Lanes, 1 hidden"));
    await pick("menuitemcheckbox", "Perf");
    await page.until("recording.getState().lanes.find((l) => l.name === 'perf').place");
    await page.press("Escape");
    await closed();

    const choose = async (name) => {
      await page.click('[aria-label^="Range"]');
      await pick("menuitem", name);
      await closed();
    };
    await choose("Start at");
    await page.until("recording.getState().range?.t0 === 3100000000");
    await choose("Loop");
    await page.until("recording.getState().range.loop");
    await page.until(`document.querySelector('${label("Range, 0:03.10 – 0:06.50")}')`);
    await choose("Zoom to it");
    await page.until("recording.getState().span.t0 === 3100000000 && recording.getState().span.t1 === 6500000000");
    await choose("Clear");
    await page.until("!recording.getState().range");
  });
});

test("3D and the camera are off while the picture is flat, and the menu says why", async () => {
  await inPage("?run=fold-duo", async (page) => {
    await page.until("recording.getState().flat");
    await page.click(label("View, 2D"));
    await page.until("document.querySelector('[role=menu]')");
    const items = await page.read("[...document.querySelectorAll('[role=menuitemradio]')].map((i) => [i.textContent, i.ariaDisabled === 'true', i.ariaChecked])");
    assert.deepEqual(items, [["Flat video", false, "true"], ["3D device", true, "false"], ["Follow the device", true, "true"], ["Move by hand", true, "false"]]);
    const { message } = (await page.state()).flat;
    assert.equal(await page.read("document.getElementById(document.querySelector('[role=menu]').getAttribute('aria-describedby')).textContent"), message);
  });
});

/** What is said of the sound: at the picture's edge, to a screen reader, and by the button. */
const said = (page) => page.read(`[
  document.querySelector('[data-slot=recording-sound-note]')?.textContent ?? null,
  [...document.querySelectorAll('[data-slot=recording-player] > [role=status]')].at(-1).textContent,
  document.querySelector('[data-slot=recording-volume] button').getAttribute("aria-description"),
]`);
const NOTE = "document.querySelector('[data-slot=recording-sound-note]')";

test("the sound's controls come with sound only; the mouse and the keys mute and change the volume", async () => {
  await inPage("?run=fold-duo", async (page) => {
    assert.equal(await page.read("document.querySelector('[data-slot=recording-volume]') === null"), true);
    await page.click(label("Speed, 1×"));
    await page.until("document.querySelector('[role=menu]')");
    assert.doesNotMatch(await page.text("[role=menu]"), /sound/);
  });
  await inPage("?run=audio-pcm", async (page) => {
    const volume = (percent) => page.until(`document.querySelector('${label("Volume")}').ariaValueNow === "${percent}"`);
    await volume(100);
    assert.deepEqual(await said(page), [null, "", null]);
    await page.click(label("Mute"));
    await page.until("recording.getState().muted");
    await volume(0);
    await page.until(`document.querySelector('${label("Mute")}').ariaPressed === "true"`);
    await page.press(" ");
    await page.until("!recording.getState().muted");
    await volume(100);
    await page.press("ArrowDown");
    await volume(95);
    await page.focus(label("Volume"));
    await page.press("ArrowLeft");
    await volume(90);
    await page.press("Home");
    await volume(0);
    await page.press("ArrowUp");
    await volume(5);
    const { volume: level, muted, selected, playing } = await page.state();
    assert.deepEqual([level, muted, selected, playing], [0.05, false, null, false]);

    await page.click(label("Keyboard shortcuts"));
    await page.until("document.querySelector('[role=dialog]')?.textContent.includes('change the volume')");
    await page.press("Escape");
    await page.until("!document.querySelector('[role=dialog]')");
    await page.click(label("Speed, 1×"));
    await page.until("document.querySelector('[role=menu]')");
    assert.equal(await page.read("document.getElementById(document.querySelector('[role=menu]').getAttribute('aria-describedby')).textContent"), "There is sound at 1× only");
  });
  // Without room for the slider, the button's own arrows are left.
  await inPage("?run=audio-pcm", async (page) => {
    assert.equal((await page.box(label("Volume"))).width, 0);
    await page.focus(label("Mute"));
    await page.press("ArrowDown");
    await page.until("recording.getState().volume === 0.95");
  }, { width: 375 });
});

test("a browser that wants a click first: it says so without moving anything, and the next press starts the sound and doesn't mute it", async () => {
  const words = "The sound starts with your next click or key press";
  for (const press of [(page) => page.click(label("Start the sound")), (page) => page.focus(label("Start the sound")).then(() => page.press(" ")), (page) => page.click("h1")]) {
    await inPage("?run=audio-pcm", async (page) => {
      const place = await page.box("[data-slot=recording-timeline]");
      await page.read("(recording.setLoop(true), recording.play(), true)");
      await page.until("recording.getState().sound.status === 'blocked'");
      await page.until(NOTE);
      assert.deepEqual(await said(page), [words, words, words]);
      assert.deepEqual(await page.box("[data-slot=recording-timeline]"), place);
      await press(page);
      await page.until("recording.getState().sound.status === 'ready'");
      await page.until(`!${NOTE} && document.querySelector('${label("Mute")}')`);
      const { muted, playing } = await page.state();
      assert.deepEqual([muted, playing], [false, true]);
      assert.deepEqual(await said(page), [null, "", null]);
    });
  }
});

test("sound that can't be had is said in words, and the picture plays on", { timeout: 60_000 }, async () => {
  await inPage("?run=audio-pcm", async (page) => {
    await page.click(label("Play"));
    await page.until("recording.getState().sound.status === 'unsupported'");
    await page.until(NOTE);
    const words = `No sound: ${(await page.state()).sound.message}`;
    assert.deepEqual(await said(page), [words, words, words]);
    assert.equal(await page.read(`document.querySelector('${label("Mute")}').ariaDisabled`), "true");
    assert.equal((await page.state()).error, null);
    // The words leave the picture after a while, and stay with the button.
    await page.until(`!${NOTE}`, 15_000);
    assert.deepEqual(await said(page), [null, words, words]);
  }, { first: "delete window.AudioContext" });
  special = { "/v1/audio-pcm/audio/seg-000000.pcm": () => ({ status: 404, body: "" }) };
  await inPage("?run=audio-pcm", async (page) => {
    await page.click(label("Play"));
    await page.until("recording.getState().sound.status === 'failed'");
    await page.until(NOTE);
    const words = `No sound: ${(await page.state()).sound.message}`;
    assert.deepEqual(await said(page), [words, words, words]);
    await page.click(label("Mute"));
    await page.until(`!${NOTE}`);
    assert.deepEqual(await said(page), [null, "", null]);
  });
});

test("at phone width nothing is cut off, and the row that is chosen stands under the timeline", async () => {
  // The first is the narrowest phone's with a scrollbar beside the page.
  for (const width of [305, 320, 375]) {
    await inPage("?run=fold-duo", async (page) => {
      await page.read("(recording.select({ track: 'network', row: 0 }), recording.selectRange({ t0: 1e9, t1: 2e9 }), recording.hideLanes(['perf']), true)");
      await page.until("recording.getState().selected && recording.getState().range");
      await page.until(`document.querySelector('${label("Range, 0:01.00 – 0:02.00")}')`);
      assert.equal(await page.read("document.documentElement.scrollWidth"), width);
      const [slider, play, speed] = [await page.box("[data-slot=recording-scrubber]"), await page.box(label("Play")), await page.box('[aria-label^="Speed"]')];
      assert.ok(slider.y + slider.height <= play.y, "the slider has a row of its own");
      near(speed.y, play.y, 1, `the buttons are in one row at ${width}`);
      const [timeline, details] = [await page.box("[data-slot=recording-timeline]"), await page.box(DETAILS)];
      assert.ok(details.y >= timeline.y + timeline.height);
      const cut = await page.read(`[...document.querySelectorAll("[data-slot=recording-player] button")].filter((b) => {
        const { left, right } = b.getBoundingClientRect();
        const box = b.closest("section,aside,[data-slot=recording-player]").getBoundingClientRect();
        return right > left && (left < box.left || right > box.right);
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
      // A render after the picture's: a screen reader hears what changes in a place that is there already.
      await page.until("document.querySelector('[data-slot=recording-player] > [role=status]').textContent.includes('Loading')");
      const moving = "[...document.querySelectorAll('[data-slot=recording-player] *')].filter((e) => getComputedStyle(e).animationName !== 'none').length";
      assert.equal(await page.read(moving), 0);
      assert.equal(await page.read(`document.querySelector('${label("Play")}').ariaDisabled`), "true");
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

test("a button that turns itself off keeps the focus, and what closes gives it to the picture", async () => {
  await inPage("?run=fold-duo", async (page) => {
    const focused = (name) => page.until(`document.activeElement?.ariaLabel === "${name}"`);
    const onPicture = "recording.stage.contains(document.activeElement)";
    await page.read("(recording.select({ track: 'network', row: 6 }), true)");
    await page.until(`document.querySelector('${label("Row after")}')`);
    await page.focus(label("Row after"));
    await page.press("Enter");
    await page.until(`document.querySelector('${label("Row after")}').ariaDisabled === "true"`);
    await focused("Row after");
    await page.press("Enter");
    assert.equal((await page.state()).selected.row, 7);

    // The row's own box stays the same one from row to row.
    await page.focus(label("The row"));
    await page.press("ArrowUp");
    await page.until("recording.getState().selected.row === 6");
    await focused("The row");
    await page.press("Escape");
    await page.until("!recording.getState().selected");
    await page.until(onPicture);

    await page.focus(label("Zoom in"));
    await page.press("Enter");
    await page.until("!recording.getState().span.whole");
    await page.focus(label("Fit the whole recording"));
    await page.press("Enter");
    await page.until(`document.querySelector('${label("Fit the whole recording")}').ariaDisabled === "true"`);
    await focused("Fit the whole recording");
  });
});

test("the keys that scroll a page are the player's only on the picture and the timeline, and down opens a menu", async () => {
  await inPage("?run=fold-duo", async (page) => {
    await page.read("recording.seek(3e9).then(() => (recording.select({ track: 'network', row: 3 }), true))");
    await page.until("recording.getState().selected && recording.getState().tNs === recording.getState().selected.tNs");
    await page.click(label("Zoom in"));
    const { tNs } = await page.state();
    for (const key of ["Home", "End", "PageUp"]) await page.press(key);
    await page.click("[data-slot=recording-timeline] h3");
    await page.press(" ");
    await page.focus(label("Speed, 1×"));
    await page.press("ArrowDown");
    await page.until("document.activeElement?.role === 'menuitemradio'");
    const now = await page.state();
    assert.deepEqual([now.tNs, now.playing, now.selected.row], [tNs, false, 3]);
    await page.press("Escape");
    await page.until("!document.querySelector('[role=menu]')");

    await page.read("(recording.timeline.focus(), true)");
    await page.press("Home");
    await page.until("recording.getState().tNs === 0");
  });
});

test("while it plays, a screen reader gets the time once a second, and the words about the flat picture once", async () => {
  await inPage("?run=fold-duo", async (page) => {
    await page.until("recording.getState().flat");
    const seen = await page.read(`(async () => {
      const [times, words] = [[], []];
      const slider = document.querySelector("${SCRUBBER}");
      const flat = [...document.querySelectorAll("[data-slot=recording-player] > [role=status]")].find((p) => p.textContent.startsWith("Flat view"));
      new MutationObserver(() => times.push(slider.ariaValueText)).observe(slider, { attributeFilter: ["aria-valuetext"] });
      new MutationObserver(() => words.push(flat.textContent)).observe(flat, { childList: true, characterData: true, subtree: true });
      recording.play();
      await new Promise((done) => setTimeout(done, 2500));
      recording.pause();
      await new Promise((done) => setTimeout(done, 200));
      return { times, words, at: document.querySelector("[data-slot=recording-time]").textContent, last: slider.ariaValueText };
    })()`);
    assert.ok(seen.times.length >= 2 && seen.times.length <= 5, seen.times.join("; "));
    assert.ok(seen.last.startsWith(`${seen.at} of`), `${seen.last} when it stopped at ${seen.at}`);
    assert.deepEqual(seen.words, []);
  });
});

test("rows with hostile or odd values are shown as text", async () => {
  const lines = recorded("webm/logs/unified-log.jsonl").trim().split("\n").map((l) => JSON.parse(l));
  Object.assign(lines[0], { lvl: "__proto__", tag: null, msg: "x".repeat(5000) });
  Object.assign(lines[1], { lvl: "constructor", tag: "toString", msg: { a: null } });
  const samples = recorded("webm/perf/samples.jsonl").trim().split("\n").map((l) => JSON.parse(l));
  samples[0].m = "__proto__";
  const answer = (all) => () => ({ body: Buffer.from(all.map((l) => `${JSON.stringify(l)}\n`).join("")) });
  special = {
    "/v1/webm/logs/unified-log.jsonl": answer(lines),
    "/v1/webm/logs/unified-log.idx": () => ({ status: 404 }),
    "/v1/webm/perf/samples.jsonl": answer(samples),
    "/v1/webm/perf/samples.idx": () => ({ status: 404 }),
  };
  await inPage("?run=webm", async (page) => {
    const open = async (track, row) => {
      await page.read(`(recording.select({ track: "${track}", row: ${row} }), true)`);
      await page.until(`recording.getState().selected?.track === "${track}" && recording.getState().selected.row === ${row}`);
      await page.until(`document.querySelector("${DETAILS} h3")`);
      return page.text(DETAILS);
    };
    assert.match(await open("logs", 0), /Log line.*__proto__/);
    assert.ok((await page.text(`${DETAILS} > [role=status]`)).length < 200, "a long line isn't read out whole");
    assert.match(await open("logs", 1), /toString.*constructor.*\{"a":null\}/);
    assert.match(await open("perf", 0), /__proto__/);
  });
});

/** Opens the first row of a client's lane for which `which` is true, and gives what the panel says of it. */
async function openRow(page, track, which) {
  const row = await page.read(`(async () => {
    for (let row = 0; row < recording.getState().lanes.find((l) => l.name === "${track}").count; row++) {
      recording.select({ track: "${track}", row });
      while (recording.getState().selected?.track !== "${track}" || recording.getState().selected.row !== row) await new Promise((done) => setTimeout(done, 5));
      if ((${which})(recording.getState().selected.client)) return String(row);
    }
  })()`);
  await page.until(`document.querySelector("${DETAILS}").textContent.includes("${(Number(row) + 1)} of ")`);
  return panel(page);
}
const panel = (page) => page.read(`(() => {
  const el = document.querySelector("${DETAILS} [role=group]");
  const names = [...el.querySelectorAll("dt")].map((d) => [d.textContent, d.nextElementSibling.textContent]);
  return {
    title: el.querySelector("h3").textContent,
    badge: el.querySelector("h3").nextElementSibling?.textContent ?? null,
    fields: Object.fromEntries(names),
    blocks: Object.fromEntries([...el.querySelectorAll("section")].map((b) => [b.ariaLabel, b.querySelector("h4").nextElementSibling.textContent])),
    all: el.textContent,
  };
})()`);

test("a program's own lanes have their colors, and their rows say what was done, what came of it and what was masked", async () => {
  await inPage("?run=webm", async (page) => {
    const marks = (within) => page.read(`[...document.querySelectorAll("${within} [data-slot=recording-lane-color]")].map((m) => [m.parentElement.textContent.replace(/\\d+$/, ""), getComputedStyle(m).backgroundColor])`);
    const both = [["Agent", "rgb(51, 102, 255)"], ["Test steps", "rgb(34, 170, 102)"]];
    assert.deepEqual(await marks("[data-slot=recording-timeline]"), both);
    await page.click(label("Lanes"));
    await page.until("document.querySelector('[role=menu]')");
    assert.deepEqual(await marks("[role=menu]"), both);
    await page.press("Escape");
    await page.until("!document.querySelector('[role=menu]')");

    const typed = await openRow(page, "client:agent", "(r) => r.id === 'c2'");
    assert.deepEqual([typed.title, typed.badge, typed.fields.Kind, typed.fields.Took], ["type", "OK", "Call", "40 ms"]);
    assert.deepEqual(JSON.parse(typed.blocks.Arguments), { field: "password", text: "[redacted]" });
    assert.match(typed.all, /Marked as secret and never recorded: args › text$/);

    const got = await openRow(page, "client:agent", "(r) => r.id === 'c3'");
    assert.deepEqual([got.title, got.badge, got.blocks.Error], ["get", "Failed", "404"]);
    assert.doesNotMatch(got.all, /not-marked/);

    const tapped = await openRow(page, "client:agent", "(r) => r.id === 'c1'");
    assert.deepEqual([tapped.badge, JSON.parse(tapped.blocks.Result)], ["OK", { changed: true }]);

    const said = await openRow(page, "client:agent", "(r) => r.kind === 'text'");
    assert.deepEqual([said.title, said.badge, said.fields.Kind], ["User", null, "Message"]);
    assert.match(said.all, /Check that the settings are saved\./);

    const logged = await openRow(page, "client:agent", "(r) => r.kind === 'log'");
    assert.deepEqual([logged.title, logged.badge, logged.fields.From, logged.fields.At, logged.fields.Written], ["Log line", "Warn", "harness", "0:00.98", "0:01.00"]);

    const waiting = await openRow(page, "client:agent", "(r) => r.id === 'wait'");
    assert.deepEqual([waiting.badge, "Took" in waiting.fields], ["Still open", false]);

    const failed = await openRow(page, "client:steps", "(r) => r.title === 'failed'");
    assert.deepEqual(JSON.parse(failed.blocks.Data), { expected: 200, got: 404 });
  });
});

test("the row that a program's row is part of is a click away once it was open", async () => {
  await inPage("?run=webm", async (page) => {
    const PARENT = `${DETAILS} dd button`;
    const which = "(r) => r.id === 'c1'";
    await page.read("(recording.select({ track: 'client:agent', row: 2 }), true)");
    await page.until("recording.getState().selected?.client?.id === 'c1'");
    await page.until(`document.querySelector("${DETAILS}").textContent.includes("Part of")`);
    assert.equal((await panel(page)).fields["Part of"], "run");
    assert.equal(await page.read(`document.querySelector("${PARENT}") === null`), true);
    // On the way to it all rows before it are opened, its parent too.
    await openRow(page, "client:agent", which);
    await page.until(`document.querySelector("${PARENT}")`);
    assert.match(await page.text(PARENT), /Save the settings/);
    await page.focus(PARENT);
    await page.press("Enter");
    await page.until("recording.getState().selected.client.id === 'run'");
    await page.until(`document.activeElement === document.querySelector("${DETAILS} [role=group]")`);
    await page.until(`document.querySelector("${DETAILS} h3").textContent === "Save the settings"`);
  });
});

test("a long text is cut with a button for the rest, and no text can turn the words around it", async () => {
  const long = Array.from({ length: 400 }, (_, i) => `line ${i}`).join("\n");
  const rows = [
    { t: 1e8, kind: "text", role: "assistant", body: long },
    { t: 2e8, kind: "call", title: "a\u202eb", ok: true, args: { "k\u202e": "v\u202e" }, later: "\u202ex", redacted: ["/args/a~1b/0"] },
    { t: 3e8, kind: "novel", title: "x".repeat(5000), level: "error", result: false },
  ];
  special = {
    "/v1/webm/client/agent.jsonl": () => ({ body: Buffer.from(rows.map((r) => JSON.stringify(r) + "\n").join("")) }),
    "/v1/webm/client/agent.idx": () => ({ status: 404, body: "" }),
  };
  await inPage("?run=webm", async (page) => {
    const MORE = `${DETAILS} [role=group] button[aria-expanded]`;
    const first = await openRow(page, "client:agent", "(r) => r.kind === 'text'");
    assert.match(first.all, /line 11…Show all [\d,]+ characters/);
    await page.focus(MORE);
    await page.press(" ");
    await page.until(`document.querySelector("${MORE}").ariaExpanded === "true"`);
    assert.match((await panel(page)).all, /line 399Show less/);
    assert.equal((await page.state()).playing, false);
    await page.press(" ");
    await page.until(`document.querySelector("${MORE}").ariaExpanded === "false"`);

    const call = await openRow(page, "client:agent", "(r) => r.kind === 'call'");
    assert.doesNotMatch(call.all, /\u202e/);
    assert.equal(call.title, "a\\u{202e}b");
    assert.equal(call.fields.later, "\\u{202e}x");
    assert.match(call.all, /never recorded: args › a\/b › 0$/);

    const novel = await openRow(page, "client:agent", "(r) => r.kind === 'novel'");
    assert.deepEqual([novel.badge, novel.fields.Kind, novel.blocks.Result], ["Error", "Novel", "false"]);
    assert.match(novel.title, /^x{200}…Show all 5,000 characters$/);
    assert.ok((await page.read(`document.querySelector("${DETAILS} > [role=status]").textContent.length`)) < 200);
    const wide = await page.read(`(({ scrollWidth, clientWidth }) => scrollWidth - clientWidth)(document.querySelector("${DETAILS} [role=group]"))`);
    assert.equal(wide, 0);
  });
});

test("a row that can't be put in words says so, and the player around it stays", async () => {
  await inPage("?run=fold-duo", async (page) => {
    // How long a request took is written with it.
    await page.read("(Number.prototype.toFixed = () => { throw new Error('odd row') }, recording.select({ track: 'network', row: 0 }), true)");
    await page.until(`document.querySelector("${DETAILS}").textContent.includes("This row can’t be shown")`);
    await page.click(label("Row after"));
    await page.until("recording.getState().selected.row === 1");
    await page.read("(recording.select({ track: 'logs', row: 2 }), true)");
    await page.until(`document.querySelector("${DETAILS}").textContent.includes("answered 500")`);
    // React says what it caught.
    assert.ok(await page.read("bad.length > 0 && bad.splice(0).every((b) => b.includes('odd row'))"));
  });
});

test("a recording that doesn't say which screen its video is of names none", async () => {
  const manifest = JSON.parse(recorded("fold-duo/manifest.json"));
  for (const picture of manifest.video.pictures) delete picture.display;
  special = { "/v1/fold-duo/manifest.json": () => ({ body: Buffer.from(JSON.stringify(manifest)) }) };
  await inPage("?run=fold-duo", async (page) => {
    assert.deepEqual((await page.state()).video.map((p) => p.display), [null, null, null]);
    assert.match(await page.text("[data-slot=recording-timeline] div.border-t"), /^Video: from 0:00\.\d\d, from 0:01\.\d\d, from 0:0\d\.\d\d$/);
    assert.doesNotMatch(await page.text("[data-slot=recording-player]"), /null|undefined/i);
  });
});

test("a recording without video says so", async () => {
  const { video, ...manifest } = JSON.parse(recorded("webm/manifest.json"));
  assert.ok(video);
  special = { "/v1/webm/manifest.json": () => ({ body: Buffer.from(JSON.stringify(manifest)) }) };
  await inPage("?run=webm", async (page) => {
    await page.until("document.querySelector('[data-slot=recording-stage]').textContent.includes('This recording has no video')");
  });
});

test("another recording begins at its start while it loads, and trying again keeps the focus in the player", async () => {
  const waiting = [];
  await inPage("?run=fold-duo", async (page) => {
    await page.read("recording.seek(3e9).then(() => true)");
    await page.until("document.querySelector('[data-slot=recording-time]').textContent !== '0:00.00' && !document.querySelector('[data-slot=recording-details] dl').hidden");
    special = { "/v1/webm/manifest.json": () => new Promise((done) => waiting.push(done)) };
    await page.read("([...document.querySelectorAll('nav button')].find((b) => b.textContent === 'webm').click(), true)");
    await page.until("document.querySelector('[data-slot=recording-stage] .animate-spin')");
    assert.deepEqual(await page.read(`(() => {
      const slider = document.querySelector("${SCRUBBER}");
      return [document.querySelector("[data-slot=recording-time]").textContent, slider.ariaValueNow, slider.style.getPropertyValue("--share"), document.querySelector("${DETAILS} dl").hidden];
    })()`), ["0:00.00", "0", "0", true]);
    special = { "/v1/webm/manifest.json": () => ({ status: 404 }) };
    for (const answer of waiting) answer({ status: 404 });
    await page.until("document.querySelector('[role=alert] button')");
    special = {};
    await page.focus("[role=alert] button");
    await page.press("Enter");
    await page.until("recording?.getState().status === 'ready'");
    assert.equal(await page.read("document.querySelector('[data-slot=recording-player]').contains(document.activeElement)"), true);
  });
});

test("a lane's name has for a screen reader the words that one sees", async () => {
  await inPage("?run=fold-duo", async (page) => {
    await page.until("document.querySelector('[data-slot=recording-metrics]')");
    const names = await page.read(`[...document.querySelectorAll("[data-slot=recording-timeline] button.border-t")].map((b) => {
      const words = [...b.querySelectorAll("span")].filter((s) => s.children.length === 0 && s.textContent).map((s) => s.textContent);
      return { label: b.ariaLabel, words };
    })`);
    assert.ok(names.length > 5);
    for (const { label: name, words } of names) {
      assert.ok(words.length > 0 && words.every((w) => name.includes(w)), `${words} in ${name}`);
    }
  });
});

test("a player that another recording took the place of leaves the page's memory", async () => {
  await inPage("?run=fold-duo", async (page) => {
    await page.read("(window.gone = [], true)");
    for (const run of ["webm", "fold-duo", "webm", "fold-duo"]) {
      await page.read(`(window.was = recording, gone.push(new WeakRef(recording)), recording.play(), [...document.querySelectorAll("nav button")].find((b) => b.textContent === "${run}").click(), true)`);
      await page.until("recording && recording !== was && recording.getState().status === 'ready'");
    }
    await page.read("(window.was = null, true)");
    let left;
    for (let i = 0; i < 20; i++) {
      await page.send("HeapProfiler.collectGarbage");
      left = await page.read("String(gone.filter((r) => r.deref()).length)");
      if (left <= 1) break;
      await new Promise((done) => setTimeout(done, 100));
    }
    // React may still hold what it drew last.
    assert.ok(left <= 1, `${left} of 4 closed players are still there`);
  });
});
