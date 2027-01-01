// How fast the player is on one recording, in the pinned headless Chrome: time to `ready`, a drag over the whole timeline,
// playing, painting the lanes, and memory over many mounts. Not a test, and no published number by itself: headless Chrome
// presents to no display (docs/benchmarks.md says what may be published).
//   CHROME_BIN=$(scripts/chrome-fetch.sh) node player/test/browser/measure.mjs <recording folder> [seconds to play]
import { promises as fs, mkdtempSync, rmSync } from "node:fs";
import { loadavg, tmpdir } from "node:os";
import path from "node:path";
import { launch } from "../chrome.mjs";
import { serve } from "../server.mjs";
import { build } from "./build.mjs";

const [folder, seconds = "20"] = process.argv.slice(2);
if (!folder) {
  console.error("usage: measure.mjs <recording folder> [seconds to play]");
  process.exit(2);
}
const root = await fs.realpath(folder);
const dir = mkdtempSync(path.join(tmpdir(), "player-measure-"));
await build(dir);
const server = await serve(dir, {
  answer: async (name) => {
    if (!name.startsWith("/r/")) return undefined;
    const at = path.join(root, name.slice(3));
    return at.startsWith(root + path.sep) ? fs.readFile(at).then((body) => ({ body }), () => ({ status: 404 })) : { status: 404 };
  },
});
const chrome = await launch();
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

/** What the page does to collect the gaps between animation frames, until `stop()`. */
const GAPS = `(() => { const all = []; let last = 0, on = true; requestAnimationFrame(function f(t) { if (last) all.push(t - last); last = t; if (on) requestAnimationFrame(f); });
  return () => { on = false; all.sort((a, b) => a - b); const at = (q) => Math.round(all[Math.floor(q * (all.length - 1))] * 10) / 10;
    return { frames: all.length, p50: at(0.5), p95: at(0.95), p99: at(0.99), worst: at(1) }; }; })()`;

const out = { chrome: chrome.version, load: loadavg().map(Math.round) };
try {
  const tab = await chrome.open(`${server.url}/index.html`);
  out.ready = await tab.read(`window.page && (async () => { const t = performance.now(); const one = window.one = await page.mount({ src: "/r/" });
    const s = one.p.getState(); return { ms: Math.round(performance.now() - t), status: s.status, minutes: s.durationNs / 6e10, rows: one.events[0][1].rows, wasmMB: one.p.stats().wasmBytes >> 20 }; })()`, 120_000);

  const { x, y, width } = await tab.read(`(() => { const r = one.p.timeline.getBoundingClientRect(); return { x: r.x, y: r.y, width: r.width }; })()`);
  const mouse = (type, at) => tab.send("Input.dispatchMouseEvent", { type, x: at, y: y + 8, button: "left", buttons: type === "mouseReleased" ? 0 : 1 });
  for (const zoomed of [false, true]) {
    if (zoomed) await tab.read(`(one.p.zoomTimeline(one.p.getState().durationNs * 0.4, one.p.getState().durationNs * 0.42), true)`);
    await tab.read(`(window.shown = new Set(), window.stop = ${GAPS}, window.off = one.p.onTick(() => shown.add(one.glasses().find((g) => g.opacity === "1").number)), true)`);
    await mouse("mousePressed", x + 1);
    const n = 600;
    for (let i = 0; i < n; i++) {
      await mouse("mouseMoved", x + 1 + (width - 2) * (0.5 - 0.5 * Math.cos((i / n) * Math.PI * 4)));
      await sleep(8);
    }
    await mouse("mouseReleased", x + width / 2);
    out[zoomed ? "dragZoomed" : "drag"] = await tab.read("(off(), { gaps: stop(), pictures: shown.size })");
  }
  // Each frame another span: every one paints all lanes anew.
  out.zooming = await tab.read(`(async () => { const stop = ${GAPS}, d = one.p.getState().durationNs;
    for (let i = 0; i < 200; i++) { one.p.zoomTimeline(i * d / 1000, d - i * d / 1000); await new Promise(requestAnimationFrame); } return stop(); })()`);
  out.play = await tab.read(`(async () => { one.p.zoomTimeline(0, one.p.getState().durationNs); await one.p.seek(0); const before = one.p.stats(), stop = ${GAPS}; one.p.play();
    await page.sleep(${Number(seconds) * 1000}); one.p.pause(); const s = one.p.stats();
    return { gaps: stop(), shown: s.shown - before.shown, late: s.late - before.late, missed: s.missed - before.missed, mostFramesOpen: page.open.most }; })()`, (Number(seconds) + 60) * 1000);
  await tab.read("(one.p.dispose(), true)");
  const heap = async () => {
    await tab.send("HeapProfiler.collectGarbage");
    const { usedSize } = await tab.send("Runtime.getHeapUsage");
    return Math.round(usedSize / 1e5) / 10;
  };
  out.mounts = [];
  for (let i = 0; i < 12; i++) {
    const wasm = await tab.read(`(async () => { let size = 0; for (let i = 0; i < 5; i++) { const one = await page.mount({ src: "/r/" }); size = one.p.stats().wasmBytes; one.p.dispose(); } return size >> 20; })()`, 120_000);
    out.mounts.push({ mounts: (i + 1) * 5, wasmMB: wasm, heapMB: await heap() });
  }
  out.open = await tab.read("({ decoders: page.open.decoders, frames: page.open.frames })");
  await tab.close();
} finally {
  await chrome.close();
  await server.close();
  rmSync(dir, { recursive: true, force: true });
}
console.log(JSON.stringify(out, null, 1));
