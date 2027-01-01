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

test("a client's lane is drawn in its color, named, hit and hidden like the others", () => {
  const { recording } = open("webm");
  const timeline = new core.Timeline(recording, WIDTH);
  const { roles } = JSON.parse(core.names());
  const clients = JSON.parse(recording.lanes()).filter(({ client }) => client !== null);
  assert.deepEqual(clients.map(({ name, client }) => [name, client]), [["client:agent", 0], ["client:steps", 1]]);
  assert.ok(clients.every(({ color }) => color === null || /^#[0-9a-f]{6}$/.test(color)));
  const drawn = () => {
    const drawing = timeline.draw(recording);
    const seen = new Set();
    for (let at = 0; at < drawing.length; at += 8 + (drawing[at] === 3 ? 2 * drawing[at + 2] : 0)) {
      const { track, client } = roles[drawing[at + 1]];
      if (track === "client") seen.add(client);
    }
    return [...seen].sort();
  };
  assert.deepEqual(drawn(), [0, 1]);
  const shown = JSON.parse(timeline.lanes(recording));
  for (const { name, label, count } of clients) {
    const lane = shown.find((l) => l.name === name);
    assert.equal(lane.label, label);
    for (let row = 0; row < count; row += 1) {
      const [x0, x1, y, height] = timeline.placeOf(recording, name, row);
      assert.ok(x1 >= x0 && y >= lane.y && y + height <= lane.y + lane.height + 0.01);
      const hit = JSON.parse(timeline.hit(recording, x0, y + height / 2));
      assert.ok(hit.lane === name && hit.row !== null && hit.text.length > 0);
    }
  }
  timeline.hide(["client:agent", "client:later"]);
  assert.deepEqual(drawn(), [1]);
  assert.equal(timeline.placeOf(recording, "client:agent", 0), undefined);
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
  // No place in a file: it must not be taken for the start, which would replace what there is.
  recording.update(manifest);
  const events = JSON.parse(recording.files()).findIndex((f) => f.path === "events.jsonl");
  for (const start of [NaN, -1, Infinity, 0.5]) thrown("format", "events.jsonl", () => recording.feed(events, start, new Uint8Array(1)));
  thrown("limit", "events.jsonl", () => recording.feed(events, 0, new Uint8Array((256 << 20) + 1)));
  thrown("missing", null, () => recording.feed(999, 0, new Uint8Array(1)));
  recording.finish();
  assert.deepEqual(rows(recording), rows(open("webm").recording));
  const video = new core.Video(recording);
  assert.equal(video.open(), false);
  thrown("format", "video.webm", () => video.feed("video.webm", 0, new Uint8Array(3), 1000));
  thrown("format", "video.webm", () => video.feed("video.webm", NaN, new Uint8Array(3), 1000));
  // Larger than any piece: refused before it is copied.
  const before = memory.buffer.byteLength;
  thrown("limit", "video.webm", () => video.feed("video.webm", 0, new Uint8Array(65 << 20), 65 << 20));
  assert.equal(memory.buffer.byteLength, before);
});

/** Numbers below another, the same ones at each run. */
function numbers() {
  let seed = 7;
  return (n) => {
    seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
    return (seed >>> 8) % Math.max(n, 1);
  };
}

/** `bytes` cut off, or with something else in some places. */
function damage(bytes, round, below) {
  if (round % 3 === 0) return bytes.subarray(0, below(bytes.length));
  const out = bytes.slice();
  for (let i = 0; i < 3; i += 1) out[below(out.length)] = below(256);
  return out;
}

const rows = (r) =>
  JSON.parse(r.lanes()).flatMap(({ name, count }) => [`${name} ${count}`, ...Array.from({ length: count }, (_, i) => r.row(name, i))]);

test("a file that is damaged between two updates costs no more than itself", () => {
  const below = numbers();
  for (const name of ["fold-duo", "webm"]) {
    const { file, recording: fresh } = open(name);
    const want = rows(fresh);
    const paths = ["manifest.json", ...JSON.parse(fresh.files()).map((f) => f.path)];
    fresh.free();
    for (let round = 0; round < 150; round += 1) {
      const { recording } = open(name);
      const bad = paths[below(paths.length)];
      const damaged = damage(file(bad), round, below);
      try {
        const files = (p) => (p === bad ? damaged : file(p));
        recording.update(files("manifest.json"));
        readTracks(recording, files);
      } catch (e) {
        assert.ok(e.name === "RecordingError" && CODES.includes(e.code), `${e.name}: ${e.message}`);
      }
      rows(recording);
      recording.update(file("manifest.json"));
      JSON.parse(recording.files()).forEach(({ path: p }, i) => {
        recording.feed(i, 0, file(p));
        recording.end(i);
      });
      recording.finish();
      assert.deepEqual(rows(recording), want, `${name}, ${bad} at ${round}`);
      recording.free();
    }
  }
});

test("a replaced track is shown once all of it is there", () => {
  const { file, recording } = open("webm");
  const name = "client/agent.jsonl";
  const old = rows(recording);
  const longer = Buffer.concat([Buffer.from('{"t":1,"kind":"point","title":"new"}\n'), file(name), file(name)]);
  recording.update(file("manifest.json"));
  const i = JSON.parse(recording.files()).findIndex((f) => f.path === name);
  assert.equal(JSON.parse(recording.files())[i].have, 0);
  recording.feed(i, 0, longer.subarray(0, 200));
  recording.finish();
  assert.deepEqual(rows(recording), old);
  recording.update(file("manifest.json"));
  readTracks(recording, (p) => (p === name ? longer : file(p)));
  assert.equal(JSON.parse(recording.row("client:agent", 0)).row.title, "new");
  assert.equal(JSON.parse(recording.files())[i].have, longer.length);
});

test("damaged files are errors with a code, and the module goes on", () => {
  const below = numbers();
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
      if (!file(bad)) continue;
      const damaged = damage(file(bad), round, below);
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

test("a key says which of the rows at one time it stepped to, and where that is drawn", () => {
  const { recording } = open("fold-duo");
  const timeline = new core.Timeline(recording, WIDTH);
  assert.equal(recording.chosen(), undefined);
  assert.equal(recording.press("ArrowRight", true), 1);
  const { lane, row } = JSON.parse(recording.chosen());
  assert.equal(JSON.parse(recording.row(lane, row)).tNs, recording.tNs);
  const [x0, x1, y, height] = timeline.placeOf(recording, lane, row);
  const shown = JSON.parse(timeline.lanes(recording)).find((l) => l.name === lane);
  assert.ok(x0 >= 0 && x1 >= x0 && x1 <= WIDTH && y >= shown.y && y + height <= shown.y + shown.height + 0.01);
  assert.equal(timeline.placeOf(recording, "state", 0), undefined);
  recording.seek(0);
  assert.equal(recording.chosen(), undefined);
  const { deviceId, subPlatform, screen } = JSON.parse(recording.info());
  assert.ok(typeof deviceId === "string" && subPlatform !== undefined && screen.scale > 0);
});

/** `video.webm` with `gap` bytes of nothing before its first Cluster, which aren't in memory: `{length, subarray}`. */
function withGap(file, gap) {
  const [HEADER, SEGMENT, CLUSTER, CUES, SEEKHEAD, VOID] = [0x1a45dfa3, 0x18538067, 0x1f43b675, 0x1c53bb6b, 0x114d9b74, 0xec];
  // [id, where its data starts, where it ends]
  const elements = function* (from, to) {
    for (let at = from; at < to; ) {
      const idLength = Math.clz32(file[at]) - 23;
      const id = file.subarray(at, at + idLength).reduce((n, b) => n * 256 + b, 0);
      at += idLength;
      const length = Math.clz32(file[at]) - 23;
      const size = file.subarray(at + 1, at + length).reduce((n, b) => n * 256 + b, file[at] & ((1 << (8 - length)) - 1));
      at += length;
      const end = size >= 2 ** (7 * length) - 1 ? to : at + size;
      yield [id, at, end];
      at = end;
    }
  };
  const long = (n) => Array.from({ length: 8 }, (_, i) => Math.floor(n / 256 ** (7 - i)) % 256);
  const head = (id, size) => {
    const bytes = long(id);
    return Buffer.from([...bytes.slice(bytes.findIndex((b) => b)), 1, ...long(size).slice(1)]);
  };
  const element = (id, data) => Buffer.concat([head(id, data.length), data]);
  const top = [...elements(0, file.length)];
  const [, , headerEnd] = top.find(([id]) => id === HEADER);
  const [, start, end] = top.find(([id]) => id === SEGMENT);
  const parts = [...elements(start, end)];
  const whole = ([id, from, to]) => element(id, file.subarray(from, to));
  const before = parts.filter(([id]) => ![CLUSTER, CUES, SEEKHEAD, VOID].includes(id)).map(whole);
  // The Cues say where in the Segment a Cluster is, and the SeekHead where the Cues are: all of it moves.
  const clusters = parts.filter(([id]) => id === CLUSTER);
  const seekHead = (at) => element(SEEKHEAD, element(0x4dbb, Buffer.concat([element(0x53ab, Buffer.from(long(CUES).slice(4))), element(0x53ac, Buffer.from(long(at)))])));
  let at = seekHead(0).length + before.reduce((n, b) => n + b.length, 0);
  const voidHead = head(VOID, gap);
  at += voidHead.length;
  const gapAt = at;
  at += gap;
  // A Cue names the byte its Cluster begins at, a little before its data.
  const places = [];
  const media = clusters.map((c) => {
    places.push([c[1] - start, at]);
    at += whole(c).length;
    return whole(c);
  });
  const cue = (position) => places.find(([data]) => data > position)[1];
  const copy = (id, from, to) => {
    if (id === 0xf1) return element(id, Buffer.from(long(cue(file.subarray(from, to).reduce((n, b) => n * 256 + b, 0)))));
    if (id !== CUES && id !== 0xbb && id !== 0xb7) return element(id, file.subarray(from, to));
    return element(id, Buffer.concat([...elements(from, to)].map((e) => copy(...e))));
  };
  const cues = copy(...parts.find(([id]) => id === CUES));
  const first = Buffer.concat([file.subarray(0, headerEnd), head(SEGMENT, at + cues.length), seekHead(at), ...before, voidHead]);
  const last = Buffer.concat([...media, cues]);
  assert.equal(first.length, headerEnd + head(SEGMENT, 0).length + gapAt);
  const length = first.length + gap + last.length;
  const subarray = (from, to = length) => {
    const out = new Uint8Array(Math.max(0, Math.min(to, length) - from));
    out.set(first.subarray(from, Math.min(to, first.length)));
    const tail = first.length + gap;
    const skip = Math.max(0, tail - from);
    if (skip < out.length) out.set(last.subarray(Math.max(0, from - tail)).subarray(0, out.length - skip), skip);
    return out;
  };
  return { length, subarray };
}

test("a video's frames are found past 4 GiB", () => {
  const { file, recording } = open("webm");
  const gap = 5 * 2 ** 30 + 7;
  const large = withGap(file("video.webm"), gap);
  const files = (name) => (name === "video.webm" ? large : file(name));
  const video = openVideo(core, recording, files, "webm");
  const plain = openVideo(core, recording, file, "webm");
  const [far, near] = [[...frames(video, files)], [...frames(plain, file)]];
  assert.equal(far.length, golden.webm.video.webm[0]);
  far.forEach(([, , tNs, keyframe, offset, length], i) => {
    assert.ok(offset > gap);
    assert.deepEqual([tNs, keyframe, length], [near[i][2], near[i][3], near[i][5]]);
    assert.deepEqual(large.subarray(offset, offset + length), file("video.webm").slice(near[i][4], near[i][4] + length));
  });
  // Nor does a place past it come round to the start of a track.
  recording.update(file("manifest.json"));
  assert.throws(() => recording.feed(0, 2 ** 32, new Uint8Array(1)), { name: "RecordingError", code: "format" });
});

test("recordings that are too large together are refused, and the module goes on", () => {
  const manifest = JSON.parse(Buffer.from(folder(path.join(corpus, "webm"))("manifest.json")));
  const logs = ["a", "b"].map((name) => ({ source: "logcat", file: `logs/${name}.jsonl` }));
  const bytes = Buffer.from(JSON.stringify({ ...manifest, tracks: { logs } }));
  const piece = new Uint8Array(50 << 20).fill(32);
  const all = [];
  let refused;
  for (let n = 0; n < 6 && !refused; n += 1) {
    const recording = new core.Recording(bytes);
    all.push(recording);
    try {
      for (const file of [0, 1]) for (let i = 0; i < 5; i += 1) recording.feed(file, i * piece.length, piece);
      recording.finish();
      recording.update(bytes);
      recording.finish();
    } catch (e) {
      refused = e;
    }
  }
  assert.deepEqual([refused?.name, refused?.code, all.length], ["RecordingError", "limit", 3], refused?.message);
  // Two of 500 MiB and part of a third: well below the 4 GiB there are, also while an update moves them.
  assert.ok(memory.buffer.byteLength < 2 ** 31, `${memory.buffer.byteLength}`);
  all.forEach((r) => r.free());
  assert.deepEqual(report("webm"), golden.webm);
});

test("opening and closing players doesn't take more and more memory", () => {
  const sizes = Array.from({ length: 20 }, () => {
    names.forEach((name) => report(name));
    return memory.buffer.byteLength;
  });
  assert.equal(sizes.at(-1), sizes[2], sizes.join());
});
