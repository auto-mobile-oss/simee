// The decoder's rules with a stand-in for WebCodecs, a clock of the test's own, and a video made up here.
import assert from "node:assert/strict";
import test from "node:test";
import { Codecs } from "./fakes.mjs";
import { source } from "./source.mjs";

const { Video } = await source("decode");
const FRAME_NS = 1e9 / 30;
const turn = () => new Promise((done) => setTimeout(done));
const settle = async (n = 8) => {
  for (let i = 0; i < n; i++) await turn();
};

/** 100 frames, a keyframe every 10, in chunks of 20 that each have to be fetched. */
class Index {
  known = new Set();
  #need = [];
  opened = false;
  constructor(frames = 100) {
    this.frames = frames;
  }
  open() {
    this.#need = this.opened ? [] : [{ file: "list", start: 0, end: null }];
    return this.opened;
  }
  need() {
    return JSON.stringify(this.#need);
  }
  needMore() {
    return JSON.stringify([{ file: "list", start: 0, end: null }]);
  }
  feed(file) {
    if (file === "list") this.opened = true;
    else this.known.add(Number(file.slice(1)));
  }
  #at(n) {
    this.#need = [];
    if (n < 0 || n >= this.frames) return undefined;
    const chunk = Math.floor(n / 20);
    if (!this.known.has(chunk)) {
      this.#need = [{ file: `c${chunk}`, start: 0, end: 20 }];
      return undefined;
    }
    return Float64Array.of(chunk, n % 20, Math.round(n * FRAME_NS), n % 10 === 0 ? 1 : 0, n, 1, 0);
  }
  frameAt(t) {
    return this.#at(Math.min(this.frames - 1, Math.floor((t + 1) / FRAME_NS)));
  }
  keyframeOf(c, f) {
    return this.#at(c * 20 + Math.floor(f / 10) * 10);
  }
  next(c, f) {
    return this.#at(c * 20 + f + 1);
  }
  file(c) {
    return `c${c}`;
  }
  config() {
    return JSON.stringify({ codec: this.codec ?? "vp09", width: this.width ?? 100, height: 200 });
  }
  description() {
    return undefined;
  }
}

async function open(t, { index = new Index(), read } = {}) {
  const codecs = new Codecs();
  t.after(codecs.install());
  const [seen, errors, reads] = [[], [], []];
  const files = {
    read: async (file, start, end, signal) => {
      reads.push(file);
      await read?.(file, signal);
      return { bytes: Uint8Array.of(start), total: 100 };
    },
  };
  const video = await Video.open({
    files, index, picture: () => null, onError: (e) => errors.push(e),
    onFrame: (s) => {
      assert.equal(s.frame.closed, false);
      seen.push(Math.round(s.tNs / FRAME_NS));
    },
  });
  t.after(() => video.dispose());
  return { video, codecs, seen, errors, reads, index };
}

const at = (n) => Math.round(n * FRAME_NS);

test("a seek shows the frame of its time, from its keyframe, and closes the rest", async (t) => {
  const { video, codecs, seen } = await open(t);
  const { shown, superseded } = await video.seek(at(37) + 5e6);
  assert.deepEqual([shown.tNs, superseded, seen, video.decoded], [at(37), false, [37], 8]);
  assert.equal(codecs.openFrames, 1);
  await video.seek(at(38));
  assert.equal(video.decoded, 9, "the next frame goes on from there");
  await video.seek(at(33));
  assert.equal(video.decoded, 13, "one before starts from its keyframe");
  assert.equal(codecs.openFrames, 1);
});

test("seeks made while one is at work become one, to the newest", async (t) => {
  const { video, seen } = await open(t);
  const all = await Promise.all([5, 50, 60, 70].map((n) => video.seek(at(n))));
  assert.deepEqual(all.map((s) => [Math.round(s.shown.tNs / FRAME_NS), s.superseded]).slice(1), [[70, true], [70, true], [70, false]]);
  assert.deepEqual(seen.at(-1), 70);
  assert.ok(seen.length <= 2, `${seen}`);
});

test("a seek whose bytes are still on their way is given up for a newer one", async (t) => {
  const slow = (file, signal) => file === "c2" && new Promise((_, fail) => signal?.addEventListener("abort", () => fail(new Error("gone"))));
  const { video, seen, errors } = await open(t, { read: slow });
  const first = video.seek(at(45));
  await settle();
  const second = await video.seek(at(3));
  assert.deepEqual([(await first).superseded, second.superseded, seen, errors], [true, false, [3], []]);
});

/** Plays from the start with an animation frame every `ms`, on a clock that stands still in between. */
async function play({ video, codecs }, t, { frames, ms = 1000 / 60, rate = 1, gap = () => 0, release }) {
  let now = 1000;
  t.mock.method(performance, "now", () => now);
  await video.seek(0);
  video.play();
  await settle();
  let [tNs, most, held] = [0, 0, false];
  for (let i = 0; i < frames; i++) {
    const passed = ms + gap(i);
    now += passed / 2;
    release?.(i);
    await settle(3);
    now += passed / 2;
    if (!held) tNs += passed * 1e6 * rate;
    held = video.tick(tNs, { rate, now, gap: gap(i) > 0 }) === "buffering";
    await settle(3);
    most = Math.max(most, codecs.openFrames);
  }
  video.pause();
  return most;
}

test("playing shows every frame once, in order, with at most 8 open", async (t) => {
  const o = await open(t);
  const most = await play(o, t, { frames: 150 });
  assert.deepEqual(o.seen, Array.from({ length: o.seen.length }, (_, i) => i));
  assert.ok(o.seen.length > 70, `${o.seen.length}`);
  assert.deepEqual([o.video.late, o.video.missed], [0, 0]);
  assert.ok(most <= 8, `${most} open`);
});

test("frames that no animation frame came for are told apart from ones decoded too late", async (t) => {
  const stalls = await open(t);
  // Every tenth animation frame comes 100 ms late, and the decoder is quick.
  await play(stalls, t, { frames: 100, gap: (i) => (i % 10 === 9 ? 100 : 0) });
  assert.ok(stalls.video.missed > 10, `${stalls.video.missed}`);
  assert.equal(stalls.video.late, 0);

  const slow = await open(t);
  // Every animation frame comes, and the decoder gives several frames at once, long after their time.
  await play(slow, t, { frames: 100, release: (i) => (slow.codecs.auto = false, i % 24 === 0 && slow.codecs.release()) });
  assert.ok(slow.video.late > 3, `${slow.video.late}`);
  assert.equal(slow.video.missed, 0);

  const fast = await open(t);
  await play(fast, t, { frames: 40, rate: 4 });
  assert.deepEqual([fast.video.missed, fast.video.late], [0, 0], "at 4x most frames are passed over, which is nobody's fault");
});

test("the clock is held while bytes are on their way", async (t) => {
  let let2;
  const { video, errors } = await open(t, { read: (file) => file === "c1" && new Promise((done) => (let2 = done)) });
  await video.seek(0);
  await settle();
  video.play();
  assert.equal(video.tick(at(25), { rate: 1, now: 0, gap: false }), "buffering");
  await settle();
  let2();
  await settle();
  assert.notEqual(video.tick(at(25), { rate: 1, now: 0, gap: false }), "buffering");
  assert.deepEqual(errors, []);
});

test("playing goes on after the end, a flush and a video that grew", async (t) => {
  const { video, seen, index, codecs } = await open(t, { index: new Index(25) });
  await video.seek(at(23));
  video.play();
  await settle(20);
  video.tick(at(24), { rate: 1, now: 0, gap: false });
  assert.equal(seen.at(-1), 24);
  index.frames = 40;
  await video.grow();
  await settle(20);
  video.tick(at(26), { rate: 1, now: 0, gap: false });
  await settle(20);
  video.tick(at(27), { rate: 1, now: 0, gap: false });
  assert.ok(seen.at(-1) >= 26, `${seen}`);
  assert.ok(codecs.openFrames <= 8);
});

test("a damaged frame is an error, and a seek elsewhere works", async (t) => {
  const { video, codecs, errors, seen } = await open(t);
  codecs.breaks = (chunk) => chunk.data[0] === 34;
  await assert.rejects(video.seek(at(36)), { code: "decode" });
  assert.deepEqual(errors.map((e) => e.code), ["decode"]);
  assert.equal((await video.seek(at(12))).shown.tNs, at(12));
  video.play();
  for (let n = 13; n < 40; n++) {
    video.tick(at(n), { rate: 1, now: 0, gap: false });
    await settle(3);
  }
  assert.equal(errors.length, 2, "and once while playing");
  await video.seek(at(50));
  assert.equal(seen.at(-1), 50);
});

test("a video that can't be decoded, or is too large, says so before a decoder is made", async (t) => {
  for (const [change, code] of [[{ codec: "none" }, "decode"], [{ width: 9000 }, "limit"]]) {
    const { video, codecs } = await open(t, { index: Object.assign(new Index(), change) });
    await assert.rejects(video.seek(0), { code });
    assert.equal(codecs.openDecoders, 0);
  }
});

test("an empty video has no frame, which is no error", async (t) => {
  const { video, errors } = await open(t, { index: new Index(0) });
  assert.deepEqual(await video.seek(5), { shown: null, superseded: false });
  assert.deepEqual(errors, []);
});

test("the frame for the glass that is off comes from a decoder of its own", async (t) => {
  const { video, codecs } = await open(t);
  await video.seek(at(50));
  const still = await video.still(at(18));
  assert.deepEqual([still.tNs, codecs.openDecoders, codecs.openFrames, video.current.tNs], [at(18), 1, 2, at(50)]);
  still.frame.close();
});

test("closing at any moment leaves no frame, no decoder and no one waiting", async (t) => {
  for (let i = 0; i < 40; i++) {
    const { video, codecs, errors } = await open(t);
    const sought = video.seek(at(37));
    const still = video.still(at(18)).then((s) => s?.frame.close(), () => {});
    if (i % 2) video.play();
    for (let k = 0; k < i; k++) await Promise.resolve();
    if (i > 30) await settle(i - 30);
    video.dispose();
    video.dispose();
    // At once, whatever was under way. The still that was given before belongs to the test.
    assert.equal(codecs.openDecoders, 0);
    await sought;
    await still;
    await settle();
    assert.deepEqual([codecs.openFrames, codecs.openDecoders, errors.length], [0, 0, 0], `after ${i}`);
    assert.equal((await video.seek(0)).superseded, true);
  }
});
