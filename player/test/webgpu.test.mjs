import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { serve } from "./server.mjs";
import { judge } from "./webgpu.mjs";

const adapter = { vendor: "google", architecture: "swiftshader", model: "", description: "", fallback: true };
const [red, blue] = [[255, 0, 0, 255], [0, 0, 255, 255]];

test("WebGPU works only when both colors came back right", () => {
  assert.deepEqual(judge({ adapter, inside: red, outside: blue }), { works: true, said: "drew the triangle on google swiftshader (fallback adapter)" });
  for (const [inside, outside] of [[blue, blue], [red, red], [[0, 0, 0, 0], [0, 0, 0, 0]]]) {
    const { works, said } = judge({ adapter, inside, outside });
    assert.equal(works, false);
    assert.match(said, /wrong colors/);
  }
});

test("a missing API, a missing adapter and an error each say so", () => {
  assert.deepEqual(judge({ missing: "adapter" }), { works: false, said: "no adapter" });
  assert.deepEqual(judge({ failed: "device lost" }), { works: false, said: "failed: device lost" });
});

test("the server gives out its folder's files and nothing outside it", async (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), "player-serve-"));
  t.after(() => rmSync(dir, { recursive: true }));
  mkdirSync(path.join(dir, "in"));
  writeFileSync(path.join(dir, "secret"), "x");
  writeFileSync(path.join(dir, "in/a.wasm"), "wasm");
  symlinkSync(path.join(dir, "secret"), path.join(dir, "in/link"));
  const server = await serve(path.join(dir, "in"));
  t.after(() => server.close());
  const ok = await fetch(`${server.url}/a.wasm`);
  assert.equal(ok.headers.get("content-type"), "application/wasm");
  assert.equal(await ok.text(), "wasm");
  for (const p of ["/link", "/..%2fsecret", "/none", "/"]) assert.equal((await fetch(server.url + p)).status, 404, p);
});
