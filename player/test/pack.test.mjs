// What the published package.json says, without a build (player/pack.mjs).
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import path from "node:path";
import test from "node:test";
import { manifestOf } from "../pack.mjs";
import { problems } from "./packages.mjs";

const read = (f) => readFileSync(path.resolve(import.meta.dirname, "..", f), "utf8");
const source = JSON.parse(read("js/package.json"));

test("the published manifest installs nothing and runs nothing", () => {
  const out = manifestOf(source);
  for (const key of ["private", "scripts", "dependencies", "devDependencies", "optionalDependencies", "engines"]) assert.equal(key in out, false, key);
  assert.deepEqual(out.peerDependenciesMeta, { react: { optional: true } });
  assert.deepEqual(out.publishConfig, { access: "public" });
});

test("npm's provenance needs the repository's exact address", () => {
  assert.equal(manifestOf(source).repository.url, "git+https://github.com/auto-mobile-oss/simee.git");
});

test("a field that is missing stops the packing", () => {
  const { license: _, ...rest } = source;
  assert.throws(() => manifestOf(rest), /has no license/);
});

test("the React consumer page installs only what the player's own folder may", () => {
  const at = (f) => read(`consumer/react/${f}`);
  const own = JSON.parse(at("package.json"));
  assert.deepEqual(problems(own, JSON.parse(at("package-lock.json")), at(".npmrc")), []);
  for (const [name, version] of Object.entries({ ...own.dependencies, ...own.devDependencies })) {
    assert.equal(version, source.devDependencies[name], `${name} as in player/js`);
  }
});
