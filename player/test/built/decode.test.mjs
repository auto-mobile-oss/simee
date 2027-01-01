// The player's file reader and decoder with the real core module and the committed recordings, and a stand-in for
// WebCodecs: which bytes are fetched, which frames come out and in which order. Run after a build.
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import test from "node:test";
import * as core from "../../js/wasm/core/core_web.js";
import { Codecs, memorySource } from "../fakes.mjs";
import { folder, frames, openVideo } from "../recording.mjs";
import { source } from "../source.mjs";

core.initSync({ module: readFileSync(new URL("../../js/wasm/core/core_web_bg.wasm", import.meta.url)) });
const { Files } = await source("files");
const { Video } = await source("decode");

const corpus = path.resolve(import.meta.dirname, "../../../crates/sim-recording/testdata/recordings/v1");
const turn = () => new Promise((done) => setTimeout(done));

function read(name) {
  const root = path.join(corpus, name);
  return Object.fromEntries(readdirSync(root, { recursive: true, withFileTypes: true }).filter((e) => e.isFile())
    .map((e) => path.join(e.parentPath, e.name)).map((at) => [path.relative(root, at).replaceAll("\\", "/"), new Uint8Array(readFileSync(at))]));
}

for (const name of readdirSync(corpus).sort()) {
  test(`${name}: every frame is decoded from its own bytes, in order, playing and seeking`, async (t) => {
    const codecs = new Codecs();
    t.after(codecs.install());
    const own = read(name);
    const recording = new core.Recording(own["manifest.json"]);
    const index = new core.Video(recording);
    const s = memorySource(own);
    const [seen, errors] = [[], []];
    const video = await Video.open({ files: new Files(s), index, picture: () => null, onFrame: (f) => seen.push(f), onError: (e) => errors.push(e) });

    const reference = openVideo(core, recording, folder(path.join(corpus, name)));
    const all = [...frames(reference, folder(path.join(corpus, name)))].map(([chunk, , tNs, , offset, length]) => ({
      tNs, data: own[reference.file(chunk)].slice(offset, offset + length),
    }));
    assert.ok(all.length > 50);

    // Every frame at its own time, forward, and then every seventh backward.
    const order = [...all.keys(), ...[...all.keys()].filter((i) => i % 7 === 0).reverse()];
    for (const i of order) {
      const { shown } = await video.seek(all[i].tNs);
      // Several frames may have one time: the last of them is on screen.
      const last = all.findLast((f) => f.tNs === all[i].tNs);
      assert.equal(shown.tNs, all[i].tNs);
      assert.ok(Buffer.compare(shown.frame.data, last.data) === 0, `the bytes of frame ${i}`);
    }

    await video.seek(0);
    seen.length = 0;
    video.play();
    for (const { tNs } of all) {
      for (let i = 0; i < 500 && video.tick(tNs, { rate: 1, now: performance.now(), gap: false }) !== "ok"; i++) await turn();
      await turn();
    }
    video.pause();
    assert.equal(seen.at(-1).tNs, all.at(-1).tNs);
    assert.ok(seen.every((f, i) => i === 0 || f.tNs >= seen[i - 1].tNs));
    assert.ok(seen.length >= new Set(all.map((f) => f.tNs)).size - 2, `${seen.length} of ${all.length}`);
    assert.deepEqual(errors, []);
    assert.equal(new Set(s.log).size, s.log.length, "nothing is fetched twice");
    video.dispose();
    for (const o of [index, reference, recording]) o.free();
    await turn();
    assert.deepEqual([codecs.openFrames, codecs.openDecoders], [0, 0]);
  });
}
