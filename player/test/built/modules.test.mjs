// The package as player/build.sh leaves it: both wasm modules load and say the package's version. Run after a build.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import path from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";

const js = path.resolve(import.meta.dirname, "../../js");
const manifest = JSON.parse(readFileSync(path.join(js, "package.json"), "utf8"));

for (const name of ["core", "scene"]) {
  test(`the ${name} module loads and has the package's version`, async () => {
    const at = path.join(js, "wasm", name, `${name}_web`);
    const module = await import(pathToFileURL(`${at}.js`));
    module.initSync({ module: readFileSync(`${at}_bg.wasm`) });
    assert.equal(module.version(), manifest.version);
  });
}

test("the JavaScript knows the package's version", async () => {
  const { VERSION } = await import(pathToFileURL(path.join(js, "dist/modules.js")));
  assert.equal(VERSION, manifest.version);
});

test("every entry the package names exists, and importing it needs no browser", async () => {
  for (const [entry, { types, default: file }] of Object.entries(manifest.exports)) {
    readFileSync(path.join(js, types));
    assert.ok(await import(pathToFileURL(path.join(js, file))), entry);
  }
});

test("no path of the machine that built it is in the package", () => {
  for (const name of ["core", "scene"]) {
    const bytes = readFileSync(path.join(js, "wasm", name, `${name}_web_bg.wasm`), "latin1");
    assert.doesNotMatch(bytes, /\/(Users|home)\/[a-z][\w-]*\//);
  }
});

test("the React entry says that it is for the browser, so a server component can import it", () => {
  assert.match(readFileSync(new URL("../../js/dist/react.js", import.meta.url), "utf8"), /^"use client";\n/);
});
