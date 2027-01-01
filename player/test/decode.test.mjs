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
  constructor(frames = 100, time = (n) => Math.round(n * FRAME_NS)) {
    this.frames = frames;
    this.time = time;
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
    return Float64Array.of(chunk, n % 20, this.time(n), n % 10 === 0 ? 1 : 0, n, 1, 0);
  }
  frameAt(t) {
    let n = 0;
    while (n + 1 < this.frames && this.time(n + 1) <= t) n++;
    return this.#at(n);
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
  const [seen, errors, reads, jumps, rests] = [[], [], [], [], []];
  const files = {
    read: async (file, start, end, signal) => {
      reads.push(file);
      await read?.(file, signal);
      return { bytes: Uint8Array.of(start), total: 100 };
    },
  };
  const video = await Video.open({
    files, index, picture: () => null, onError: (e) => errors.push(e),
    onRest: () => rests.push(video.seeking),
    onFrame: (s, sought) => {
      assert.equal(s.frame.closed, false);
      seen.push(Math.round(s.tNs / FRAME_NS));
      jumps.push(sought);
    },
  });
  t.after(() => video.dispose());
  return { video, codecs, seen, errors, reads, index, jumps, rests };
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

test("a seek says when it is over, also when the frame on screen is the one", async (t) => {
  const { video, seen, rests } = await open(t);
  const first = video.seek(at(37));
  assert.equal(video.seeking, true);
  await first;
  await settle();
  await video.seek(at(37) + 5e6);
  await settle();
  assert.deepEqual([seen, rests], [[37], [false, false]]);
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
  const clock = t.mock.method(performance, "now", () => now);
  await video.seek(0);
  release?.(-1, now);
  video.play();
  await settle();
  let [tNs, most, held] = [0, 0, false];
  for (let i = 0; i < frames; i++) {
    const passed = ms + gap(i);
    now += passed / 2;
    release?.(i, now);
    await settle(3);
    now += passed / 2;
    if (!held) tNs += passed * 1e6 * rate;
    held = video.tick(tNs, { rate, now, gap: gap(i) > 0 }) === "buffering";
    await settle(3);
    most = Math.max(most, codecs.openFrames);
  }
  video.pause();
  // Here: mocks on top of each other aren't undone by the test's end.
  clock.mock.restore();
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

/** A decoder that takes `each` ms for a frame: for as many at a time as it is given, or for one after the other. */
function slow(codecs, each, inTurn = false) {
  const under = [];
  let free = 0;
  const release = (_, now) => {
    codecs.auto = false;
    for (const give of codecs.waiting.splice(0)) under.push([(free = (inTurn ? Math.max(free, now) : now) + each), give]);
    while (under[0]?.[0] <= now) under.shift()[1]();
  };
  return Object.assign(release, { under });
}

for (const [rate, each, limit] of [[1, 200, 14], [2, 100, 14], [4, 50, 18]]) {
  test(`a decoder that takes ${each} ms for each frame is fed further ahead at ${rate}x, up to a limit`, async (t) => {
    /** What it shows after the first second, in which it turns out to be slow. */
    const run = async (o, release) => {
      let [late, shown] = [0, 0];
      const most = await play(o, t, {
        frames: 300, rate,
        release: (i, now) => {
          release?.(i, now);
          if (i === 60) [late, shown] = [o.video.late, o.video.shown];
        },
      });
      return { late: o.video.late - late, shown: o.video.shown - shown, most };
    };
    const quick = await run(await open(t, { index: new Index(1000) }));
    const o = await open(t, { index: new Index(1000) });
    const all = await run(o, slow(o.codecs, each));
    assert.ok(all.late <= 5, `${all.late} late`);
    assert.ok(all.shown >= 0.95 * quick.shown, `${all.shown} shown, and ${quick.shown} by a quick one`);
    assert.ok(all.most <= limit, `${all.most} open`);
  });
}

test("a decoder that was slow and is quick again has no more frames open than any other after a while", async (t) => {
  const o = await open(t, { index: new Index(1000) });
  const release = slow(o.codecs, 200);
  let after = 0;
  const most = await play(o, t, {
    frames: 900,
    release: (i, now) => {
      release(i, i > 200 ? Infinity : now);
      o.codecs.auto = i > 200;
      if (i > 700) after = Math.max(after, o.codecs.openFrames);
    },
  });
  assert.ok(most > 8 && most <= 14, `${most} open`);
  assert.ok(after <= 8, `${after} open in the end`);
});

test("a decoder that takes one frame after the other and is too slow isn't given a longer queue", async (t) => {
  const o = await open(t, { index: new Index(1000) });
  const release = slow(o.codecs, 50, true);
  let queue = 0;
  await play(o, t, {
    frames: 400,
    release: (i, now) => {
      release(i, now);
      if (i > 150) queue = Math.max(queue, release.under.length);
    },
  });
  assert.ok(queue <= 7, `${queue} fed`);
});

test("bytes that hang while playing hold the clock, and the next seek plays on elsewhere", async (t) => {
  let hangs = true;
  const { video, seen, errors } = await open(t, {
    read: (file, signal) => hangs && file === "c1" && new Promise((_, fail) => signal?.addEventListener("abort", () => fail(new Error("gone")))),
  });
  await video.seek(0);
  video.play();
  await settle();
  const tick = (n) => video.tick(at(n), { rate: 1, now: 0, gap: false });
  assert.equal(tick(22), "buffering");
  await video.seek(at(45));
  await settle();
  assert.deepEqual([tick(46), seen], ["ok", [0, 45, 46]]);
  // Paused and played again, once the host answers.
  await video.seek(at(19));
  await settle();
  assert.equal(tick(20), "buffering");
  hangs = false;
  video.pause();
  video.play();
  await settle();
  assert.deepEqual([tick(20), errors], ["ok", []]);
});

test("closing while bytes hang leaves nothing", async (t) => {
  const { video, codecs, errors } = await open(t, { read: (file, signal) => file === "c1" && new Promise((_, fail) => signal?.addEventListener("abort", () => fail(new Error("gone")))) });
  await video.seek(0);
  video.play();
  video.tick(at(19), { rate: 1, now: 0, gap: false });
  await settle();
  video.dispose();
  await settle();
  assert.deepEqual([codecs.openFrames, codecs.openDecoders, errors], [0, 0, []]);
});

test("the clock is held while bytes are on their way", async (t) => {
  let let2;
  const second = new Promise((done) => (let2 = done));
  const { video, errors } = await open(t, { read: (file) => file === "c1" && second });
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

test("a clock that ran past what is known, behind a slow decoder, goes on once that decoder gives its frames", async (t) => {
  const { video, codecs, seen, errors } = await open(t, { index: new Index(200) });
  await video.seek(0);
  codecs.auto = false;
  video.play();
  video.tick(0, { rate: 1, now: 0, gap: false });
  await settle();
  assert.equal(video.tick(at(150), { rate: 1, now: 5000, gap: false }), "buffering");
  codecs.auto = true;
  codecs.release();
  let ticked;
  for (let i = 0; i < 20 && ticked !== "ok"; i++) {
    await settle();
    ticked = video.tick(at(150), { rate: 1, now: 5016 + 16 * i, gap: false });
  }
  assert.deepEqual([ticked, seen.at(-1), errors], ["ok", 150, []]);
});

test("the clock is held while a seek, or a loop, waits for its picture", async (t) => {
  let arrive;
  const arrived = new Promise((done) => (arrive = done));
  const { video, seen, jumps } = await open(t, { read: (file) => file === "c2" && arrived });
  await video.seek(0);
  video.play();
  await settle();
  const tick = (n) => video.tick(at(n), { rate: 1, now: 0, gap: false });
  assert.equal(tick(1), "ok");
  const sought = video.seek(at(45));
  assert.equal(tick(45), "buffering");
  await settle(20);
  assert.equal(tick(45), "buffering");
  arrive();
  await sought;
  await settle();
  assert.equal(tick(45), "ok");
  assert.equal(tick(2), "buffering", "the clock went back");
  await settle(20);
  assert.equal(tick(2), "ok");
  assert.deepEqual([seen, jumps], [[0, 1, 45, 2], [true, false, true, true]]);
});

test("a decoder that was taken away while idle is made again, once for each time", async (t) => {
  const { video, codecs, errors, seen } = await open(t);
  await video.seek(at(12));
  const run = async (from, to) => {
    for (let n = from; n <= to; n++) {
      await settle(6);
      video.tick(at(n), { rate: 1, now: 0, gap: false });
    }
  };
  codecs.reclaim();
  video.play();
  await run(13, 20);
  codecs.reclaim();
  await run(21, 40);
  assert.deepEqual([errors, seen.at(-1)], [[], 40]);
});

test("a decoder that keeps many frames to itself plays all the same", async (t) => {
  const { video, codecs, seen } = await open(t);
  codecs.keeps = 8;
  await video.seek(0);
  video.play();
  const end = performance.now() + 5000;
  for (let n = 1; n < 60 && performance.now() < end; ) {
    await turn();
    if (video.tick(at(n), { rate: 1, now: 0, gap: false }) === "ok") n++;
  }
  assert.equal(seen.at(-1), 59);
  assert.ok(codecs.openFrames <= 8, `${codecs.openFrames}`);
});

test("a decoder that was slow once isn't fed further ahead for it", async (t) => {
  const { video, codecs, seen } = await open(t);
  await video.seek(0);
  codecs.auto = false;
  video.play();
  await new Promise((done) => setTimeout(done, 400));
  codecs.auto = true;
  codecs.release();
  for (let n = 1; n < 30; n++) {
    await settle(6);
    video.tick(at(n), { rate: 1, now: 0, gap: false });
    if (n > 8) assert.ok(codecs.openFrames <= 8, `${codecs.openFrames} at ${n}`);
  }
  assert.equal(seen.at(-1), 29);
});

test("the frame beside another is found at its own time where the times are uneven", async (t) => {
  // A second without a change of the picture, then two frames 1 ms apart, and so on.
  const time = (n) => Math.floor(n / 2) * 1e9 + (n % 2) * 1e6 + 7;
  const { video } = await open(t, { index: new Index(60, time) });
  const walk = async (from, by) => {
    const all = [];
    for (let at = from; at !== null; at = await video.beside(at, by)) all.push(at);
    return all;
  };
  const all = Array.from({ length: 60 }, (_, n) => time(n));
  assert.deepEqual(await walk(all[0], 1), all);
  assert.deepEqual(await walk(all[59], -1), all.toReversed());
  assert.deepEqual([await video.beside(5e8, 1), await video.beside(5e8, -1)], [time(2), time(0)], "from between two");
  assert.equal(await video.beside(0, -1), null, "before the first");
});

test("a slow drag shows a picture now and then, and not only where it ends", async (t) => {
  // Each chunk takes longer than the pointer takes to the next one.
  const have = new Set(["list"]);
  const read = (file, signal) => !have.has(file) && new Promise((done, fail) => {
    const timer = setTimeout(() => done(have.add(file)), 300);
    signal?.addEventListener("abort", () => (clearTimeout(timer), fail(new Error("gone"))));
  });
  const { video, seen } = await open(t, { index: new Index(1000), read });
  let last;
  for (let n = 0; n < 40; n++) {
    last = video.seek(at(n * 25));
    await new Promise((done) => setTimeout(done, 50));
  }
  assert.ok(seen.length >= 1, "while it moves");
  assert.equal((await last).shown.tNs, at(975));
});

test("a seek whose bytes never come holds no newer one, whose own bytes are there or not", async (t) => {
  const hang = (file, signal) => (file === "c3" || file === "c4") && new Promise((_, fail) => signal?.addEventListener("abort", () => fail(new Error("gone"))));
  const { video, seen } = await open(t, { read: hang });
  await video.seek(0);
  const lost = video.seek(at(70));
  await new Promise((done) => setTimeout(done, 1000));
  const before = performance.now();
  const near = await video.seek(at(3));
  assert.ok(performance.now() - before < 200, "it is in memory");
  assert.deepEqual([near.shown.tNs, (await lost).superseded, seen], [at(3), true, [0, 3]]);
  // Two that hang, and then one that doesn't.
  void video.seek(at(70));
  await new Promise((done) => setTimeout(done, 800));
  void video.seek(at(90));
  await new Promise((done) => setTimeout(done, 100));
  assert.equal((await video.seek(at(5))).shown.tNs, at(5));
});

test("a decoder that is silent for a while isn't fed ever more meanwhile, and what it gives at once is held up to a limit", async (t) => {
  const { video, codecs, seen, errors } = await open(t);
  await video.seek(0);
  codecs.auto = false;
  video.play();
  const silent = async (ms) => {
    // As the engine does, once a frame: each of these ends a wait of the decoder's.
    for (const end = performance.now() + ms; performance.now() < end; await new Promise((done) => setTimeout(done, 16))) {
      video.tick(at(0), { rate: 1, now: 0, gap: false });
    }
  };
  await silent(180);
  assert.ok(codecs.waiting.length <= 7, `${codecs.waiting.length} fed`);
  await silent(700);
  assert.ok(codecs.waiting.length >= 10, `${codecs.waiting.length} fed: it may keep that many`);
  codecs.auto = true;
  codecs.release();
  await settle();
  assert.ok(codecs.openFrames <= 9, `${codecs.openFrames} open`);
  for (let n = 1; n < 50; n++) {
    await settle(10);
    assert.equal(video.tick(at(n), { rate: 1, now: 0, gap: false }), "ok", `frame ${n}`);
    assert.ok(codecs.openFrames <= 9, `${codecs.openFrames} open at ${n}`);
  }
  assert.deepEqual([seen, errors], [Array.from({ length: 50 }, (_, n) => n), []]);
  // And a seek to a frame that was let go.
  codecs.auto = false;
  await silent(900);
  codecs.auto = true;
  codecs.release();
  assert.equal((await video.seek(at(62))).shown.tNs, at(62));
});

test("a frame that is larger than its file says is a limit", async (t) => {
  const { video, codecs } = await open(t);
  codecs.codedWidth = 9000;
  await assert.rejects(video.seek(0), { code: "limit" });
  await assert.rejects(video.still(0), { code: "limit" });
  assert.equal(codecs.openFrames, 0);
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

for (const [what, to, go] of [
  ["a loop back to the start", 0, (video) => video.tick(0, { rate: 1, now: 0, gap: false })],
  ["a seek", 12, (video) => video.seek(at(12)).catch(() => {})],
]) {
  test(`${what} gets its picture while the flush at the end is still under way`, async (t) => {
    const { video, codecs, seen, errors } = await open(t, { index: new Index(25) });
    await video.seek(0);
    await video.seek(at(22));
    Object.assign(codecs, { auto: false, flushing: [] });
    video.play();
    await settle(20);
    assert.equal(codecs.flushing.length, 1, "the last frames are fed, and the decoder is told that no more come");
    go(video);
    await settle(20);
    // A slow page hears of the flush only now, with the new frames fed.
    codecs.flushing.shift()();
    await settle();
    codecs.release();
    await settle();
    assert.deepEqual([seen, errors], [[0, 22, to], []]);
  });
}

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
