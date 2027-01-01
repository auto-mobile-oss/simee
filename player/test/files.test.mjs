import assert from "node:assert/strict";
import test from "node:test";
import { memorySource } from "./fakes.mjs";
import { source } from "./source.mjs";

const { addressOf, Files, folderSource, signedSource } = await source("files");
const BLOCK = 64 << 10;
const bytes = (n, seed = 1) => Uint8Array.from({ length: n }, (_, i) => (i * 31 + seed + (i >> 8)) & 255);
const open = (files, o, f) => {
  const s = memorySource(files, o);
  return { log: s.log, source: s, files: new Files(s, { retry: [1, 1], ...f }) };
};
/** Not `deepEqual`: it takes minutes to say how two large arrays differ. */
const equal = (a, b) => assert.ok(Buffer.compare(a, b) === 0, `${a.length} bytes instead of ${b.length}, or others`);
const refuses = (p, code) => assert.rejects(p, (e) => e.code === code || assert.fail(`${e.code}: ${e.message}`));

test("a range is read in blocks, once, and cut at the file's end", async () => {
  const v = bytes(3 * BLOCK + 10);
  const { files, log } = open({ "video.webm": v });
  const read = (a, b) => files.read("video.webm", a, b).then((r) => (assert.equal(r.total, v.length), r.bytes));
  equal(await read(5, 20), v.slice(5, 20));
  equal(await read(10, BLOCK + 1), v.slice(10, BLOCK + 1));
  equal(await read(BLOCK - 1, 1e9), v.slice(BLOCK - 1));
  equal(await read(v.length + 5, v.length + 9), new Uint8Array());
  assert.deepEqual(log, [[0, 1], [1, 2], [2, 4]].map(([a, b]) => `video.webm ${a * BLOCK}-${b * BLOCK}`));
});

test("two readers of the same bytes make one request", async () => {
  const v = bytes(BLOCK);
  const { files, log } = open({ a: v });
  const [x, y] = await Promise.all([files.read("a", 0, 100), files.read("a", 50, 200)]);
  equal(x.bytes, v.slice(0, 100));
  equal(y.bytes, v.slice(50, 200));
  assert.equal(log.length, 1);
});

test("a host without ranges is asked once", async () => {
  const v = bytes(2 * BLOCK);
  const { files, log } = open({ a: v }, { ranges: false });
  equal((await files.read("a", 10, 20)).bytes, v.slice(10, 20));
  equal((await files.read("a", BLOCK, BLOCK + 9)).bytes, v.slice(BLOCK, BLOCK + 9));
  assert.equal(log.length, 1);
});

test("what is kept has a limit, and a read larger than it works", async () => {
  const v = bytes(4 * BLOCK);
  const { files, log } = open({ a: v }, {}, { keep: 2 * BLOCK });
  equal((await files.read("a", 0, v.length)).bytes, v);
  await files.read("a", 3 * BLOCK, v.length);
  assert.equal(log.length, 1);
  await files.read("a", 0, 1);
  assert.equal(log.length, 2, "the oldest block was let go");
});

test("a passing failure is asked again, and a lasting one says what it is", async () => {
  const v = bytes(10);
  let fail = 2;
  const flaky = open({ a: v }, { answer: () => (fail-- > 0 ? new Response(null, { status: 503 }) : undefined) });
  equal((await flaky.files.read("a", 0, null)).bytes, v);
  assert.equal(flaky.log.length, 3);
  const down = open({}, { answer: () => Promise.reject(new TypeError("Failed to fetch")) });
  await refuses(down.files.read("a", 0, 5), "fetch");
  assert.equal(down.log.length, 3);
  const none = open({});
  await refuses(none.files.read("a", 0, null), "missing");
  assert.equal(none.log.length, 1);
  await refuses(open({}, { answer: () => new Response(null, { status: 403 }) }).files.read("a", 0, null), "fetch");
  await refuses(open({}, { answer: () => new Response(v, { status: 206 }) }).files.read("a", 0, 5), "fetch");
});

test("a file that is another one now is `changed`, until `forget`", async () => {
  const { files, source: s } = open({ a: bytes(3 * BLOCK) });
  await files.read("a", 0, 5);
  s.files.a = bytes(3 * BLOCK, 9);
  await refuses(files.read("a", BLOCK, BLOCK + 5), "changed");
  s.files.a = bytes(2 * BLOCK, 1);
  await refuses(files.read("a", BLOCK, BLOCK + 5), "changed");
  files.forget();
  equal((await files.read("a", 0, 5)).bytes, s.files.a.slice(0, 5));
});

test("a request for which nothing comes is made again until something does, and one whose bytes trickle in isn't", async () => {
  const v = bytes(BLOCK);
  let hangs = 3;
  const hung = open({ a: v, b: v }, { answer: (_, range, signal) => hangs-- > 0 && new Promise((done) => (hangs === 1 ? 0 : signal.addEventListener("abort", done))) }, { silent: 20 });
  equal((await hung.files.read("a", 0, 5)).bytes, v.slice(0, 5));
  assert.equal(hung.log.length, 4, "also when the source doesn't heed the signal");
  // The headers come, and then nothing.
  let first = true;
  const cut = open({ a: v }, { answer: () => first && (first = false, new Response(new ReadableStream({}))) }, { silent: 20 });
  equal((await cut.files.read("a", 0, null)).bytes, v);
  assert.equal(cut.log.length, 2);
  const trickle = open({}, {
    answer: () => new Response(new ReadableStream({
      async start(c) {
        for (let i = 0; i < 10; i++) {
          await new Promise((done) => setTimeout(done, 40));
          c.enqueue(v.slice(i * 10, i * 10 + 10));
        }
        c.close();
      },
    })),
  }, { silent: 200 });
  equal((await trickle.files.read("a", 0, null)).bytes, v.slice(0, 100));
  assert.equal(trickle.log.length, 1);
});

for (const [seconds, asks] of [[30, 5], [100, 7]]) {
  test(`an answer that takes ${seconds} s to begin is waited for, and the next one is asked for once`, async (t) => {
    let now = 0;
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const clock = t.mock.method(performance, "now", () => now);
    const v = bytes(3 * BLOCK);
    // As a page's own source that gives its answer when it has all of it, and stops when it is told to.
    const { files, log } = open({ a: v, b: v }, {
      answer: (_, range, signal) => new Promise((done, fail) => {
        const timer = setTimeout(done, seconds * 1000);
        signal.addEventListener("abort", () => (clearTimeout(timer), fail(signal.reason)));
      }),
    });
    const read = async (...range) => {
      let got;
      const from = now;
      void files.read(...range).then((r) => (got = r));
      for (; !got && now < from + 1e6; now += 500) {
        t.mock.timers.tick(500);
        for (let i = 0; i < 20; i++) await new Promise((done) => setImmediate(done));
      }
      return got.bytes;
    };
    equal(await read("a", 0, 5), v.slice(0, 5));
    assert.equal(log.length, asks);
    equal(await read("b", 0, null), v);
    assert.equal(log.length, asks + 1, "it is known to be slow now");
    clock.mock.restore();
  });
}

test("a reader that meets a request which is silent for long makes its own", async () => {
  const v = bytes(3 * BLOCK);
  let asked = 0;
  // The first two never answer.
  const { files } = open({ a: v, b: v }, { answer: (_, range, signal) => asked++ % 2 === 0 && new Promise((_, fail) => signal.addEventListener("abort", () => fail(signal.reason))) }, { silent: 5000 });
  for (const range of [["a", 0, 5], ["b", 0, null]]) {
    const first = new AbortController();
    const given = assert.rejects(files.read(...range, first.signal));
    await new Promise((done) => setTimeout(done, 10));
    const before = asked;
    // It is given up six seconds later, and asked for at once again.
    const real = performance.now;
    performance.now = () => real.call(performance) + 6000;
    first.abort();
    await given;
    const { bytes: got } = await files.read(...range).finally(() => (performance.now = real));
    equal(got, v.slice(range[1], range[2] ?? undefined));
    assert.equal(asked, before + 1);
  }
});

test("a read that is given up stops its request unless another waits for it", async () => {
  let aborted = 0;
  const hang = (path, range, signal) => new Promise((_, fail) => signal.addEventListener("abort", () => (aborted++, fail(signal.reason))));
  const { files } = open({}, { answer: hang });
  const [a, b] = [new AbortController(), new AbortController()];
  const first = assert.rejects(files.read("a", 0, 5, a.signal));
  const second = assert.rejects(files.read("a", 0, 5, b.signal));
  a.abort();
  await first;
  await new Promise((done) => setTimeout(done, 150));
  assert.equal(aborted, 0);
  b.abort();
  await second;
  await new Promise((done) => setTimeout(done, 150));
  assert.equal(aborted, 1);
  const third = assert.rejects(files.read("a", 0, 5));
  files.dispose();
  await third;
  assert.equal(aborted, 2);
});

test("a track comes in pieces, goes on where the connection was cut, and reads on from what there is", async () => {
  const v = bytes(1000);
  const cutAt = (n) => {
    let sent = false;
    return new ReadableStream({
      pull(c) {
        if (sent) return c.error(new TypeError("network"));
        sent = true;
        c.enqueue(v.slice(0, n));
      },
    });
  };
  const got = new Uint8Array(1000);
  const starts = [];
  const take = (at, b) => (starts.push(at), got.set(b, at));
  const cut = open({ t: v }, { answer: (p, r, s, n) => (n === 1 ? new Response(cutAt(300), { headers: { ETag: `"1000-${v[0]}"` } }) : undefined) });
  assert.equal(await cut.files.stream("t", 0, take), true);
  equal(got, v);
  assert.deepEqual(starts.slice(0, 2), [0, 300]);

  const more = open({ t: v });
  starts.length = 0;
  await more.files.stream("t", 900, take);
  assert.deepEqual(starts, [900]);
  assert.equal(await more.files.stream("t", 1000, () => assert.fail("nothing new")), true);
  assert.equal(await more.files.stream("none", 0, take), false);

  // A host without ranges sends all of it again: the core module takes a file from 0.
  const whole = open({ t: v }, { ranges: false });
  starts.length = 0;
  await whole.files.stream("t", 900, take);
  assert.equal(starts[0], 0);
  // What `take` refuses is no reason to ask again.
  const refused = open({ t: v });
  await assert.rejects(refused.files.stream("t", 0, () => { throw new RangeError("no"); }), RangeError);
  assert.equal(refused.log.length, 1);
});

test("a path that leads out of the recording is never asked for", async () => {
  const { files, log } = open({});
  for (const p of ["../secret", "a/../../b", "/etc/passwd", "", "a//b", "a\\b", "./a"]) await refuses(files.read(p, 0, null), "format");
  await refuses(files.stream("../x", 0, () => {}), "format");
  assert.equal(log.length, 0);
});

test("an address keeps its folder, its query and odd names", async () => {
  assert.equal(addressOf("https://h.test/runs/1/", "video/a b#?.m4s"), "https://h.test/runs/1/video/a%20b%23%3F.m4s");
  assert.equal(addressOf("https://h.test/runs/1?k=v", "manifest.json"), "https://h.test/runs/1/manifest.json?k=v");
  const asked = [];
  const s = folderSource("https://h.test/r/", async (...a) => (asked.push(a), new Response("x")));
  await s.read("manifest.json", null, new AbortController().signal);
  await s.read("v", { start: 3, end: 9 }, new AbortController().signal);
  assert.deepEqual(asked.map(([u, o]) => [u, o.cache, o.headers]), [
    ["https://h.test/r/manifest.json", "no-cache", {}],
    ["https://h.test/r/v", "default", { Range: "bytes=3-8" }],
  ]);
});

test("a signed address is signed again once after a 403", async () => {
  let n = 0;
  const signed = [];
  const run = (ok) => signedSource(async (p) => (signed.push(p), `https://h.test/${p}?s=${++n}`), async (u) => new Response(null, { status: ok(u) ? 200 : 403 }));
  const { signal } = new AbortController();
  const s = run((u) => u.endsWith("s=2"));
  assert.equal((await s.read("a", null, signal)).status, 200);
  assert.equal((await s.read("a", null, signal)).status, 200);
  assert.equal(signed.length, 2, "the good one is used again");
  assert.equal((await run(() => false).read("a", null, signal)).status, 403);
  assert.equal(signed.length, 4);
});

test("a track from a host that sends less than was asked for is read to its end", async () => {
  const v = bytes(1000);
  let most = 300;
  const short = (_, range) => {
    if (!range) return undefined;
    const end = Math.min(range.start + most, v.length);
    return new Response(v.slice(range.start, end), { status: 206, headers: { ETag: "x", "Content-Range": `bytes ${range.start}-${Math.max(range.start, end - 1)}/${v.length}` } });
  };
  const { files, log } = open({ "a.jsonl": v }, { answer: short });
  const got = [];
  assert.equal(await files.stream("a.jsonl", 100, (start, b) => got.push([start, b.length])), true);
  assert.deepEqual([got, log.length], [[[100, 300], [400, 300], [700, 300]], 3]);
  most = 0;
  await refuses(files.stream("a.jsonl", 100, () => {}), "fetch");
  const other = open({ "a.jsonl": v }, { answer: () => new Response(v.slice(0, 10), { status: 206 }) });
  await refuses(other.files.stream("a.jsonl", 100, () => {}), "fetch");
});

test("a track from a host that doesn't know its size is read until the host says that there is no more", async () => {
  const v = bytes(700);
  const unsized = (_, range) => {
    if (range.start >= v.length) return new Response(null, { status: 416 });
    const end = Math.min(range.start + 300, v.length);
    return new Response(v.slice(range.start, end), { status: 206, headers: { ETag: "x", "Content-Range": `bytes ${range.start}-${end - 1}/*` } });
  };
  const { files } = open({ "a.jsonl": v }, { answer: unsized });
  const got = [];
  assert.equal(await files.stream("a.jsonl", 100, (start, b) => got.push([start, b.length])), true);
  assert.deepEqual(got, [[100, 300], [400, 300]]);
});

test("the manifest and the lists are asked for anew, from a signed address too", async () => {
  const caches = [];
  const ask = async (_, { cache }) => (caches.push(cache), new Response("x"));
  for (const source of [signedSource(async (p) => `https://h.test/${p}?sig=1`, ask), folderSource("https://h.test/r", ask)]) {
    for (const file of ["manifest.json", "video/index.jsonl", "video.webm"]) await source.read(file, null, new AbortController().signal);
  }
  assert.deepEqual(caches, ["no-cache", "no-cache", "default", "no-cache", "no-cache", "default"]);
});
