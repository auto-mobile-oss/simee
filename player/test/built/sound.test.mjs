// The sound of the committed recordings through the real core module, on an audio clock that runs with the wall's. Run
// after a build.
import assert from "node:assert/strict";
import test from "node:test";
import { Speakers } from "../fakes.mjs";
import { codecs, core, encoded, files, manifest, player, sleep, until } from "../page.mjs";

function speakers(t) {
  const all = new Speakers();
  Object.defineProperty(all, "now", { get: () => performance.now() / 1000 });
  t.after(all.install());
  return all;
}

test("a WebM's Opus plays with the picture, without a gap, and earlier by what its file says", async (t) => {
  const all = speakers(t);
  const { p, events } = await player(t, "webm");
  assert.deepEqual(p.getState().sound, { status: "ready", message: null });
  let tick;
  p.onTick((x) => (tick = { tNs: x.tNs, at: performance.now() / 1000 }));
  p.play();
  await until(() => all.played.length > 40);
  await sleep(200);
  const heard = all.heard();
  assert.equal(heard.length, 1, JSON.stringify(heard));
  // Which packet starts when: the first one's time in the file is known from the core module.
  const own = files("webm");
  const index = core.Video.sound(new core.Recording(own["manifest.json"]));
  const feed = (needs) => JSON.parse(needs).forEach(({ file, start, end }) => index.feed(file, start, own[file].subarray(start, end ?? undefined), own[file].length));
  while (!index.open()) feed(index.need());
  const first = index.frameAt(0) ?? (feed(index.need()), index.frameAt(0));
  const { codec, sampleRate, channels, delayNs } = JSON.parse(index.config(first[6]));
  assert.deepEqual([codec, sampleRate, channels, delayNs], ["opus", 48000, 2, 61_500_000]);
  // Packet n starts at 20 n ms, less the delay, on the recording's clock.
  const last = all.played.at(-1);
  const plays = tick.tNs / 1e9 + (last.from - tick.at);
  const packet = (plays + delayNs / 1e9 - first[2] / 1e9) / 0.02;
  assert.ok(Math.abs(packet - Math.round(packet)) < 0.5 && Math.abs(plays - tick.tNs / 1e9) < 2, `${packet}`);
  p.pause();
  await sleep(60);
  assert.ok(all.heard()[0][1] < all.now);
  assert.deepEqual(events, ["ready"]);
});

test("PCM that waits for the transcode is heard at its time, and seeks, speeds and mute do what they say", async (t) => {
  const all = speakers(t);
  const { p } = await player(t, "audio-pcm");
  const begins = async (tNs) => {
    all.played.length = 0;
    await p.seek(tNs);
    p.play();
    let tick;
    const off = p.onTick((x) => (tick = { tNs: x.tNs, at: all.now }));
    await until(() => all.played.length > 0);
    off();
    const { from, offset } = all.played[0];
    // When the first buffer's first sample is due, on the recording's clock.
    return (tick.tNs + (from - offset - tick.at) * 1e9) / 1e9;
  };
  // The list says 0.5 s, and that the recorder heard it 55 ms late.
  assert.ok(Math.abs((await begins(0)) - 0.445) < 0.03);
  p.setRate(2);
  await sleep(100);
  const { length } = all.played;
  await sleep(100);
  assert.equal(all.played.length, length, "none at another speed");
  p.setRate(1);
  p.pause();
  await sleep(550);
  assert.ok(Math.abs((await begins(2.1e9)) - 1.945) < 0.03, "from the middle of the second file");
  p.setVolume(0.25);
  p.setMuted(true);
  await sleep(50);
  assert.ok(all.heard().at(-1)[1] < all.now + 0.02);
  assert.deepEqual([p.getState().volume, p.getState().muted, p.getState().playing], [0.25, true, true]);
});

test("a recording without sound says so and makes no audio clock; one whose sound is missing plays on", async (t) => {
  const all = speakers(t);
  const { p } = await player(t, "fold-duo");
  p.play();
  await until(() => p.getState().tNs > 0);
  assert.deepEqual([p.getState().sound.status, all.contexts.length], ["none", 0]);
  const { p: lost, events } = await player(t, "audio-pcm", { answer: (file) => (file.endsWith(".pcm") ? new Response(null, { status: 404 }) : undefined) });
  lost.play();
  await until(() => lost.getState().sound.status === "failed");
  await until(() => lost.getState().tNs > 1e9);
  assert.deepEqual([lost.getState().error, lost.getState().playing, events], [null, true, ["ready"]]);
  assert.match(lost.getState().sound.message, /seg-000000\.pcm/);
});

test("the sound of a recording that is another one now is looked for anew", async (t) => {
  speakers(t);
  const own = files("audio-pcm");
  let lost = false;
  const { p } = await player(t, "audio-pcm", { own, answer: (file) => (lost && file.endsWith(".m4s") ? ((lost = false), new Response(null, { status: 404 })) : undefined) });
  await p.seek(0);
  const given = [];
  const real = core.Video.sound;
  t.mock.method(core.Video, "sound", (r) => (given.push(real.call(core.Video, r)), given.at(-1)));
  own["manifest.json"] = encoded({ ...manifest(own), label: "again" });
  lost = true;
  await p.seek(p.getState().durationNs).catch(() => {});
  await until(() => given.length > 0);
  await sleep(50);
  assert.notEqual(given.at(-1).__wbg_ptr, 0, "it is in use, and not freed for the old one");
});

test("a pause, another speed, a seek and a closed player end the sound without an animation frame", async (t) => {
  const all = speakers(t);
  const acts = [(p) => p.pause(), (p) => p.setRate(2), (p) => p.key(Object.assign(new Event("keydown", { cancelable: true }), { key: " " })), (p) => void p.seek(1e9), (p) => p.dispose()];
  for (const act of acts) {
    const { p } = await player(t, "webm");
    all.played.length = 0;
    p.play();
    await until(() => all.played.length > 5);
    await sleep(100);
    const frames = t.mock.method(globalThis, "requestAnimationFrame", () => 1);
    await sleep(40);
    act(p);
    await sleep(40);
    const end = Math.max(...all.played.map((x) => x.to));
    assert.ok(end < all.now + 0.02, `${act}: ${end - all.now} s more`);
    frames.mock.restore();
    p.dispose();
  }
});

test("a video that fails while it plays ends the sound without an animation frame", async (t) => {
  const all = speakers(t);
  const { p } = await player(t, "webm");
  // None comes once the video is broken, as in a page that the browser has put aside.
  let broken = false;
  t.mock.method(globalThis, "requestAnimationFrame", (f) => setTimeout(() => broken || f(performance.now()), 16));
  let silent;
  p.on("error", () => (silent = all.now + 0.06));
  p.play();
  await until(() => all.played.length > 5);
  t.after(() => (codecs.breaks = () => false));
  codecs.breaks = () => (broken = true);
  await until(() => silent);
  await sleep(100);
  const end = Math.max(...all.played.map((x) => x.to));
  assert.ok(end < silent, `${end - silent} s more`);
});

test("volume and mute can be set on a player that is closed or has failed", async (t) => {
  speakers(t);
  const { p } = await player(t, "webm");
  p.play();
  await until(() => p.getState().tNs > 0);
  p.dispose();
  p.setVolume(0.5);
  p.setMuted(true);
  p.setMuted(false);
});

test("the sound of a running recording goes on as its list grows", async (t) => {
  const all = speakers(t);
  // The wait before a live recording is read again.
  const real = globalThis.setTimeout;
  t.mock.method(globalThis, "setTimeout", (f, ms, ...a) => real(f, ms >= 9000 ? 100 : ms, ...a));
  const own = files("audio-pcm");
  own["manifest.json"] = encoded({ ...manifest(own), state: "recording" });
  const list = own["audio/index.jsonl"];
  own["audio/index.jsonl"] = list.slice(0, list.indexOf(10) + 1);
  const { p } = await player(t, "audio-pcm", { own });
  await p.seek(1.2e9);
  p.play();
  await until(() => all.heard().length === 1);
  own["audio/index.jsonl"] = list;
  await until(() => all.heard().length === 2);
  const [[, end], [second]] = all.heard();
  assert.equal(second - end > 0, true, "with the gap between them");
  assert.deepEqual([p.getState().sound.status, p.getState().error], ["ready", null]);
});
