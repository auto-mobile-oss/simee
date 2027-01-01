// What a panic in the core module does: it stops the module for every player of the page, so this has a process of its own.
import assert from "node:assert/strict";
import test from "node:test";
import { core, encoded, files, manifest, player, sleep, until } from "../page.mjs";
import { source } from "../source.mjs";

test("a core module that stopped fails its players once, and no new one uses it", async (t) => {
  const live = files("segments");
  live["manifest.json"] = encoded({ ...manifest(live), state: "recording" });
  // The wait before a live recording is read again.
  const real = globalThis.setTimeout;
  t.mock.method(globalThis, "setTimeout", (f, ms, ...a) => real(f, ms >= 9000 ? 50 : ms, ...a));
  const running = await player(t, "segments", { own: live });
  const { p, events } = await player(t, "webm");
  // A graphics card that never answers: 3D is on its way until the module stops.
  Object.defineProperty(navigator, "gpu", { configurable: true, value: { requestAdapter: () => new Promise(() => {}) } });
  let settled = false;
  void p.setView("3d").then(() => (settled = true));

  t.mock.method(core.Video.prototype, "frameAt", () => {
    throw new WebAssembly.RuntimeError("unreachable");
  });
  t.mock.method(core.Recording.prototype, "update", () => {
    throw new WebAssembly.RuntimeError("unreachable");
  });
  await assert.rejects(p.seek(1e9));
  await until(() => p.getState().status === "failed" && running.p.getState().status === "failed");
  await until(() => settled);
  await p.setView("3d");
  await assert.rejects(p.seek(2e9));
  p.play();
  await sleep(300);
  assert.deepEqual([events, running.events], [["ready", "format"], ["ready", "format"]]);
  assert.match(p.getState().error.message, /Load the page again/);
  const { loadCore } = await source("modules");
  await assert.rejects(loadCore(), /load the page again/);
});
