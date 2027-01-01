// The engine on bundles: the one that simee's own export wrote, and every committed recording packed in the same way.
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import test from "node:test";
import { encoded, files, manifest, player, sleep, until } from "../page.mjs";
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
