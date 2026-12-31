import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { gzipSync } from "node:zlib";
import { measure, table } from "./size.mjs";

test("sizes are the sum of each file gzipped, and a limit is the last size allowed", (t) => {
  const root = mkdtempSync(path.join(tmpdir(), "player-size-"));
  t.after(() => rmSync(root, { recursive: true }));
  mkdirSync(path.join(root, "dist/deep"), { recursive: true });
  const [a, b] = ["a".repeat(5000), "export const b = 1;\n"];
  writeFileSync(path.join(root, "dist/a.js"), a);
  writeFileSync(path.join(root, "dist/deep/b.js"), b);
  const gzip = gzipSync(a, { level: 9 }).length + gzipSync(b, { level: 9 }).length;
  const js = (max) => measure(root, { js: { max, files: ["dist/**/*.js"] } });
  assert.deepEqual(js(gzip), [{ group: "js", count: 2, raw: 5020, gzip, max: gzip, over: false }]);
  assert.equal(js(gzip - 1)[0].over, true);
  assert.match(table(js(gzip - 1)), /too large/);
  assert.throws(() => measure(root, { core: { max: 1, files: ["wasm/*.wasm"] } }), /core: no file matches/);
});
