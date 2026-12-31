import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { gzipSync } from "node:zlib";
import { measure, table, uncounted } from "./size.mjs";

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

test("a limit that isn't a positive whole number is refused, not passed", () => {
  for (const max of [undefined, null, "200000", 0, -1, 1.5, Number.NaN]) {
    assert.throws(() => measure(".", { js: { max, files: [] } }), /js: max is .*, not a positive whole number/);
  }
});

test("a shipped script or module that no group counts is named", (t) => {
  const root = mkdtempSync(path.join(tmpdir(), "player-size-"));
  t.after(() => rmSync(root, { recursive: true }));
  for (const f of ["js/wasm/core/a.wasm", "js/wasm/core/a.js", "js/wasm/new/b.wasm", "js/dist/deep/c.js", "js/dist/c.d.ts"]) {
    mkdirSync(path.dirname(path.join(root, f)), { recursive: true });
    writeFileSync(path.join(root, f), "x");
  }
  const core = { max: 1, files: ["js/wasm/core/*"] };
  assert.deepEqual(uncounted(root, { core }), ["js/dist/deep/c.js", "js/wasm/new/b.wasm"]);
  assert.deepEqual(uncounted(root, { core, rest: { max: 1, files: ["js/dist/**/*.js", "js/wasm/new/b.wasm"] } }), []);
});

test("the scripts run when they are started through a symlink", (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), "player-link-"));
  t.after(() => rmSync(dir, { recursive: true }));
  const run = (script, ...args) => {
    const link = path.join(dir, script);
    symlinkSync(path.join(import.meta.dirname, script), link);
    const { GITHUB_STEP_SUMMARY: _, GITHUB_ACTIONS: __, ...env } = process.env;
    return spawnSync(process.execPath, [link, ...args], { encoding: "utf8", env: { ...env, CHROME_BIN: path.join(dir, "no-chrome") } });
  };
  const size = run("size.mjs", "nothing");
  assert.equal(size.status, 1);
  assert.match(size.stderr, /size\.json has no nothing/);
  const webgpu = run("webgpu.mjs", "--require");
  assert.equal(webgpu.status, 1);
  assert.match(webgpu.stdout, /WebGPU isn't shown to work/);
  assert.equal(webgpu.stdout.match(/^\| .*: `/gm).length, 1, "--require tries software drawing alone");
});
