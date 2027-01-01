// Just enough of a page for the engine to run in Node: elements that hold their attributes and children, canvases that
// know the last frame drawn on them, and animation frames from a timer. With the real core module and a stand-in for
// WebCodecs; what needs a layout or real pictures is tested in Chrome (browser/).
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { Codecs, memorySource } from "./fakes.mjs";
import { source } from "./source.mjs";

export const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

class Element extends EventTarget {
  style = { setProperty() {} };
  children = [];
  attributes = {};
  isConnected = true;
  width = 0;
  height = 0;
  /** The data of the frame on a canvas. */
  shown = null;
  append(...all) {
    this.children = [...this.children.filter((c) => !all.includes(c)), ...all];
  }
  remove() {}
  contains(el) {
    return el === this || this.children.some((c) => c.contains(el));
  }
  closest() {
    return null;
  }
  setAttribute(name, value) {
    this.attributes[name] = value;
  }
  getAttribute(name) {
    return this.attributes[name] ?? null;
  }
  setPointerCapture() {}
  getBoundingClientRect() {
    return { x: 0, y: 0, width: 600, height: 200 };
  }
  getContext() {
    const own = {
      measureText: (text) => ({ width: text.length * 6 }),
      getImageData: () => ({ data: [0, 0, 0, 255] }),
      clearRect: () => (this.shown = null),
      drawImage: (frame) => {
        if (frame.closed) throw new Error("a closed frame was drawn");
        this.shown = frame.data;
      },
    };
    return new Proxy(own, { get: (o, name) => o[name] ?? (() => {}) });
  }
}

/** A media query that a test can say has changed. */
export const queries = [];

Object.assign(globalThis, {
  Element,
  document: Object.assign(new EventTarget(), {
    hidden: false, baseURI: "https://h.test/", createElement: () => new Element(), documentElement: new Element(), body: new Element(),
  }),
  ResizeObserver: class {
    constructor(f) {
      this.f = f;
    }
    observe() {
      this.timer = setTimeout(() => this.f([{ contentRect: { width: 600, height: 400 } }]));
    }
    disconnect() {
      clearTimeout(this.timer);
    }
  },
  MutationObserver: class {
    observe() {}
    disconnect() {}
  },
  matchMedia: (media) => {
    const query = Object.assign(new EventTarget(), { media, matches: false });
    queries.push(query);
    return query;
  },
  getComputedStyle: () => ({ getPropertyValue: () => "", fontFamily: "x" }),
  devicePixelRatio: 1,
  requestAnimationFrame: (f) => setTimeout(() => f(performance.now()), 16),
  cancelAnimationFrame: clearTimeout,
});

export const codecs = new Codecs();
codecs.install();
export const core = await import("../js/wasm/core/core_web.js");
core.initSync({ module: readFileSync(new URL("../js/wasm/core/core_web_bg.wasm", import.meta.url)) });
const { createPlayer } = await source("engine");

const corpus = path.resolve(import.meta.dirname, "../../crates/sim-recording/testdata/recordings/v1");

/** A committed recording's files by their path in it. */
export function files(name) {
  const root = path.join(corpus, name);
  const all = readdirSync(root, { recursive: true, withFileTypes: true }).filter((e) => e.isFile()).map((e) => path.join(e.parentPath, e.name));
  return Object.fromEntries(all.map((at) => [path.relative(root, at).replaceAll("\\", "/"), new Uint8Array(readFileSync(at))]));
}

export const manifest = (own) => JSON.parse(new TextDecoder().decode(own["manifest.json"]));
export const encoded = (value) => new TextEncoder().encode(JSON.stringify(value));

/** Waits until `f` is true. */
export async function until(f, ms = 5000) {
  for (const end = performance.now() + ms; !f(); await sleep(5)) {
    if (performance.now() > end) throw new Error(`not so after ${ms} ms: ${f}`);
  }
}

/** A player on a committed recording, or on `own` files; `answer` is `memorySource`'s. It is closed after the test. */
export async function player(t, name, { answer, own = files(name), wait = true, ...options } = {}) {
  const p = createPlayer({ src: memorySource(own, { answer }), view: "2d", ...options });
  t.after(() => p.dispose());
  const events = [];
  for (const type of ["ready", "error"]) p.on(type, (e) => events.push(type === "error" ? e.code : type));
  if (wait) await until(() => p.getState().status !== "loading");
  return { p, events, own };
}

/** A pointer event on the timeline; the ruler is at its top. */
export function pointer(p, type, x, { y = 2, id = 1 } = {}) {
  p.timeline.dispatchEvent(Object.assign(new Event(type), { button: 0, clientX: x, clientY: y, pointerId: id, shiftKey: false }));
}
