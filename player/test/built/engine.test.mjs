// The engine with the real core module and the committed recordings, in a page that is made up. Run after a build.
import assert from "node:assert/strict";
import test from "node:test";
import { codecs, core, encoded, files, manifest, player, pointer, queries, sleep, until } from "../page.mjs";
import { frames, openVideo } from "../recording.mjs";

const theme = {
  dark: false, background: "bg", foreground: "fg", muted: "m", mutedForeground: "mf", border: "b", primary: "p", destructive: "bad",
  charts: ["c1", "c2", "c3", "c4", "c5"], fontFamily: "x",
};
const missing = () => new Response(null, { status: 404 });
/** When a recording's frames are, read here without the player. */
function frameTimes(name) {
  const own = files(name);
  const recording = new core.Recording(own["manifest.json"]);
  return Array.from(frames(openVideo(core, recording, (file) => own[file]), (file) => own[file]), ([, , tNs]) => tNs);
}
const glass = (p, name) => p.stage.children.find((c) => c.attributes["aria-label"].includes(name));

test("the clock waits for the picture of a seek made while playing, and says so", async (t) => {
  let slow = false;
  const { p } = await player(t, "fold-duo-segments", { answer: async (file) => void (slow && file.endsWith(".m4s") && (await sleep(900))) });
  p.play();
  await until(() => p.getState().tNs > 0);
  slow = true;
  let told = 0;
  p.subscribe(() => (told += p.getState().buffering ? 1 : 0));
  let tNs = 0;
  p.onTick((tick) => (tNs = tick.tNs));
  const sought = p.seek(2.5e9);
  await sleep(700);
  assert.ok(tNs < 2.6e9, `${tNs}`);
  assert.ok(told > 0);
  const { frameTNs } = await sought;
  assert.ok(Math.abs(frameTNs - 2.5e9) < 5e7, `${frameTNs}`);
  await until(() => tNs > 2.7e9);
  assert.equal(p.getState().buffering, false);
});

test("playing that runs out of bytes on a host that hangs says so, and goes on by itself once the host answers", async (t) => {
  let hangs = false;
  const { p, events } = await player(t, "fold-duo-segments", {
    answer: (file, _, signal) => (hangs && file.endsWith(".m4s") ? new Promise((_, fail) => signal.addEventListener("abort", () => fail(signal.reason))) : undefined),
  });
  await p.seek(0);
  hangs = true;
  p.play();
  await until(() => p.getState().buffering);
  const { tNs } = p.getState();
  const { shown } = p.stats();
  await sleep(300);
  assert.deepEqual([p.getState().tNs, p.stats().shown, p.getState().playing], [tNs, shown, true]);
  hangs = false;
  await until(() => p.stats().shown > shown + 20);
  assert.equal(p.getState().buffering, false);
  assert.deepEqual(events.filter(([type]) => type === "error"), []);
});

test("after a jump while playing, the screen that is off has its picture of that time", async (t) => {
  const { p } = await player(t, "fold-duo");
  const unfolded = manifest(files("fold-duo")).video.pictures[1].t_ns + 5e8;
  await p.seek(unfolded);
  assert.ok(glass(p, "inner").shown);
  p.play();
  await sleep(100);
  await p.seek(0);
  await until(() => glass(p, "inner").shown === null);
  assert.match(glass(p, "inner").attributes["aria-label"], /off/);
});

test("a still that fails is tried again after the next jump", async (t) => {
  const { p } = await player(t, "fold-duo");
  const [, unfolded] = manifest(files("fold-duo")).video.pictures;
  codecs.breaks = () => codecs.decoders.filter((d) => d.state === "configured").length > 1;
  t.after(() => (codecs.breaks = () => false));
  await p.seek(unfolded.t_ns + 5e8);
  await sleep(100);
  assert.equal(glass(p, "outer").shown, null);
  codecs.breaks = () => false;
  await p.seek(unfolded.t_ns + 6e8);
  await until(() => glass(p, "outer").shown);
});

test("every seek made while the segments give way to a WebM is answered, and nothing is told", async (t) => {
  const own = files("both-video-forms");
  const whole = own["manifest.json"];
  const { file, ...video } = manifest(own).video;
  own["manifest.json"] = encoded({ ...manifest(own), video: { ...video, state: "segments", codec: "h264" } });
  let replaced = false;
  const answer = async (path) => {
    if (!replaced) return undefined;
    if (path === "manifest.json") await sleep(200);
    return path.startsWith("video/") ? missing() : undefined;
  };
  const { p, events } = await player(t, "both-video-forms", { own, answer });
  [replaced, own["manifest.json"]] = [true, whole];
  assert.equal(file, "video.webm");
  const first = p.seek(2.4e9);
  await sleep(60);
  const second = await p.seek(2.5e9);
  await first;
  assert.ok(second.frameTNs > 2.4e9);
  assert.deepEqual([events, p.getState().error, p.getState().tNs], [["ready"], null, 2.5e9]);
});

test("playing goes on after a drag, unless something else is asked for before its picture is there", async (t) => {
  for (const then of ["nothing", "pause", "drag"]) {
    let slow = false;
    const { p } = await player(t, "fold-duo-segments", { answer: async (file) => void (slow && file.endsWith(".m4s") && (await sleep(300))) });
    p.play();
    await until(() => p.getState().playing);
    slow = true;
    pointer(p, "pointerdown", 300);
    pointer(p, "pointermove", 400);
    pointer(p, "pointerup", 560);
    await sleep(50);
    if (then === "pause") p.pause();
    if (then === "drag") {
      pointer(p, "pointerdown", 100);
      pointer(p, "pointermove", 110);
    }
    if (then === "nothing") await until(() => p.getState().playing);
    else {
      await sleep(700);
      assert.equal(p.getState().playing, false, then);
    }
    if (then === "drag") {
      pointer(p, "pointerup", 120);
      await until(() => p.getState().playing);
    }
  }
});

test("a pointer that the browser takes away leaves the playhead where it was, and another finger isn't the one that drags", async (t) => {
  const { p } = await player(t, "fold-duo");
  await p.seek(3e9);
  pointer(p, "pointerdown", 500);
  await until(() => p.getState().tNs > 4e9);
  pointer(p, "pointercancel", 0, { y: 0 });
  await until(() => p.getState().tNs === 3e9);
  pointer(p, "pointerdown", 300);
  pointer(p, "pointermove", 310);
  pointer(p, "pointerdown", 20, { id: 2 });
  pointer(p, "pointermove", 20, { id: 2 });
  pointer(p, "pointerup", 20, { id: 2 });
  await sleep(50);
  assert.ok(p.getState().tNs > 3e9);
  pointer(p, "pointerup", 330);
  await until(() => p.getState().tNs > 3.4e9);
});

test("a video's error goes with the next picture, however it came", async (t) => {
  let bad = false;
  const { p, events } = await player(t, "segments", { answer: (file) => (bad && file.endsWith("1.m4s") ? missing() : undefined) });
  bad = true;
  await assert.rejects(p.seek(2.5e9), { code: "missing" });
  await until(() => p.getState().error?.code === "missing");
  bad = false;
  await p.seek(2.5e9);
  assert.deepEqual([p.getState().error, events], [null, ["ready", "missing"]]);
});

test("a decoder that was taken away while paused is no error", async (t) => {
  const { p, events } = await player(t, "fold-duo");
  await p.seek(1e9);
  codecs.reclaim();
  p.play();
  await until(() => p.getState().tNs > 1.3e9);
  assert.deepEqual([p.getState().playing, events], [true, ["ready"]]);
});

test("what is asked for before the recording is there is done once it is", async (t) => {
  const { p } = await player(t, "webm", { wait: false });
  p.selectRange({ t0: 1e9, t1: 2e9 });
  p.zoomTimeline(5e8, 2e9);
  p.hideLanes(["logs"]);
  p.setRate(2);
  await until(() => p.getState().status === "ready");
  const { range, span, lanes, rate } = p.getState();
  assert.deepEqual([range, span, rate], [{ t0: 1e9, t1: 2e9, loop: false }, { t0: 5e8, t1: 2e9, whole: false }, 2]);
  assert.equal(lanes.find((l) => l.name === "logs").place, null);
});

test("the state says what the video shows, how the lanes lie and what the metrics' colors are", async (t) => {
  const { p } = await player(t, "fold-duo", { theme });
  const { lanes, video, ruler, laneGap, metrics, durationNs } = p.getState();
  assert.deepEqual([lanes[0].name, lanes[0].count, lanes[0].place.y], ["video", video.length, ruler]);
  assert.equal(lanes[1].place.y, ruler + lanes[0].place.height + laneGap);
  assert.deepEqual(video.map((v) => v.display), ["outer", "inner", "outer"]);
  assert.deepEqual([video[0].t1, video[1].t1, video[2].t1], [video[1].t0, video[2].t0, durationNs]);
  assert.deepEqual(metrics.map((m) => m.color), ["c1", "c2", "c3", "c4"]);
  p.setTheme({ ...theme, charts: ["d"] });
  assert.deepEqual(new Set(p.getState().metrics.map((m) => m.color)), new Set(["d"]));
});

test("a client's lane has the color it chose, if that is one", async (t) => {
  const client = (name, color) => ({ name, label: name, file: `client/${name}.jsonl`, count: 0, ...(color === undefined ? {} : { color }) });
  const own = files("webm");
  const m = manifest(own);
  m.tracks.client = [client("agent", "#3366ff"), client("odd", "red;background:url(//h.test)"), client("plain")];
  own["manifest.json"] = encoded(m);
  const { p } = await player(t, "webm", { own });
  const lanes = p.getState().lanes.filter((l) => l.name.startsWith("client:"));
  assert.deepEqual(lanes.map((l) => [l.name, l.color]), [["client:agent", "#3366ff"], ["client:odd", null], ["client:plain", null]]);
  assert.ok(p.getState().lanes.filter((l) => !l.name.startsWith("client:")).every((l) => l.color === null));
  assert.equal(p.getState().error, null);
});

test("choosing a row hands the page the row itself: a client's with its fields and no secret, and the others' too", async (t) => {
  const { p } = await player(t, "webm");
  const given = [];
  p.on("select", (e) => given.push(e));
  const choose = async (track, row) => {
    const before = given.length;
    p.select({ track, row });
    await until(() => given.length > before);
    return given.at(-1);
  };
  const run = await choose("client:agent", 1);
  assert.deepEqual([run.track, run.row, run.count, run.tNs, run.endNs, run.kind, run.client.title, run.client.ok], ["client:agent", 1, 8, 1.5e8, 2.05e9, "span", "Save the settings", false]);
  assert.match(run.summary, /^Save the settings · failed/);
  assert.deepEqual(p.getState().selected, run);
  await until(() => p.getState().tNs === 1.5e8);
  const all = [];
  for (let row = 0; row < run.count; row++) all.push(await choose("client:agent", row));
  const text = JSON.stringify(all);
  assert.ok(text.includes("[redacted]") && !text.includes("not-marked"), text);
  const log = await choose("logs", 0);
  assert.deepEqual([log.track, log.client, typeof log.json.msg], ["logs", null, "string"]);
  assert.equal((await choose("input", 0)).kind, "tap");
  p.select(null);
  assert.equal(given.at(-1), null);
});

test("when rows were read the page hears it, and a client's new rows and lane are there with a live recording", async (t) => {
  const real = globalThis.setTimeout;
  t.mock.method(globalThis, "setTimeout", (f, ms, ...a) => real(f, ms >= 9000 ? 400 : ms, ...a));
  const own = files("segments");
  const whole = manifest(own);
  const line = (row) => new TextEncoder().encode(`${row.map((r) => JSON.stringify(r)).join("\n")}\n`);
  const track = (name, color) => ({ name, label: name.toUpperCase(), file: `client/${name}.jsonl`, count: 0, color });
  const told = (...client) => encoded({ ...whole, state: "recording", tracks: { ...whole.tracks, client } });
  const first = [{ t: 1e8, kind: "call", id: "1", open: true, title: "tap" }];
  own["manifest.json"] = told(track("agent", "#3366ff"));
  own["client/agent.jsonl"] = line(first);
  let held;
  const { p } = await player(t, "segments", { own, answer: async (file) => void (file === "device_state.jsonl" && held && (await held)) });
  p.hideLanes(["client:later"]);
  p.select({ track: "client:agent", row: 0 });
  await until(() => p.getState().selected);
  assert.deepEqual([p.getState().selected.endNs, p.getState().selected.client.open], [p.getState().durationNs, true]);
  let ticks = 0;
  p.onTick(() => ticks++);
  await sleep(50);
  const before = ticks;
  const events = [];
  p.on("select", (e) => events.push(e));
  // A row that is before the chosen one by the client's own time, and its end.
  own["client/agent.jsonl"] = line([...first, { t: 2e8, at: 5e7, kind: "point", title: "earlier" }, { t: 3e8, kind: "end", id: "1", ok: true }]);
  own["client/steps.jsonl"] = own["client/later.jsonl"] = line([{ t: 2e8, kind: "span", d: 1e8, title: "step" }]);
  own["manifest.json"] = told(track("agent", "#3366ff"), track("steps", "#22aa66"), track("later"));
  await until(() => p.getState().lanes.some((l) => l.name === "client:steps" && l.count === 1 && l.place));
  await until(() => ticks > before);
  const { selected, lanes } = p.getState();
  assert.deepEqual([selected.row, selected.count, selected.endNs, selected.client.ok, selected.client.open], [1, 2, 3e8, true, undefined]);
  assert.deepEqual([events, lanes.find((l) => l.name === "client:later").place], [[selected], null], "its number is another");
});

/** A recording that is still being made and is read again every 300 ms, with client tracks `a` and `b` and one log. */
async function growing(t, rows) {
  const real = globalThis.setTimeout;
  t.mock.method(globalThis, "setTimeout", (f, ms, ...a) => real(f, ms >= 9000 ? 300 : ms, ...a));
  const own = files("segments");
  const whole = manifest(own);
  const all = { a: [], b: [], log: [], ...rows };
  const write = (now, tracks = ["a", "b"]) => {
    Object.assign(all, now);
    const line = (list) => new TextEncoder().encode(list.map((r) => `${JSON.stringify(r)}\n`).join(""));
    for (const name of ["a", "b"]) own[`client/${name}.jsonl`] = line(all[name]);
    own["logs/log.jsonl"] = line(all.log);
    const client = tracks.map((name) => ({ name, label: name, file: `client/${name}.jsonl`, count: 0 }));
    const logs = [{ source: "log", file: "logs/log.jsonl", count: 0 }];
    own["manifest.json"] = encoded({ ...whole, state: "recording", tracks: { ...whole.tracks, client, logs } });
  };
  write({});
  const { p, events } = await player(t, "segments", { own });
  const told = [];
  p.on("select", (e) => told.push(e && e.row));
  const choose = async (track, row) => {
    p.select({ track, row });
    await until(() => p.getState().selected?.row === row);
    told.length = 0;
  };
  /** The next reading, whose rows are as many as `count`. */
  const reads = (track, count) => until(() => (p.getState().lanes.find((l) => l.name === track)?.count ?? null) === count);
  return { p, events, told, write, choose, reads };
}

test("the chosen row stays the same one among others of its time when rows come before it", async (t) => {
  const log = (at, msg) => ({ t: at, lvl: "I", tag: "x", msg });
  const call = (n) => ({ t: 5e8, kind: "call", title: "tap", open: true, args: { data: n } });
  const [logs, calls] = [["one", "two", "three"].map((msg) => log(5e8, msg)), [1, 2, 3].map(call)];
  const { p, told, write, choose, reads } = await growing(t, { log: logs, a: calls });
  await choose("logs", 2);
  // The file only grows, and the rows are by their time.
  write({ log: [...logs, log(1e8, "early")] });
  await reads("logs", 4);
  assert.deepEqual([p.getState().selected.row, p.getState().selected.json.msg, told], [3, "three", [3]]);
  await choose("client:a", 1);
  write({ a: [...calls, { t: 6e8, at: 1e8, kind: "point", title: "early" }] });
  await reads("client:a", 4);
  assert.deepEqual([p.getState().selected.row, p.getState().selected.client.args, told], [2, { data: 2 }, [2]]);
});

test("a chosen row that is gone, or whose lane is, isn't chosen any more, and the player goes on", async (t) => {
  const point = (n) => ({ t: n * 1e8, kind: "point", title: `r${n}` });
  const { p, events, told, write, choose, reads } = await growing(t, { a: [1, 2, 3].map(point), b: [point(1)] });
  await choose("client:a", 1);
  write({ a: [1, 3, 4, 5].map(point) });
  await reads("client:a", 4);
  assert.deepEqual([p.getState().selected, told], [null, [null]]);
  await choose("client:a", 0);
  write({}, ["b"]);
  await reads("client:a", null);
  assert.deepEqual([p.getState().selected, told], [null, [null]]);
  p.play();
  await until(() => p.getState().playing && p.getState().tNs > 2e8);
  assert.deepEqual([p.getState().status, events], ["ready", ["ready"]]);
});

test("among thousands of one time the chosen row is found at once where it was, and looked for only so long", async (t) => {
  const many = (word) => Array.from({ length: 5000 }, (_, n) => ({ t: 5e8, kind: "point", title: `${word} ${n}` }));
  const { p, told, write, choose, reads } = await growing(t, { a: many("old") });
  await choose("client:a", 5);
  const read = t.mock.method(core.Recording.prototype, "row");
  const next = { t: 9e8, kind: "point", title: "more" };
  write({ a: [...many("old"), next] });
  await reads("client:a", 5001);
  assert.deepEqual([p.getState().selected.row, p.getState().selected.count, told], [5, 5001, []]);
  assert.ok(read.mock.callCount() < 10, `${read.mock.callCount()}`);
  write({ a: many("new") });
  await reads("client:a", 5000);
  assert.deepEqual([p.getState().selected, told], [null, [null]]);
  assert.ok(read.mock.callCount() < 1100, `${read.mock.callCount()}`);
});

test("only a number that a row has chooses one", async (t) => {
  const { p } = await player(t, "webm");
  for (const row of [NaN, 0.5, -1, 2 ** 32, Infinity, 1e9, "0", undefined]) {
    p.select({ track: "client:agent", row });
    await sleep(20);
    assert.equal(p.getState().selected, null, `${row}`);
  }
  p.select({ track: "client:agent", row: 0 });
  await until(() => p.getState().selected?.row === 0);
});

test("a page can loop, zoom about the playhead and ask for the row at a time", async (t) => {
  const { p } = await player(t, "webm");
  const { durationNs } = p.getState();
  p.setLoop(true);
  p.setLoop(true);
  assert.deepEqual(p.getState().range, { t0: 0, t1: durationNs, loop: true });
  p.setLoop(false);
  assert.equal(p.getState().range.loop, false);
  await p.seek(1e9);
  p.zoomBy(4);
  const { t0, t1 } = p.getState().span;
  assert.ok(t0 <= 1e9 && t1 >= 1e9 && Math.abs(t1 - t0 - durationNs / 4) < 2, `${t0} ${t1}`);
  const row = p.rowAt("logs", durationNs);
  assert.equal(row, p.getState().lanes.find((l) => l.name === "logs").count - 1);
  assert.deepEqual([p.rowAt("client:none", 1e9), p.rowAt("video", 1e9)], [null, null]);
});

test("a step lands on the start of the frame beside the one shown, one after another adds up, and the ends hold", async (t) => {
  const { p } = await player(t, "webm");
  const times = frameTimes("webm");
  const from = 20;
  await p.seek(times[from] + 5e6);
  for (const by of [1, 1, 1, -1, -1, -1, -1, -1]) {
    const before = times.indexOf(times.findLast((at) => at <= p.getState().tNs));
    await p.step(by);
    assert.equal(p.getState().tNs, times[before + by]);
  }
  assert.equal(p.getState().tNs, times[from - 2]);
  await Promise.all([p.step(-1), p.step(-1), p.step(-1), p.step(1)]);
  assert.equal(p.getState().tNs, times[from - 4], "none waited for the one before it");
  void p.step(1);
  await p.seek(times[50]);
  await sleep(50);
  assert.equal(p.getState().tNs, times[50], "a seek is the last word");
  for (const [end, by] of [[0, -1], [times.length - 1, 1]]) {
    await p.seek(times[end]);
    await p.step(by);
    assert.equal(p.getState().tNs, times[end]);
  }
});

test("a step goes on from the playhead, not from a picture that a jump, a drag or playing has left", async (t) => {
  let slow = false;
  const { p } = await player(t, "fold-duo-segments", { answer: async (file) => void (slow && file.endsWith(".m4s") && (await sleep(400))) });
  const near = (tNs, what) => assert.ok(Math.abs(p.getState().tNs - tNs) < 7e7, `${what}: ${p.getState().tNs}, not near ${tNs}`);
  await p.seek(1e9);
  slow = true;
  void p.seek(5e9);
  await sleep(50);
  await p.step(1);
  near(5e9, "after a seek");
  slow = false;
  await p.seek(1e9);
  slow = true;
  void p.step(1);
  pointer(p, "pointerdown", 250);
  pointer(p, "pointermove", 255);
  pointer(p, "pointerup", 255);
  await until(() => p.getState().tNs > 2e9);
  const dragged = p.getState().tNs;
  await p.step(1);
  near(dragged, "after a drag");
  slow = false;
  await p.seek(1e9);
  const step = p.step(-1);
  p.key(Object.assign(new Event("keydown", { cancelable: true }), { key: " " }));
  await step;
  await until(() => p.getState().tNs > 1.4e9);
  assert.equal(p.getState().playing, true, "the key had the last word");
});

test("a video whose manifest doesn't say what it shows has one part, and no screen is guessed", async (t) => {
  const plain = await player(t, "webm");
  const { video, lanes, durationNs } = plain.p.getState();
  const { width, height } = manifest(files("webm")).video;
  assert.deepEqual([video, lanes[0].count], [[{ t0: 0, t1: durationNs, display: null, width, height }], 1]);
  const own = files("fold-duo");
  const m = manifest(own);
  delete m.video.pictures[1].display;
  own["manifest.json"] = encoded(m);
  const { p } = await player(t, "fold-duo", { own });
  assert.deepEqual(p.getState().video.map((v) => v.display), ["outer", null, "outer"]);
});

test("a running recording that is looped is looped to its new end, and a range of it stays", async (t) => {
  // The wait before a live recording is read again.
  const real = globalThis.setTimeout;
  t.mock.method(globalThis, "setTimeout", (f, ms, ...a) => real(f, ms >= 9000 ? 100 : ms, ...a));
  for (const range of [null, { t0: 0, t1: 1e9 }]) {
    const own = files("segments");
    const whole = manifest(own);
    const list = own["video/index.jsonl"];
    own["manifest.json"] = encoded({ ...whole, state: "recording", span: { ...whole.span, t1_ns: 1e9 } });
    own["video/index.jsonl"] = list.slice(0, list.indexOf(10) + 1);
    const { p } = await player(t, "segments", { own });
    const { durationNs } = p.getState();
    if (range) p.selectRange({ t0: 0, t1: range.t1 / 2 });
    p.setLoop(true);
    own["video/index.jsonl"] = list;
    await until(() => p.getState().durationNs > durationNs);
    assert.deepEqual(p.getState().range, { t0: 0, t1: range ? range.t1 / 2 : p.getState().durationNs, loop: true });
    p.dispose();
  }
});

test("once the state says how long a running recording is now, a seek to there has its frame", async (t) => {
  // The wait before a live recording is read again.
  const real = globalThis.setTimeout;
  t.mock.method(globalThis, "setTimeout", (f, ms, ...a) => real(f, ms >= 9000 ? 100 : ms, ...a));
  const own = files("segments");
  const whole = own["manifest.json"];
  const list = own["video/index.jsonl"];
  own["manifest.json"] = encoded({ ...manifest(own), state: "recording", span: { t0_ns: 0, t1_ns: 0 } });
  own["video/index.jsonl"] = list.slice(0, list.indexOf(10) + 1);
  let done = false;
  // The rows are there long before the video's list.
  const { p } = await player(t, "segments", { own, answer: async (file) => void (done && file === "video/index.jsonl" && (await sleep(300))) });
  assert.equal(p.getState().live, true);
  Object.assign(own, { "manifest.json": whole, "video/index.jsonl": list });
  done = true;
  const sought = await new Promise((found) => {
    const off = p.subscribe(() => {
      if (p.getState().live) return;
      off();
      found(p.seek(p.getState().durationNs));
    });
  });
  assert.equal(sought.frameTNs, frameTimes("segments").at(-1));
});

test("a lane that isn't drawn can be among those to hide", async (t) => {
  const { p } = await player(t, "webm");
  const drawn = () => p.getState().lanes.filter((l) => l.place).map((l) => l.name);
  const all = drawn();
  p.hideLanes(["state", "logs", "client:x", "nothing"]);
  assert.deepEqual(drawn(), all.filter((n) => n !== "logs"));
  p.hideLanes([]);
  assert.deepEqual([drawn(), p.getState().error], [all, null]);
});

test("the arrow keys select the row nearest to the playhead, and go on from it", async (t) => {
  const { p } = await player(t, "webm");
  await p.seek(1e9);
  const press = (key, on) => {
    const e = Object.assign(new Event("keydown", { cancelable: true }), { key });
    Object.defineProperty(e, "target", { value: on });
    return p.key(e);
  };
  assert.equal(press("ArrowDown", p.stage), false, "the page scrolls");
  assert.equal(press("ArrowDown", p.timeline), true);
  await until(() => p.getState().selected);
  const { track, row, tNs } = p.getState().selected;
  assert.ok(Math.abs(tNs - 1e9) < 3e8, `${track} ${tNs}`);
  press(row === 0 ? "ArrowDown" : "ArrowUp", p.timeline);
  await until(() => p.getState().selected.row === (row === 0 ? 1 : row - 1));
});

test("past a lane's last row the arrow keys go on in the next lane that is drawn and has rows, down to the last and back", async (t) => {
  const { p } = await player(t, "webm");
  p.hideLanes(["logs"]);
  await until(() => !p.getState().lanes.find((l) => l.name === "logs").place);
  const lanes = p.getState().lanes.filter((l) => l.place && l.count > 0 && l.name !== "video").sort((a, b) => a.place.y - b.place.y);
  assert.ok(lanes.length > 3);
  const walk = async (key) => {
    const visited = [];
    for (let n = 0; n < 3000; n++) {
      const { selected } = p.getState();
      if (visited.at(-1) !== selected.track) visited.push(selected.track);
      p.key(Object.assign(new Event("keydown", { cancelable: true }), { key }));
      await sleep(0);
      const now = p.getState().selected;
      if (now.track === selected.track && now.row === selected.row) return visited;
      // Another lane's row is the nearest to the one that was left.
      if (now.track !== selected.track) assert.ok(selected.row === (key === "ArrowDown" ? selected.count - 1 : 0));
    }
    throw new Error("it never ends");
  };
  p.select({ track: lanes[0].name, row: 0 });
  await until(() => p.getState().selected);
  assert.deepEqual(await walk("ArrowDown"), lanes.map((l) => l.name));
  assert.deepEqual(await walk("ArrowUp"), lanes.map((l) => l.name).reverse());
});

test("a player may be closed by whoever follows it, at every change", async (t) => {
  const unhandled = [];
  const heard = (e) => unhandled.push(e);
  process.on("unhandledRejection", heard);
  t.after(() => process.off("unhandledRejection", heard));
  globalThis.reportError = heard;
  for (let n = 1; n < 40; n++) {
    const { p } = await player(t, n % 2 ? "webm" : "fold-duo-segments", { wait: false });
    let changes = 0;
    p.subscribe(() => ++changes === n && p.dispose());
    p.play();
    void p.seek(1e9);
    await sleep(n < 12 ? 60 : 400);
    p.dispose();
  }
  assert.deepEqual([unhandled, codecs.openFrames, codecs.openDecoders], [[], 0, 0]);
});

test("the timeline is painted anew for another display's pixels", async (t) => {
  const from = queries.length;
  const { p } = await player(t, "webm");
  t.after(() => (globalThis.devicePixelRatio = 1));
  await until(() => p.timeline.children[0].width === 600);
  globalThis.devicePixelRatio = 2;
  queries.slice(from).find((q) => q.media.startsWith("(resolution: 1dppx")).dispatchEvent(new Event("change"));
  await until(() => p.timeline.children[0].width === 1200);
});

test("a screen has a name before it has a picture", async (t) => {
  const { p } = await player(t, "fold-duo", { answer: (file) => (file === "video.webm" ? missing() : undefined) });
  assert.deepEqual(p.stage.children.map((c) => c.attributes["aria-label"]), ["The outer screen: no picture yet", "The inner screen: no picture yet"]);
});
