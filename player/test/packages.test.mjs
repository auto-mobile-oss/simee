import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import test from "node:test";
import { problems } from "./packages.mjs";

const js = path.resolve(import.meta.dirname, "../js");
const read = (f) => readFileSync(path.join(js, f), "utf8");
const tree = () => [JSON.parse(read("package.json")), JSON.parse(read("package-lock.json")), read(".npmrc")];

test("the package installs only pinned packages from npm's registry, and runs none of their scripts", () => {
  assert.deepEqual(problems(...tree()), []);
});

test("no npm-shrinkwrap.json, which npm would read instead of the lock file", () => {
  assert.equal(existsSync(path.join(js, "npm-shrinkwrap.json")), false);
});

const VITE = "node_modules/vite";
const BUNDLER = "node_modules/@tailwindcss/oxide-wasm32-wasi";
const BUNDLED = `${BUNDLER}/node_modules/tslib`;
/** Each change to package.json, the lock file or .npmrc (returned when it changes), and what the check says of it. */
const breaks = {
  "a version range": [(m) => void (m.devDependencies.vite = "^8.0.0"), /vite: .* exact version/],
  "a package nobody allowed": [(m) => void (m.devDependencies.leftpad = "1.0.0"), /leftpad: not in the list/],
  "an override": [(m) => void (m.overrides = { react: "18.0.0" }), /has overrides/],
  "npm workspaces": [(m) => void (m.workspaces = ["x"]), /has workspaces/],
  "another registry": [(_, l) => void (l.packages[VITE].resolved = "https://example.com/vite.tgz"), /from https:\/\/example/],
  "a registry whose name only starts the same": [
    (_, l) => void (l.packages[VITE].resolved = l.packages[VITE].resolved.replace("npmjs.org", "npmjs.org.example.com")),
    /from https:.*example/,
  ],
  "another package's archive": [(_, l) => void (l.packages[VITE].resolved = l.packages["node_modules/react"].resolved), /vite: from .*react/],
  "another version's archive": [(_, l) => void (l.packages[VITE].version = "8.0.0"), /vite: from .*, not .*8\.0\.0/],
  "a version that makes its own address": [
    (_, l) =>
      void Object.assign(l.packages[VITE], {
        version: "8.4.6/../../../evil/-/evil-1.0.0",
        resolved: "https://registry.npmjs.org/vite/-/vite-8.4.6/../../../evil/-/evil-1.0.0.tgz",
      }),
    /vite: ".*evil.*" isn't a version/,
  ],
  "a git address": [(_, l) => void (l.packages[VITE].resolved = "git+ssh://git@github.com/vitejs/vite.git"), /from git/],
  "a missing hash": [(_, l) => void delete l.packages[VITE].integrity, /no sha512/],
  "a weaker hash": [(_, l) => void (l.packages[VITE].integrity = "sha1-aaaa"), /no sha512/],
  "a linked folder": [(_, l) => void (l.packages["node_modules/x"] = { link: true, resolved: "../x" }), /a link/],
  "a bundled package its parent doesn't list": [
    (_, l) => void (l.packages[BUNDLER].bundleDependencies = l.packages[BUNDLER].bundleDependencies.filter((n) => n !== "tslib")),
    /tslib: from nowhere/,
    /tslib: no sha512/,
  ],
  "a bundled package with an address": [
    (_, l) => void (l.packages[BUNDLED].resolved = "https://example.com/tslib.tgz"),
    /tslib: from https:\/\/example/,
    /tslib: no sha512/,
  ],
  "a package that only calls itself bundled": [
    (_, l) => {
      Object.assign(l.packages[VITE], { inBundle: true, resolved: "https://example.com/vite.tgz" });
      delete l.packages[VITE].integrity;
    },
    /vite: from https:\/\/example/,
    /vite: no sha512/,
  ],
  "another package's lock file": [(_, l) => void (l.packages[""].name = "other"), /is for other/],
  "a package ready to publish": [(m) => void delete m.private, /private/],
  "an install script of its own": [(m) => void (m.scripts.postinstall = "node x.js"), /postinstall/],
  "install scripts turned on": [(_, _l, rc) => rc.replace("ignore-scripts=true", "ignore-scripts=false"), /doesn't say ignore-scripts=true/, /ignore-scripts=false/],
  "install scripts turned on by a second line": [(_, _l, rc) => `${rc}ignore-scripts=false\n`, /ignore-scripts=false/],
  "a second registry line": [(_, _l, rc) => `${rc}registry=https://example.com/\n`, /registry=https:\/\/example/],
  "a scope's own registry": [(_, _l, rc) => `${rc}@vitejs:registry=https://example.com/\n`, /@vitejs:registry/],
};
for (const [what, [change, ...said]] of Object.entries(breaks)) {
  test(`${what} is a problem`, () => {
    const [m, l, rc] = tree();
    const found = problems(m, l, change(m, l, rc) ?? rc);
    assert.equal(found.length, said.length, found.join("\n"));
    said.forEach((want, i) => assert.match(found[i], want));
  });
}
