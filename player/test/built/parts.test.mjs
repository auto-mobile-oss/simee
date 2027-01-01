// The shadcn parts and the example against the built package's types, with each of shadcn's flavors. After player/build.sh.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import path from "node:path";
import test from "node:test";

for (const [flavor, config] of [["Base UI", "tsconfig.json"], ["Radix", "tsconfig.radix.json"]]) {
  test(`the parts and the example on ${flavor} pass the type check`, { timeout: 120_000 }, () => {
    const tsc = path.resolve(import.meta.dirname, "../../js/node_modules/typescript/bin/tsc");
    const { status, stdout, stderr } = spawnSync(process.execPath, [tsc, "-p", path.resolve(import.meta.dirname, "../../example", config)], { encoding: "utf8" });
    assert.equal(status, 0, stdout + stderr);
  });
}
