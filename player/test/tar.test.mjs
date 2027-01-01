import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { gzipSync } from "node:zlib";
import { memorySource } from "./fakes.mjs";
import { source } from "./source.mjs";
import { header, tar, untar } from "./tar.mjs";

const { Files } = await source("files");
const { bundleSource, sourceOf } = await source("tar");
const LOOK = 64 << 10;
const fill = (n, seed = 1) => Uint8Array.from({ length: n }, (_, i) => (i * 31 + seed + (i >> 8)) & 255);
const equal = (a, b) => assert.ok(Buffer.compare(a, b) === 0, `${a.length} bytes instead of ${b.length}, or others`);
const refuses = (p, code, says = /./) => assert.rejects(p, (e) => (e.code === code && says.test(e.message)) || assert.fail(`${e.code}: ${e.message}`));
const simees = new Uint8Array(readFileSync(new URL("../../crates/sim-recording/testdata/bundles/fold-duo-segments.tar", import.meta.url)));

/** A bundle on a host in memory, read as the player does; `log` is what the host was asked for. */
function open(bytes, o) {
  const host = memorySource({ tar: bytes }, o);
  const src = bundleSource("https://h.test/x", (_, { headers, signal }) => {
    const [, start, end] = /^bytes=(\d+)-(\d+)$/.exec(headers.Range);
    return host.read("tar", { start: Number(start), end: Number(end) + 1 }, signal);
  }, { retry: [1, 1] });
  return { host, src, log: host.log, files: new Files(src, { retry: [1, 1] }) };
}
const blob = (bytes) => new Files(sourceOf({ src: new Blob([bytes]) }), { retry: [1] });
const whole = async (files, path) => (await files.read(path, 0, null)).bytes;

test("the tests' own tar files are written as simee writes its bundles", () => {
  const files = untar(simees);
  assert.ok(files.length > 10);
  equal(tar(files.map(([name, bytes, mtime]) => [name, bytes, { mtime }])), simees);
});

test("every file of simee's bundle is read from it, by range, from a host without ranges and from a picked file", async () => {
  for (const files of [open(simees).files, open(simees, { ranges: false }).files, blob(simees)]) {
    for (const [name, bytes] of untar(simees)) {
      const path = name.slice(name.indexOf("/") + 1);
      equal(await whole(files, path), bytes);
      const part = await files.read(path, 3, 700);
      equal(part.bytes, bytes.slice(3, 700));
      assert.equal(part.total, bytes.length);
      const pieces = [];
      assert.equal(await files.stream(path, 5, (start, piece) => pieces.push([start, piece])), true);
      assert.equal(pieces[0][0], 5);
      equal(Buffer.concat(pieces.map(([, p]) => p)), bytes.slice(5));
    }
    await refuses(files.read("video.webm", 0, 5), "missing", /not in the bundle/);
    assert.equal(await files.stream("video.webm", 0, () => {}), false);
  }
});

test("the headers are found in small reads, no further than the file asked for, and a host without ranges is asked once", async () => {
  const big = fill(5 << 20);
  const bytes = tar([["r/manifest.json", "{}"], ["r/a", big], ["r/b", big], ["r/c", "see"]]);
  const { files, log } = open(bytes);
  equal(await whole(files, "manifest.json"), Buffer.from("{}"));
  assert.deepEqual(log, [`tar 0-${LOOK}`]);
  equal((await files.read("b", 9, 20)).bytes, big.slice(9, 20));
  assert.equal(log.length, 3, `${log}`);
  equal((await files.read("c", 0, 9)).bytes, Buffer.from("see"));
  const asked = log.map((l) => l.match(/\d+/g).map(Number)).reduce((n, [from, to]) => n + to - from, 0);
  assert.ok(asked <= 5 * LOOK, `${asked} bytes asked for`);
  equal(await whole(files, "a"), big);

  const plain = open(bytes, { ranges: false });
  equal(await whole(plain.files, "b"), big);
  equal(await whole(plain.files, "c"), Buffer.from("see"));
  assert.equal(plain.log.length, 1);
});

test("a large file comes in pieces, and a reader that leaves stops the rest", async () => {
  const big = fill(6 << 20);
  const { files } = open(tar([["r/a", big]]));
  let [got, at] = [0, 0];
  await files.stream("a", 0, (start, bytes) => {
    assert.equal(start, at);
    at += bytes.length;
    got++;
  });
  assert.equal(at, big.length);
  assert.ok(got >= 6, `${got} pieces`);

  const o = open(tar([["r/a", big]]));
  const { signal } = new AbortController();
  await (await o.src.read("a", null, signal)).body.cancel();
  const left = new AbortController();
  const reading = (await o.src.read("a", null, left.signal)).arrayBuffer();
  left.abort();
  await assert.rejects(reading);
  await new Promise((done) => setTimeout(done, 200));
  const asked = o.log.length;
  assert.ok(asked <= 5, `${asked} requests for a file of 6 pieces that nobody waits for`);
  await new Promise((done) => setTimeout(done, 100));
  assert.equal(o.log.length, asked);
});

test("empty files, folders, long names and names that mean something to JavaScript", async () => {
  const long = "d".repeat(90);
  const bytes = tar([
    ["r", "", { type: "5" }], ["r/empty", ""], ["r/t.trace/", "", { type: "5" }], ["r/t.trace/f", "x"], ["r/__proto__", "p"],
    ["n".repeat(100), "long", { prefix: `r/${long}` }], ["r/ä/é", "é"], ["r/old", "0", { type: "\0" }],
  ]);
  const files = blob(bytes);
  assert.deepEqual(await files.read("empty", 0, 10), { bytes: new Uint8Array(), total: 0 });
  assert.equal((await whole(files, "empty")).length, 0);
  for (const [path, is] of [["t.trace/f", "x"], ["__proto__", "p"], [`${long}/${"n".repeat(100)}`, "long"], ["ä/é", "é"], ["old", "0"]]) {
    equal(await whole(files, path), Buffer.from(is));
  }
  for (const none of ["t.trace", "toString", "constructor"]) await refuses(whole(files, none), "missing");
});

test("of two files with one name the first counts, whichever is asked for when", async () => {
  const files = blob(tar([["r/a", "first"], ["r/b", "b"], ["r/a", "second"], ["r/c", "c"]]));
  await whole(files, "c");
  equal(await whole(files, "a"), Buffer.from("first"));
});

test("what isn't a bundle says so, and what lies before the damage is still read", async () => {
  const good = ["r/manifest.json", "{}"];
  const entry = (name, how, content = "") => tar([good, [name, content, how], ["r/z", "z"]]);
  const sized = (field) => entry("r/a", { fields: { 124: field } });
  const cases = {
    "a link": [entry("r/a", { type: "2", fields: { 157: "/etc/passwd" } }), /type 2/],
    "a hard link": [entry("r/a", { type: "1" }), /type 1/],
    "a PAX header": [entry("r/a", { type: "x" }, "18 path=r/else\n"), /type x/],
    "a GNU long name": [entry("././@LongLink", { type: "L" }, "r/else"), /type L/],
    "a path up": [entry("r/../a"), /not a path/],
    "a path up and out": [entry("../a"), /not a path/],
    "an absolute path": [entry("/r/a"), /not a path/],
    "a dot": [entry("r/./a"), /not a path/],
    "another folder": [entry("s/a"), /not a path/],
    "no folder": [entry("r"), /not a path/],
    "no name": [entry(""), /not a path/],
    "a name that isn't UTF-8": [entry("r/a", { fields: { 2: Uint8Array.of(0xff, 0xfe) } }), /UTF-8/],
    "a negative size": [sized("-0000000010\0"), /size/],
    "a size that isn't octal": [sized("00000000089\0"), /size/],
    "a size with more after it": [sized("0000 000001\0"), /size/],
    "no size": [sized(new Uint8Array(12)), /size/],
    "a binary size": [sized(Uint8Array.of(0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1)), /size/],
    "a negative binary size": [sized(new Uint8Array(12).fill(255)), /size/],
    "a size past the end": [sized("77777777777\0"), /cut off/],
    "a folder with a size": [entry("r/a", { type: "5" }, "x"), /size/],
    "a wrong checksum": [entry("r/a", { sum: 7 }), /damaged at byte 1024/],
    "no end": [tar([good], { end: false }), /cut off/],
    "half a header": [tar([good, ["r/a", "a"]]).slice(0, 1300), /cut off/],
    "half a file": [tar([good, ["r/a", fill(5000)]]).slice(0, 3000), /a goes on past the end/],
  };
  for (const [what, [bytes, says]] of Object.entries(cases)) {
    await test(what, async () => {
      for (const files of [blob(bytes), open(bytes).files]) {
        equal(await whole(files, "manifest.json"), Buffer.from("{}"));
        await refuses(whole(files, "z"), "format", says);
        await refuses(files.stream("z", 0, () => {}), "format", says);
        equal(await whole(files, "manifest.json"), Buffer.from("{}"));
      }
    });
  }
  const first = (bytes, says) => refuses(whole(blob(bytes), "manifest.json"), "format", says);
  await first(new Uint8Array(), /cut off/);
  await first(Buffer.from("<!DOCTYPE html>".padEnd(600)), /isn't a tar/);
  await first(gzipSync(simees), /compressed/);
  await first(fill(1 << 20), /isn't a tar/);
  await refuses(whole(blob(new Uint8Array(10240)), "manifest.json"), "missing");
});

test("a tar of a million entries ends at the limit, in little time", { timeout: 30_000 }, async () => {
  const one = header("r/a", 0);
  const bytes = new Uint8Array(1_000_000 * 512);
  for (let at = 0; at < bytes.length; at += 512) bytes.set(one, at);
  const { files, log } = open(bytes);
  await refuses(whole(files, "b"), "limit", /100000 files/);
  assert.ok(log.length < 800, `${log.length} requests`);
  equal(await whole(files, "a"), new Uint8Array());
});

test("a host's failures have their codes, and passing ones are asked again", async () => {
  const bytes = tar([["r/a", fill(3 * LOOK)], ["r/b", "b"]]);
  await refuses(whole(open(bytes, { answer: () => new Response(null, { status: 404 }) }).files, "a"), "missing", /the host/);
  const down = open(bytes, { answer: () => new Response(null, { status: 503 }) });
  await refuses(whole(down.files, "a"), "fetch", /503/);
  assert.equal(down.log.length, 3, "not by both");
  let n = 0;
  const flaky = open(bytes, { answer: () => (n++ % 2 === 0 ? new Response(null, { status: 503 }) : undefined) });
  equal(await whole(flaky.files, "b"), Buffer.from("b"));
  // A file of a bundle that went away isn't one that the recording never had.
  const gone = open(bytes, { answer: (_, { start }) => start > 0 && new Response(null, { status: 404 }) });
  await refuses(gone.files.stream("b", 0, () => {}), "fetch", /doesn't have it/);
});

test("a host without ranges sends no more than the limit", async () => {
  let canceled = false;
  const body = () => new ReadableStream({ cancel: () => void (canceled = true) });
  const { files } = open(new Uint8Array(1), { answer: () => new Response(body(), { headers: { "Content-Length": `${600 << 20}` } }) });
  await refuses(whole(files, "a"), "limit", /no byte ranges.*512 MiB/);
  assert.ok(canceled);
});

test("another bundle at the same address is `changed`, and then read from its start", async () => {
  const make = (seed) => tar([["r/manifest.json", `{"n":${"1".repeat(seed)}}`], ["r/a", fill(5 * LOOK, seed)], ["r/b", fill(700 * seed, seed)]]);
  const { files, host } = open(make(1));
  await files.read("a", 0, 5);
  host.files.tar = make(3);
  await refuses(files.read("a", 3 * LOOK, 3 * LOOK + 5), "changed");
  files.forget();
  equal(await whole(files, "b"), fill(2100, 3));
  equal((await files.read("a", 3 * LOOK, 3 * LOOK + 5)).bytes, fill(5 * LOOK, 3).slice(3 * LOOK, 3 * LOOK + 5));
});

/** A bundle with `n` segments in each folder of `folders` and a file behind them; `index` may change the lines. */
function segmented(n, { folders = ["video"], index = (lines) => lines, leave = () => false, size = 30_000 } = {}) {
  const files = [["r/manifest.json", "{}"]];
  const number = (i) => String(i).padStart(6, "0");
  for (const folder of folders) {
    const segments = Array.from({ length: n }, (_, i) => fill(size + 4 * i, i));
    const lines = segments.map((s, seq) => (folder === "video" ? { seq, bytes: s.length } : { seq, samples: s.length / 4 }));
    files.push([`r/${folder}/index.jsonl`, `${index(lines).map((l) => JSON.stringify(l)).join("\n")}\n`]);
    if (folder === "video") files.push(["r/video/init.mp4", "init"]);
    segments.forEach((s, i) => leave(i) || files.push([`r/${folder}/seg-${number(i)}.${folder === "video" ? "m4s" : "pcm"}`, s]));
  }
  return tar([...files, ["r/attachments/t.trace", "trace"]]);
}
const seg = (i, folder = "video") => `${folder}/seg-${String(i).padStart(6, "0")}.${folder === "video" ? "m4s" : "pcm"}`;

test("the segments are jumped over by their index, and each is checked when it is read", async () => {
  const { files, log } = open(segmented(300, { folders: ["video", "audio"] }));
  equal(await whole(files, "attachments/t.trace"), Buffer.from("trace"));
  assert.ok(log.length <= 8, `${log.length} requests: ${log}`);
  const before = log.length;
  equal(await whole(files, seg(299)), fill(30_000 + 4 * 299, 299));
  assert.equal(log.length, before + 1, "its header and the file are one request");
  for (const i of [0, 1, 150]) for (const folder of ["video", "audio"]) equal(await whole(files, seg(i, folder)), fill(30_000 + 4 * i, i));
  await refuses(whole(files, seg(300)), "missing");
});

test("an index that isn't right costs requests, and never a wrong or a missing file", async () => {
  const twist = (i, change) => (lines) => lines.map((l, n) => (n === i ? { ...l, ...change } : l));
  const cases = {
    "a segment was lost": { leave: (i) => i === 40, lost: [40] },
    "three were lost": { leave: (i) => [10, 11, 70].includes(i), lost: [10, 11, 70] },
    "a line is missing": { index: (lines) => lines.filter((_, i) => i !== 50) },
    "the last lines are missing": { index: (lines) => lines.slice(0, 80) },
    "a size is wrong": { index: twist(30, { bytes: 99 }) },
    "a size is nonsense": { index: twist(30, { bytes: -5 }) },
    "two sizes are wrong and their sum is right": { index: (lines) => lines.map((l, i) => ({ ...l, bytes: l.bytes + (i === 30 ? 1024 : i === 31 ? -1024 : 0) })) },
    "huge sizes": { index: (lines) => lines.map((l) => ({ ...l, bytes: Number.MAX_SAFE_INTEGER })) },
    "every segment twice": { index: (lines) => [...lines, ...lines] },
    "no lines": { index: () => [] },
  };
  for (const [what, { lost = [], ...o }] of Object.entries(cases)) {
    await test(what, async () => {
      for (const order of [[99, 31, 0], [30, 99, 41]]) {
        const { files, log } = open(segmented(100, o));
        equal(await whole(files, "attachments/t.trace"), Buffer.from("trace"));
        for (const i of [...order, ...Array.from({ length: 100 }, (_, i) => i)]) {
          if (lost.includes(i)) await refuses(whole(files, seg(i)), "missing");
          else equal(await whole(files, seg(i)), fill(30_000 + 4 * i, i));
        }
        assert.ok(log.length < 420, `${log.length} requests`);
      }
      // All at once, over a jump that turns out wrong.
      const { files } = open(segmented(100, o));
      await whole(files, "attachments/t.trace");
      await Promise.all(Array.from({ length: 100 }, (_, i) => (lost.includes(i) ? refuses(whole(files, seg(i)), "missing") : whole(files, seg(i)).then((b) => equal(b, fill(30_000 + 4 * i, i))))));
    });
  }
});

test("zeros or a header where the segments should end hide nothing", async () => {
  const size = 384_000;
  const lines = (n, of) => `${Array.from({ length: n }, (_, seq) => JSON.stringify(of(seq))).join("\n")}\n`;
  const video = lines(10, (seq) => ({ seq, bytes: 200_000 + seq }));
  const sound = lines(10, (seq) => ({ seq, samples: size / 4 }));
  for (const level of [0, 7]) {
    // Segment 4 was lost: where the video should end there is sound, which is zeros when it is silent.
    const segments = Array.from({ length: 10 }, (_, i) => [`r/${seg(i)}`, fill(200_000 + i, i)]).filter((_, i) => i !== 4);
    const pcm = Array.from({ length: 10 }, (_, i) => [`r/${seg(i, "audio")}`, new Uint8Array(size).fill(level)]);
    const { files } = open(tar([["r/manifest.json", "{}"], ["r/video/index.jsonl", video], ...segments, ["r/audio/index.jsonl", sound], ...pcm, ["r/t", "trace"]]));
    equal(await whole(files, "audio/index.jsonl"), Buffer.from(sound));
    equal(await whole(files, "t"), Buffer.from("trace"));
    equal(await whole(files, seg(9)), fill(200_009, 9));
    await refuses(whole(files, seg(4)), "missing");
  }
  // The one segment that the index has more isn't there, and its end would be at the end of the tar.
  const few = `${JSON.stringify({ seq: 0, bytes: 3 })}\n${JSON.stringify({ seq: 1, bytes: 512 })}\n`;
  const { files } = open(tar([["r/video/index.jsonl", few], [`r/${seg(0)}`, "abc"], ["r/t", fill(512)]]));
  equal(await whole(files, "t"), fill(512));
});

test("an index that is none costs little time, however many segments there are", async () => {
  for (const line of ["null\n", "\n", "x\n", "[", '{"seq":1,"bytes":1}\n']) {
    for (const [bytes, most] of [[2 << 20, 400], [32 << 20, 400]]) {
      const index = Buffer.alloc(bytes, line);
      const files = blob(tar([["r/video/index.jsonl", index], ...Array.from({ length: 30 }, (_, i) => [`r/${seg(i)}`, "abc"]), ["r/z", "z"]]));
      let [worst, last] = [0, performance.now()];
      const beat = setInterval(() => ([worst, last] = [Math.max(worst, performance.now() - last), performance.now()]), 2);
      equal(await whole(files, "z"), Buffer.from("z"));
      await new Promise((done) => setTimeout(done, 10));
      clearInterval(beat);
      assert.ok(worst < most, `${JSON.stringify(line)}, ${bytes >> 20} MiB: nothing else ran for ${worst | 0} ms`);
    }
  }
});

test("large files without an index are passed with small reads", async () => {
  const { files, log } = open(tar([...Array.from({ length: 40 }, (_, i) => [`r/${i}`, fill(200_000, i)]), ["r/z", "z"]]));
  await whole(files, "z");
  const sizes = log.map((l) => l.match(/\d+/g).map(Number)).map(([from, to]) => to - from);
  assert.ok(sizes.slice(1).every((n) => n <= 8192), `${sizes}`);
});

test("a tar replaced while a file is read is `changed` to everyone who reads it, and no file is put together from two", async () => {
  const make = (c, n = 0) => tar([["r/manifest.json", "{}"], ["r/a", c.repeat(3 << 20)], ["r/b", c.repeat((3 << 20) + n)]]);
  const { files, host } = open(make("A"));
  let first = true;
  const got = [];
  const stream = files.stream("b", 0, (_, bytes) => {
    got.push(String.fromCharCode(bytes[0], bytes.at(-1)));
    if (first) host.files.tar = make("B", 4096);
    first = false;
  });
  await refuses(stream, "changed");
  assert.ok(got.every((s) => s === "AA"), `${got}`);
  files.forget();
  // Its first piece is here already, and the rest is another's.
  await files.read("a", 0, 1 << 20);
  host.files.tar = make("C", 9000);
  const at = performance.now();
  await refuses(whole(files, "a"), "changed");
  assert.ok(performance.now() - at < 200, "not asked again");
  files.forget();
  assert.equal((await whole(files, "a"))[0], "C".charCodeAt(0));
});

test("a later piece that fails for good is asked for by one of the two, not by both", async () => {
  const bytes = tar([["r/a", fill(4 << 20)]]);
  const { files, log } = open(bytes, { answer: (_, { start }) => start > 1 << 20 && new Response(null, { status: 503 }) });
  await refuses(whole(files, "a"), "fetch", /503/);
  assert.equal(log.filter((l) => Number(/ (\d+)/.exec(l)[1]) > 1 << 20).length, 3);
});

test("where no ETag can be read, `Last-Modified` says that the tar is another", async () => {
  let day = 1;
  const make = (c) => tar([["r/a", c.repeat(3 << 20)]]);
  let bytes = make("A");
  const ask = async (_, { headers }) => {
    const [start, end] = headers.Range.match(/\d+/g).map(Number);
    const to = Math.min(end + 1, bytes.length);
    return new Response(bytes.slice(start, to), { status: 206, headers: { "Content-Range": `bytes ${start}-${to - 1}/${bytes.length}`, "Last-Modified": `Thu, 0${day} Jan 2026 00:00:00 GMT` } });
  };
  const files = new Files(bundleSource("https://h.test/x", ask));
  await files.read("a", 0, 5);
  [bytes, day] = [make("B"), 2];
  await refuses(files.read("a", 2 << 20, (2 << 20) + 5), "changed");
});

test("a slow host is asked again by the bundle's reader alone, and closing the player frees what that holds", async () => {
  const bytes = tar([["r/a", "hey"]]);
  let asked = 0;
  const slow = memorySource({ tar: bytes }, { answer: async () => void (await new Promise((done) => setTimeout(done, 300))) });
  const ask = (_, { headers, signal }) => {
    asked++;
    const [start, end] = headers.Range.match(/\d+/g).map(Number);
    return slow.read("tar", { start, end: end + 1 }, signal);
  };
  const files = new Files(bundleSource("https://h.test/x", ask, { silent: 120 }), { silent: 50 });
  equal(await whole(files, "a"), Buffer.from("hey"));
  assert.ok(asked <= 3, `${asked} requests`);

  const source = open(bytes, { ranges: false });
  equal(await whole(source.files, "a"), Buffer.from("hey"));
  source.files.dispose();
  assert.equal(source.log.length, 1);
  await source.src.read("a", null, new AbortController().signal);
  assert.equal(source.log.length, 2, "it wasn't there any more");
  // A page's own source is the page's to close.
  let closed = false;
  new Files({ read: () => {}, dispose: () => (closed = true) }).dispose();
  assert.equal(closed, false);
});

test("many who ask at once make one request for the same headers", async () => {
  const files = Array.from({ length: 50 }, (_, i) => [`r/${i}`, fill(LOOK, i)]);
  const o = open(tar(files));
  const got = await Promise.all(files.map(([name]) => whole(o.files, name.slice(2))));
  got.forEach((g, i) => equal(g, files[i][1]));
  assert.ok(o.log.length < 110, `${o.log.length} requests`);
});

test("what `src` may be", async () => {
  const own = { read: () => Promise.reject(new Error("not asked")) };
  assert.equal(sourceOf({ src: own }), own);
  const asked = [];
  const fetch = async (url, { headers }) => (asked.push([url, headers.Range]), new Response(null, { status: 404 }));
  const { signal } = new AbortController();
  globalThis.document = { baseURI: "https://h.test/" };
  try {
    await sourceOf({ src: "/x.tar", fetch }).read("manifest.json", null, signal);
    await sourceOf({ src: "/download?id=1", bundle: true, fetch }).read("manifest.json", null, signal).catch(() => {});
  } finally {
    delete globalThis.document;
  }
  assert.deepEqual(asked, [["https://h.test/x.tar/manifest.json", undefined], ["/download?id=1", `bytes=0-${LOOK - 1}`]]);
});
