// The engine on bundles: the one that simee's own export wrote, and every committed recording packed in the same way.
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import test from "node:test";
import { encoded, files, manifest, player, sleep, until } from "../page.mjs";
import { failure, stage } from "../scene.mjs";
import { tar } from "../tar.mjs";

const testdata = new URL("../../../crates/sim-recording/testdata/", import.meta.url);
const pack = (own) => new Blob([tar(Object.entries(own).map(([name, bytes]) => [`rec-1/${name}`, bytes]))]);

/** What a player shows at three times, and what it says of the recording. */
async function look({ p, events }) {
  const { durationNs, lanes, video, displays, sound, error, title } = p.getState();
  const seen = [];
  for (const share of [0, 0.4, 0.9]) {
    const { frameTNs } = await p.seek(Math.floor(durationNs * share));
    seen.push([frameTNs, p.stage.children.find((c) => c.style.opacity === "1").shown]);
  }
  return { durationNs, lanes, video, displays, sound, error, title, events, seen };
}

test("the bundle that simee's export wrote plays as its recording does", async (t) => {
  const name = "fold-duo-segments";
  const bundle = new Blob([readFileSync(new URL(`bundles/${name}.tar`, testdata))]);
  const { p, events } = await player(t, name, { src: bundle });
  const [got, was] = [await look({ p, events }), await look(await player(t, name))];
  assert.equal(got.seen.length, 3);
  assert.ok(got.seen.every(([, data]) => data));
  const rows = ({ lanes }) => Object.fromEntries(lanes.map((l) => [l.name, l.count]));
  // The export leaves the attachments out: here a trace, which the signposts are in.
  assert.deepEqual([rows(was).attachments, rows(was).signposts], [1, 3]);
  assert.deepEqual({ attachments: 0, ...rows(got) }, { ...rows(was), attachments: 0, signposts: 0 });
  assert.deepEqual({ ...got, lanes: 0 }, { ...was, lanes: 0 });
  const { tNs } = p.getState();
  p.play();
  await until(() => p.getState().tNs > tNs || !p.getState().playing);
});

for (const name of readdirSync(new URL("recordings/v1/", testdata))) {
  test(`${name} is the same from a tar as from its folder`, async (t) => {
    assert.deepEqual(await look(await player(t, name, { src: pack(files(name)) })), await look(await player(t, name)));
  });
}

test("a bundle of a recording that was still being made isn't live, and is as long as its video", async (t) => {
  const own = files("segments");
  const { span, ...m } = manifest(own);
  own["manifest.json"] = encoded({ ...m, state: "recording", span: { ...span, t1_ns: 1e6 } });
  const { p } = await player(t, "segments", { src: pack(own) });
  await until(() => p.getState().durationNs > 2e9);
  assert.equal(p.getState().live, false);
  const live = await player(t, "segments", { own });
  await until(() => live.p.getState().durationNs === p.getState().durationNs);
  assert.equal(live.p.getState().live, true);
});

/** A bundle on a host where it can be replaced, with segments so large that the later ones aren't read at once. */
async function replaceable(t, recording = "segments", options = {}) {
  const own = files(recording);
  for (const [name, bytes] of Object.entries(own)) {
    if (!name.endsWith(".m4s")) continue;
    // A `free` box behind it.
    const more = new Uint8Array(bytes.length + 300_000);
    more.set(bytes);
    new DataView(more.buffer).setUint32(bytes.length, 300_000);
    more.set(new TextEncoder().encode("free"), bytes.length + 4);
    own[name] = more;
  }
  const rank = (name) => (name === "manifest.json" ? 0 : name.startsWith("video/") ? 2 : 1);
  const packed = (now) => tar(Object.entries(now).sort(([a], [b]) => rank(a) - rank(b) || (a < b ? -1 : 1)).map(([name, bytes]) => [`rec-1/${name}`, bytes]));
  const host = { tar: packed(own), version: 1 };
  const fetch = async (_, { headers }) => {
    const [start, end] = headers.Range.match(/\d+/g).map(Number);
    const to = Math.min(end + 1, host.tar.length);
    return new Response(host.tar.slice(start, to), { status: 206, headers: { ETag: `"${host.version}"`, "Content-Range": `bytes ${start}-${to - 1}/${host.tar.length}` } });
  };
  const made = await player(t, recording, { src: "https://h.test/x", bundle: true, fetch, ...options });
  return { ...made, own, replace: (now) => Object.assign(host, { tar: packed(now), version: host.version + 1 }), host };
}
const counts = (p) => Object.fromEntries(p.getState().lanes.map((l) => [l.name, l.count]));

test("the same recording exported again plays on from the new tar; a host that never says the same twice is an error", async (t) => {
  const { p, events, own, replace, host } = await replaceable(t);
  const { durationNs } = p.getState();
  replace(own);
  assert.ok((await p.seek(durationNs * 0.9)).frameTNs > durationNs * 0.8);
  assert.deepEqual([events, p.getState().error], [["ready"], null]);
  Object.defineProperty(host, "version", { get: () => performance.now() });
  for (let i = 0; i < 6 && !p.getState().error; i++) await p.seek(i % 2 ? durationNs * 0.9 : 0).catch(() => {});
  assert.equal(p.getState().error.code, "fetch");
});

test("a bundle may be exported again any number of times, if not all in a minute", async (t) => {
  const { p, own, replace } = await replaceable(t);
  const { durationNs } = p.getState();
  const real = performance.now;
  let later = 0;
  performance.now = () => real.call(performance) + later;
  t.after(() => (performance.now = real));
  for (let i = 1; i <= 8; i++) {
    replace(own);
    await p.seek(i % 2 ? durationNs * 0.9 : 0);
    assert.equal(p.getState().error, null, `export ${i}`);
    later += 21_000;
  }
});

test("the selected row is found again in a bundle that was exported again, or isn't selected any more", async (t) => {
  for (const gone of [false, true]) {
    const { p, own, replace } = await replaceable(t);
    const told = [];
    p.on("select", (e) => told.push(e && e.row));
    p.select({ track: "input", row: 1 });
    await until(() => p.getState().selected);
    const { selected } = p.getState();
    await p.seek(0);
    const lines = new TextDecoder().decode(own["events.jsonl"]).trim().split("\n");
    const input = lines.filter((l) => JSON.parse(l).track === "input");
    const left = lines.filter((l) => l !== input[gone ? 1 : 0]);
    const m = manifest(own);
    m.tracks.events.count = left.length;
    replace({ ...own, "manifest.json": encoded(m), "events.jsonl": new TextEncoder().encode(`${left.join("\n")}\n`) });
    await p.seek(p.getState().durationNs * 0.9);
    await until(() => counts(p).input === input.length - 1);
    assert.deepEqual(p.getState().selected, gone ? null : { ...selected, row: 0, count: input.length - 1 });
    assert.deepEqual(told, [1, gone ? null : 0]);
  }
});

test("3D goes on with the bundle that was exported again: its fold, its pictures and its device", async (t) => {
  Object.defineProperty(navigator, "gpu", { configurable: true, value: { requestAdapter: async () => ({}) } });
  t.after(() => delete navigator.gpu);
  for (const other of [false, true]) {
    Object.assign(stage, { scenes: [], gpus: [], handles: 0, before: {}, displays: ["outer", "inner"] });
    const { p, own, replace, events } = await replaceable(t, "fold-duo-segments", { view: "3d", cameraScript: { steps: [] }, camera: "script" });
    await until(() => p.getState().view === "3d");
    const [scene] = stage.scenes;
    const last = () => stage.scenes.at(-1).drawn.at(-1);
    const scripts = (s) => s.calls.filter(([, mode]) => typeof mode === "object").length;
    await p.seek(5.5e9);
    await until(() => last().live === "inner" && Object.keys(last().pictures).length === 2);
    const [given, handles] = [scene.given.length, stage.handles];
    const m = manifest(own);
    const state = new TextDecoder().decode(own["device_state.jsonl"]);
    assert.ok(state.includes('"angle":180.0'));
    replace({
      ...own,
      "manifest.json": encoded({ ...m, label: "again", device: { ...m.device, ...(other && { name: "Another" }) } }),
      "device_state.jsonl": new TextEncoder().encode(state.replaceAll('"angle":180.0', '"angle":90.00')),
    });
    await p.seek(3.5e9);
    await until(() => p.getState().title === "again" && p.getState().view === "3d" && last().tNs === 3.5e9 && last().hinge === 90);
    await until(() => Object.keys(last().pictures).length === 2);
    assert.equal(p.getState().error, null);
    assert.equal(p.getState().camera, "script");
    const now = stage.scenes.at(-1);
    assert.equal(now.info.device, other ? "Another" : m.device.name);
    assert.deepEqual([stage.scenes.length, scene.freed, stage.handles], other ? [2, true, handles] : [1, false, handles]);
    assert.deepEqual(events, other ? ["ready", "3d", "2d", "3d"] : ["ready", "3d"]);
    assert.equal(scripts(now), other ? 1 : 2, "the script's hinge steps set off from the new angles");
    // The glass that is off had a picture of the same time, of the recording that was there before.
    const since = other ? now.given : scene.given.slice(given);
    assert.deepEqual([...new Set(since.map(([display]) => display))].sort(), ["inner", "outer"]);
    p.dispose();
  }
});

test("a device without a 3D model stays flat, until the bundle is another device's", async (t) => {
  Object.defineProperty(navigator, "gpu", { configurable: true, value: { requestAdapter: async () => ({}) } });
  t.after(() => delete navigator.gpu);
  Object.assign(stage, { scenes: [], gpus: [], handles: 0, displays: ["outer", "inner"], before: { scene: () => { throw failure("no-body", "none"); } } });
  const { p, own, replace } = await replaceable(t, "fold-duo-segments", { view: "3d" });
  await until(() => p.getState().flat?.reason === "no-body");
  await p.seek(5.5e9);
  stage.before = {};
  const m = manifest(own);
  replace({ ...own, "manifest.json": encoded({ ...m, label: "again", device: { ...m.device, name: "Another" } }) });
  await p.seek(3.5e9);
  await until(() => p.getState().view === "3d");
  assert.equal(p.getState().flat, null);
});

test("a bundle exported again with fewer events shows those alone", async (t) => {
  const { p, events, own, replace } = await replaceable(t);
  const lines = new TextDecoder().decode(own["events.jsonl"]).trim().split("\n").slice(2);
  const m = manifest(own);
  m.tracks.events.count = lines.length;
  const now = { ...own, "manifest.json": encoded(m), "events.jsonl": new TextEncoder().encode(`${lines.join("\n")}\n`) };
  const was = counts(p);
  replace(now);
  await p.seek(p.getState().durationNs * 0.9);
  const fresh = await player(t, "segments", { src: pack(now) });
  await until(() => JSON.stringify(counts(p)) === JSON.stringify(counts(fresh.p)));
  assert.notDeepEqual(counts(p), was);
  assert.deepEqual(events, ["ready"]);
});

test("a damaged bundle says so: nothing to show without a manifest, and the rest of it where there is one", async (t) => {
  const none = await player(t, "webm", { src: new Blob(["<!DOCTYPE html>".padEnd(1000)]) });
  assert.deepEqual([none.p.getState().status, none.events], ["failed", ["format"]]);
  const own = files("segments");
  const whole = pack(Object.fromEntries(Object.entries(own).sort(([a], [b]) => b.startsWith("manifest") - a.startsWith("manifest"))));
  const cut = await player(t, "segments", { src: whole.slice(0, whole.size / 2) });
  await sleep(50);
  assert.equal(cut.p.getState().status, "ready");
  assert.equal(cut.p.getState().error.code, "format");
  assert.match(cut.p.getState().error.message, /cut off/);
});
