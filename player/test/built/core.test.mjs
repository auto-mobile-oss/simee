// The built core module over the committed recordings: it says what the native reader says (player/test/corpus.json, which
// player/core-web/tests/corpus.rs writes), its errors are typed, and damaged files never stop it. Run after a build.
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import test from "node:test";
import { ask, folder, frames, openVideo, readTracks, sum } from "../recording.mjs";

const player = path.resolve(import.meta.dirname, "../..");
const corpus = path.resolve(player, "../crates/sim-recording/testdata/recordings/v1");
const names = readdirSync(corpus).sort();
const golden = JSON.parse(readFileSync(path.join(player, "test/corpus.json"), "utf8"));
const core = await import("../../js/wasm/core/core_web.js");
const { memory } = core.initSync({ module: readFileSync(path.join(player, "js/wasm/core/core_web_bg.wasm")) });

const WIDTH = 800;
const CODES = ["missing", "format", "version", "limit", "changed"];

function open(name, piece) {
  const file = folder(path.join(corpus, name));
  const recording = new core.Recording(file("manifest.json"));
  readTracks(recording, file, piece);
  return { file, recording };
}

function report(name, piece) {
  const { file, recording } = open(name, piece);
  const lanes = {};
  for (const { name: lane, count } of JSON.parse(recording.lanes())) {
    if (count) lanes[lane] = [count, sum(Array.from({ length: count }, (_, i) => recording.row(lane, i)))];
  }
  const video = {};
  for (const [form, first] of [["webm", "video.webm"], ["segments", "video/index.jsonl"]]) {
    if (!file(first)) continue;
    const v = openVideo(core, recording, file, form);
    const parts = [];
    let [count, keys] = [0, 0];
    for (const [chunk, , tNs, keyframe, offset, length, config] of frames(v, file)) {
      const { codec, width, height } = JSON.parse(v.config(config));
      assert.match(codec, form === "webm" ? /^vp09\.00\./ : /^avc1\.[0-9a-f]{6}$/);
      assert.ok(width > 0 && height > 0);
      assert.equal(v.description(config)?.[0], form === "webm" ? undefined : 1);
      parts.push(`${tNs} ${keyframe} ${length}\n`, file(v.file(chunk)).subarray(offset, offset + length));
      count += 1;
      keys += keyframe;
    }
    video[form] = [count, keys, sum(parts)];
    v.free();
  }
  const { durationNs } = recording;
  const held = Array.from({ length: 51 }, (_, i) => recording.stateAt(Math.floor(durationNs / 50) * i) ?? new Float64Array());
  const timeline = new core.Timeline(recording, WIDTH);
  const [drawing, over] = [timeline.draw(recording), timeline.drawOver(recording, 100)];
  const hits = [];
  for (let y = 0; y < Math.trunc(timeline.height(recording)); y += 5) {
    for (let x = 0; x < WIDTH; x += 9) hits.push(timeline.hit(recording, x, y) ?? "");
  }
  const out = {
    info: sum([recording.info()]), durationNs, lanes, video, held: sum(held), drawing: [drawing.length, sum([drawing])], over: sum([over]),
    texts: sum([timeline.texts()]), hits: sum(hits),
  };
  timeline.free();
  recording.free();
  return out;
}

test("every committed recording reads as it does natively", () => {
  assert.deepEqual(names, Object.keys(golden));
  for (const name of names) {
    assert.deepEqual(report(name), golden[name], name);
    assert.deepEqual(report(name, 4096), golden[name], `${name} in pieces`);
  }
});

test("a drawing is an array of its own, which another thread can have", () => {
  const { recording } = open("fold-duo");
  const timeline = new core.Timeline(recording, WIDTH);
  const drawing = timeline.draw(recording);
  assert.ok(drawing instanceof Float32Array && drawing.buffer !== memory.buffer && drawing.byteLength === drawing.buffer.byteLength);
  const { roles, metrics } = JSON.parse(core.names());
  const texts = timeline.texts().split("\n");
  const seen = new Set();
  let at = 0;
  while (at < drawing.length) {
    const [kind, role, n, , , , , text] = drawing.subarray(at, at + 8);
    seen.add(roles[role].role);
    if (kind === 4) assert.ok(texts[text].length);
    at += 8 + (kind === 3 ? 2 * n : 0);
  }
  assert.equal(at, drawing.length);
  assert.ok(["tick", "label", "dot", "bar", "video", "lines"].every((r) => seen.has(r)), [...seen].join());
  assert.equal(metrics.length, 4);
  const sent = structuredClone(drawing, { transfer: [drawing.buffer] });
  assert.equal(drawing.length, 0);
  assert.deepEqual(sent, timeline.draw(recording));
});

test("the playhead moves by the clock, keys and seeks", () => {
  const { recording: r } = open("fold-duo");
  r.play();
  r.rate = 2;
  assert.equal(r.advance(1e9), true);
  assert.deepEqual([r.tNs, r.rate, r.playing], [2e9, 2, true]);
  assert.deepEqual([r.press("ArrowLeft", false), r.playing], [2, false]);
  assert.deepEqual([r.press("End", false), r.tNs, r.press("Tab", false)], [1, r.durationNs, 0]);
  assert.equal(r.range(), undefined);
  r.selectRange(3e9, 1e9);
  assert.deepEqual([...r.range()], [1e9, 3e9]);
  r.seek(NaN);
  assert.deepEqual([r.tNs, core.clock(61.5e9)], [0, "1:01.50"]);
  const { pictures } = JSON.parse(r.info()).video;
  assert.equal(pictures[r.pictureAt(3e9)].display, "inner");
  assert.ok(r.glassAt("outer", 3e9) < pictures[1].tNs);
});

test("a recording that grows is read on, and its video too", () => {
  const whole = folder(path.join(corpus, "segments"));
  const live = JSON.parse(Buffer.from(whole("manifest.json")));
  const manifest = (state, client) => {
    const track = { name: "agent", file: "client/agent.jsonl" };
    return Buffer.from(JSON.stringify({ ...live, state, tracks: { ...live.tracks, client: client ? [track] : [] } }));
  };
  const agent = Buffer.from('{"t":5,"kind":"call","id":"1","open":true,"title":"tap"}\n{"t":9,"kind":"end","id":"1","ok":true}\n');
  // Cut in the middle of a line.
  const early = (name) => {
    const bytes = whole(name);
    if (!name.endsWith(".jsonl")) return bytes;
    return name.startsWith("video/") ? bytes.subarray(0, bytes.indexOf(10) + 1) : bytes?.subarray(0, bytes.length >> 1);
  };
  const recording = new core.Recording(manifest("recording", false));
  readTracks(recording, early);
  const video = openVideo(core, recording, early);
  const last = ask(video, early, (v) => v.frameAt(1e18));

  recording.update(manifest("complete", true));
  const fetched = JSON.parse(recording.files());
  assert.equal(fetched.find((f) => f.path === "events.jsonl").have, whole("events.jsonl").length >> 1);
  readTracks(recording, (name) => (name === "client/agent.jsonl" ? agent : whole(name)));
  const { recording: want } = open("segments");
  for (const { name, count } of JSON.parse(want.lanes())) {
    assert.equal(recording.count(name), count, name);
    for (let i = 0; i < count; i += 1) assert.equal(recording.row(name, i), want.row(name, i));
  }
  const call = JSON.parse(recording.row("client:agent", 0));
  assert.deepEqual([call.tNs, call.endNs, call.row.ok], [5, 9, true]);

  for (const { file, start } of JSON.parse(video.needMore())) video.feed(file, start, whole(file), whole(file).length);
  assert.ok(ask(video, whole, (v) => v.frameAt(1e18))[2] > last[2]);
  assert.equal([...frames(video, whole)].length, golden.segments.video.segments[0]);
});

test("what can't be read is an error with a code, a file and a reason", () => {
  const { file, recording } = open("webm");
  const thrown = (code, name, run) =>
    assert.throws(run, (e) => {
      assert.ok(e instanceof Error);
      assert.deepEqual([e.name, e.code, e.file], ["RecordingError", code, name], e.message);
      return e.message.length > 0;
    });
  const manifest = file("manifest.json");
  thrown("format", "manifest.json", () => new core.Recording(manifest.subarray(0, 100)));
  thrown("limit", "manifest.json", () => new core.Recording(new Uint8Array((4 << 20) + 1)));
  const newer = { ...JSON.parse(Buffer.from(manifest)), schema_version: 99 };
  thrown("version", "manifest.json", () => new core.Recording(Buffer.from(JSON.stringify(newer))));
  thrown("changed", "manifest.json", () => recording.update(folder(path.join(corpus, "fold-duo"))("manifest.json")));
  thrown("missing", null, () => recording.count("weather"));
  thrown("format", "events.jsonl", () => {
    const r = new core.Recording(manifest);
    r.feed(JSON.parse(r.files()).findIndex((f) => f.path === "events.jsonl"), 5, new Uint8Array(1));
  });
  const video = new core.Video(recording);
  assert.equal(video.open(), false);
  thrown("format", "video.webm", () => video.feed("video.webm", 0, new Uint8Array(3), 1000));
  // Larger than any piece: refused before it is copied.
  const before = memory.buffer.byteLength;
  thrown("limit", "video.webm", () => video.feed("video.webm", 0, new Uint8Array(65 << 20), 65 << 20));
  assert.equal(memory.buffer.byteLength, before);
});

test("damaged files are errors with a code, and the module goes on", () => {
  let seed = 7;
  const below = (n) => {
    seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
    return (seed >>> 8) % Math.max(n, 1);
  };
  let refused = 0;
  const attempt = (run) => {
    try {
      return run();
    } catch (e) {
      // A module that stopped throws a WebAssembly.RuntimeError.
      if (!/^no /.test(e.message)) assert.ok(e.name === "RecordingError" && CODES.includes(e.code), `${e.name}: ${e.message}`);
      refused += 1;
    }
  };
  for (const name of ["fold-duo", "segments"]) {
    const file = folder(path.join(corpus, name));
    const paths = readdirSync(path.join(corpus, name), { recursive: true }).map((p) => p.replaceAll("\\", "/")).filter((p) => /\.\w+$/.test(p));
    for (let round = 0; round < 200; round += 1) {
      const bad = paths[below(paths.length)];
      const bytes = file(bad)?.slice();
      if (!bytes) continue;
      if (round % 3) for (let i = 0; i < 3; i += 1) bytes[below(bytes.length)] = below(256);
      const damaged = round % 3 ? bytes : bytes.subarray(0, below(bytes.length));
      const files = (p) => (p === bad ? damaged : file(p));
      const recording = attempt(() => new core.Recording(files("manifest.json")));
      if (!recording) continue;
      attempt(() => readTracks(recording, files));
      const timeline = new core.Timeline(recording, 300);
      timeline.draw(recording);
      for (let y = 0; y < 300; y += 9) timeline.hit(recording, 150, y);
      const video = attempt(() => openVideo(core, recording, files));
      if (video) attempt(() => [...frames(video, files)]);
      [video, timeline, recording].forEach((o) => o?.free());
    }
  }
  assert.ok(refused > 20, `${refused}`);
  assert.deepEqual(report("webm"), golden.webm);
});

test("opening and closing players doesn't take more and more memory", () => {
  const sizes = Array.from({ length: 20 }, () => {
    names.forEach((name) => report(name));
    return memory.buffer.byteLength;
  });
  assert.equal(sizes.at(-1), sizes[2], sizes.join());
});
