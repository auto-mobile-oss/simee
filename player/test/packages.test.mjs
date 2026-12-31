import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import path from "node:path";
import test from "node:test";
import { problems } from "./packages.mjs";

const js = path.resolve(import.meta.dirname, "../js");
const read = (f) => readFileSync(path.join(js, f), "utf8");
const tree = () => [JSON.parse(read("package.json")), JSON.parse(read("package-lock.json")), read(".npmrc")];

test("the package installs only pinned packages from npm's registry, and runs none of their scripts", () => {
  assert.deepEqual(problems(...tree()), []);
});

const breaks = {
  "a version range": (m) => (m.devDependencies.vite = "^8.0.0"),
  "another registry": (_, l) => (l.packages["node_modules/vite"].resolved = "https://example.com/vite.tgz"),
  "a git address": (_, l) => (l.packages["node_modules/vite"].resolved = "git+ssh://git@github.com/vitejs/vite.git"),
  "a missing hash": (_, l) => delete l.packages["node_modules/vite"].integrity,
  "a linked folder": (_, l) => (l.packages["node_modules/x"] = { link: true, resolved: "../x" }),
  "another package's lock file": (_, l) => (l.packages[""].name = "other"),
  "a package ready to publish": (m) => delete m.private,
  "an install script of its own": (m) => (m.scripts.postinstall = "node x.js"),
};
for (const [what, change] of Object.entries(breaks)) {
  test(`${what} is a problem`, () => {
    const [m, l, rc] = tree();
    change(m, l);
    assert.equal(problems(m, l, rc).length, 1);
  });
}
test("install scripts turned on is a problem", () => {
  const [m, l, rc] = tree();
  assert.equal(problems(m, l, rc.replace("ignore-scripts=true", "ignore-scripts=false")).length, 1);
});
