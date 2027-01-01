// When the sound is played, with an audio clock and a decoder of the test's own and a recording made up here.
import assert from "node:assert/strict";
import test from "node:test";
import { Speakers } from "./fakes.mjs";
import { source } from "./source.mjs";

globalThis.document ??= Object.assign(new EventTarget(), { hidden: false });
const { Sound } = await source("sound");
const { PlayerError } = await source("errors");
const turn = () => new Promise((done) => setTimeout(done));
const settle = async (n = 12) => {
  for (let i = 0; i < n; i++) await turn();
};

/** Packets of 20 ms, or files of PCM with their time and length in seconds. */
class Index {
  opened = false;
  /** Half a second is missing before this packet. */
  gapAt = Infinity;
  freed = false;
  constructor({ packets = 500, pcm = null, codec = "opus", delayNs = 0 } = {}) {
    Object.assign(this, { packets, pcm, codec: pcm ? "pcm-s16" : codec, delayNs });
  }
  get form() {
    return this.pcm ? "segments" : "webm";
  }
  open() {
    return this.opened;
  }
  need() {
    return this.opened ? "[]" : JSON.stringify([{ file: "list", start: 0, end: null }]);
  }
  needMore() {
    return JSON.stringify([{ file: "list", start: 0, end: null }]);
  }
  feed() {
    this.opened = true;
  }
  #at(n) {
    if (this.pcm) return this.pcm[n] && Float64Array.of(n, 0, this.pcm[n][0] * 1e9, 1, 0, this.pcm[n][1] * 8000 * 4, 0);
    // A file's times are whole milliseconds, and these are a little off.
    const gap = n >= this.gapAt ? 500 : 0;
    return n < this.packets ? Float64Array.of(0, n, (n * 20 + gap + (n % 3 === 1 ? 1 : 0)) * 1e6, 1, n, 1, 0) : undefined;
  }
  frameAt(t) {
    const count = this.pcm?.length ?? this.packets;
    let n = 0;
    while (n + 1 < count && this.#at(n + 1)[2] <= t) n++;
    return this.#at(n);
  }
  next(chunk, index) {
    return this.#at(this.pcm ? chunk + 1 : index + 1);
  }
  file(chunk) {
    return this.pcm ? `seg-${chunk}` : "video.webm";
  }
  config() {
    return JSON.stringify({ codec: this.codec, sampleRate: this.pcm ? 8000 : 48000, channels: 2, delayNs: this.delayNs });
  }
  description() {
    return new Uint8Array(19);
  }
  free() {
    this.freed = true;
  }
}

function open(t, index = new Index(), { muted = false, read = () => {} } = {}) {
  const speakers = new Speakers();
  const undo = speakers.install();
  const [states, said] = [[], []];
  const stopped = [];
  const reads = [];
  const files = {
    async read(file, start, end) {
      reads.push(file);
      await read(file);
      return { bytes: new Uint8Array((end ?? 200_000) - start), total: 1e6 };
    },
  };
  const sound = new Sound({ files, changed: (s) => (states.push(s.status), said.push(s.message)), wake() {}, stopped: (e) => stopped.push(e) }, muted, 1);
  t.after(() => (sound.dispose(), undo()));
  sound.offer(index);
  const all = { sound, speakers, states, said, stopped, reads, index, tNs: 0 };
  /** Plays for `s` seconds in frames of 20 ms, the audio clock `drift` times as fast as the wall's. */
  all.play = async (s, { drift = 1, plays = true } = {}) => {
    for (let n = Math.round(s / 0.02); n > 0; n--) {
      speakers.now += 0.02 * drift;
      if (plays) all.tNs += sound.pace(all.tNs, 20) * 1e6;
      sound.follow(all.tNs, plays);
      await settle(3);
    }
  };
  return all;
}

test("packets follow each other without a gap, from the playhead on, and a pause ends them", async (t) => {
  const { sound, speakers, play, reads } = open(t);
  assert.deepEqual(reads, [], "nothing is fetched until it is played");
  await play(1);
  const [[from, to], ...more] = speakers.heard();
  assert.equal(more.length, 0, JSON.stringify(speakers.heard()));
  assert.ok(from < 0.1, `it began after ${from} s`);
  assert.ok(to > speakers.now + 1 && to < speakers.now + 2, `given until ${to}`);
  assert.ok(speakers.played.every((p) => Math.abs(p.from * 48000 - Math.round(p.from * 48000)) < 1e-3 || p === speakers.played[0]), "on samples of the clock");
  sound.follow(1e9, false);
  await settle();
  assert.ok(speakers.heard().at(-1)[1] < speakers.now + 0.05);
  assert.equal(speakers.decoders[0].state, "closed");
});

test("packets after a gap are heard at their own time, and stereo is decoded without the file's header", async (t) => {
  const index = Object.assign(new Index(), { gapAt: 25 });
  const all = open(t, index);
  await all.play(2);
  const [first, second, ...none] = all.speakers.heard();
  assert.equal(none.length, 0);
  assert.ok(Math.abs(first[1] - 0.5) < 0.03 && Math.abs(second[0] - 1) < 0.03, `${first} ${second}`);
  assert.equal(all.speakers.decoders[0].config.description, undefined);
});

test("sound that was recorded late is played earlier", async (t) => {
  // One file from second 2 to 3, which the recorder heard 0.5 s late.
  const { speakers, play } = open(t, new Index({ pcm: [[2, 1]], delayNs: 5e8 }));
  await play(3);
  const [[from, to]] = speakers.heard();
  // The playhead was at 0 when the clock was at 0.
  assert.ok(Math.abs(from - 1.5) < 0.03 && Math.abs(to - 2.5) < 0.03, `${from} ${to}`);
});

test("what is behind the speakers' latency is heard with its picture", async (t) => {
  const all = open(t, new Index({ pcm: [[2, 1]] }));
  all.speakers.latency = 0.2;
  await all.play(3);
  const [[from]] = all.speakers.heard();
  assert.ok(Math.abs(from + 0.2 - 2) < 0.03, `${from}: it leaves the speakers 0.2 s after that`);
});

test("PCM in several files keeps its gaps, and begins in the middle of a file", async (t) => {
  const all = open(t, new Index({ pcm: [[0, 1], [1, 0.5], [2, 1]] }));
  all.tNs = 0.7e9;
  await all.play(2);
  const [first, second, ...none] = all.speakers.heard();
  assert.equal(none.length, 0);
  // The playhead was at 0.7 s when the clock was at 0.
  assert.ok(first[0] < 0.1 && Math.abs(first[1] - 0.8) < 0.03, `${first}`);
  assert.ok(Math.abs(second[0] - 1.3) < 0.03 && Math.abs(second[1] - 2.3) < 0.03, `${second}`);
  assert.ok(all.speakers.played[0].offset > 0.7);
});

test("the playhead goes with a clock that is faster or slower than the wall's, without a break in the sound", async (t) => {
  for (const drift of [1.002, 0.998]) {
    const all = open(t);
    await all.play(8, { drift });
    assert.equal(all.speakers.heard().length, 1);
    assert.ok(Math.abs(all.tNs / 1e9 - all.speakers.now) < 0.03, `${drift}: ${all.tNs / 1e9} and ${all.speakers.now}`);
  }
});

test("a jump, forward or back, begins anew at the playhead", async (t) => {
  const all = open(t);
  await all.play(1);
  for (const to of [6e9, 1e9]) {
    all.tNs = to;
    // More than it takes for two jumps not to look like a device that stands still.
    await new Promise((done) => setTimeout(done, 550));
    all.speakers.played.length = 0;
    const clock = all.speakers.now;
    await all.play(0.5);
    assert.ok(all.speakers.heard().at(-1)[0] - clock < 0.1);
    assert.equal(all.speakers.heard().length, 1);
  }
});

test("an audio device that stands still doesn't hold the picture, or begin in every frame", async (t) => {
  const all = open(t);
  await all.play(0.5);
  const { tNs, speakers } = all;
  const before = speakers.decoders.length;
  await all.play(2, { drift: 0 });
  assert.ok(all.tNs - tNs > 1.89e9, `${all.tNs - tNs}`);
  assert.ok(speakers.decoders.length - before < 8, `${speakers.decoders.length - before} new runs`);
});

test("what makes it silent: muted, no play, a hidden page", async (t) => {
  const all = open(t, new Index(), { muted: true });
  await all.play(0.3);
  assert.deepEqual([all.speakers.played, all.speakers.contexts.length, all.reads], [[], 0, []]);
  all.sound.muted = false;
  all.sound.arm();
  await all.play(0.3);
  assert.equal(all.speakers.heard().length, 1);
  document.hidden = true;
  t.after(() => (document.hidden = false));
  document.dispatchEvent(new Event("visibilitychange"));
  await settle();
  assert.ok(all.speakers.heard()[0][1] < all.speakers.now + 0.05);
  assert.deepEqual(all.states, ["ready"]);
});

test("a browser that refuses is said, the picture goes on, and the next click brings the sound", async (t) => {
  const all = open(t);
  all.speakers.allowed = false;
  await all.play(0.2);
  assert.deepEqual(all.states, ["ready"], "not at once: some take a moment");
  await new Promise((done) => setTimeout(done, 450));
  await all.play(0.2);
  assert.deepEqual([all.states, all.speakers.played.length], [["ready", "blocked"], 0]);
  assert.ok(all.tNs > 3.9e8);
  all.speakers.allowed = true;
  document.dispatchEvent(new Event("pointerup"));
  await all.play(0.3);
  assert.deepEqual([all.states.at(-1), all.speakers.heard().length], ["ready", 1]);
});

test("a damaged packet is a short gap, and nothing but those is a failure that playing again retries", async (t) => {
  const all = open(t);
  all.speakers.breaks = (c) => c.timestamp === 400_000;
  await all.play(1);
  const heard = all.speakers.heard();
  assert.ok(heard.length <= 2 && heard.at(-1)[1] - heard[0][0] > 1.5, JSON.stringify(heard));
  assert.deepEqual(all.states, ["ready"]);
  all.speakers.breaks = () => true;
  await all.play(0.02, { plays: false });
  await new Promise((done) => setTimeout(done, 550));
  await all.play(0.5);
  assert.equal(all.states.at(-1), "failed");
  const { tNs } = all;
  await all.play(0.2);
  assert.ok(all.tNs - tNs > 1.9e8, "the picture goes on");
  all.speakers.breaks = () => false;
  await all.play(0.02, { plays: false });
  await new Promise((done) => setTimeout(done, 550));
  await all.play(0.3);
  assert.equal(all.states.at(-1), "ready");
});

test("sound that can't be fetched or decoded here says so, and none at all is `none`", async (t) => {
  const lost = open(t, new Index(), { read: () => Promise.reject(new PlayerError("missing", "it isn't there")) });
  await lost.play(0.2);
  assert.equal(lost.states.at(-1), "failed");
  const odd = open(t, new Index({ codec: "none" }));
  await odd.play(0.2);
  assert.equal(odd.states.at(-1), "unsupported", JSON.stringify(odd.said));
  odd.sound.offer(undefined);
  assert.equal(odd.states.at(-1), "none");
  assert.ok(odd.index.freed);
});

test("a recording that grows is heard on from where its sound ended", async (t) => {
  const all = open(t, new Index({ packets: 25 }));
  await all.play(0.7);
  assert.ok(Math.abs(all.speakers.heard().at(-1)[1] - 0.5) < 0.03);
  all.index.packets = 200;
  const same = new Index();
  all.sound.offer(same);
  await settle();
  await all.play(0.3);
  assert.ok(same.freed && all.speakers.heard().at(-1)[1] > 2);
  // The WebM takes the segments' place.
  const other = new Index({ pcm: [[0, 9]] });
  all.sound.offer(other);
  assert.ok(all.index.freed);
  await new Promise((done) => setTimeout(done, 550));
  await all.play(0.2);
  assert.ok(all.reads.at(-1).startsWith("seg"));
});

test("a core module that stopped is told, and closing at any moment leaves nothing", async (t) => {
  const index = new Index();
  index.frameAt = () => {
    throw new WebAssembly.RuntimeError("unreachable");
  };
  const all = open(t, index);
  await all.play(0.2);
  assert.equal(all.stopped.length, 1);
  for (let n = 0; n < 12; n++) {
    const { sound, speakers, play, index: own } = open(t);
    const playing = play(0.2);
    await settle(n);
    sound.dispose();
    sound.dispose();
    await playing.catch(() => {});
    assert.ok(own.freed);
    assert.ok(speakers.decoders.every((d) => d.state === "closed") && speakers.contexts.every((c) => c.state === "closed"), `after ${n}`);
  }
});
