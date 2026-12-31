// The shadcn registry against its files, without a package: what it lists, what the parts import, and what they may not
// contain. That they compile and work is `built/parts.test.mjs`'s and `browser/parts.test.mjs`'s.
import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import test from "node:test";
import { item, registry } from "../registry/build.mjs";

const player = path.resolve(import.meta.dirname, "..");
const { name: PACKAGE } = JSON.parse(readFileSync(path.join(player, "js/package.json"), "utf8"));

for (const { name, files, dependencies, registryDependencies } of registry().items) {
  const texts = new Map(files.map((f) => [f.path, readFileSync(path.join(player, "registry", f.path), "utf8")]));

  test(`${name} lists every file in its folder, each with its place in a project`, () => {
    const there = readdirSync(path.join(player, "registry", name), { recursive: true }).map((f) => `${name}/${f}`);
    assert.deepEqual(files.map((f) => f.path), there.sort());
    for (const f of files) assert.equal(f.target, `components/${f.path}`);
  });

  test(`${name} imports the player, shadcn's components and what the registry says it needs`, () => {
    const [components, packages] = [new Set(), new Set()];
    for (const [file, text] of texts) {
      for (const [, from] of text.matchAll(/ from "([^"]+)"$/gm)) {
        const component = /^@\/components\/ui\/([a-z-]+)$/.exec(from)?.[1];
        if (component) components.add(component);
        else if (from.startsWith("./")) {
          assert.ok([".ts", ".tsx"].some((end) => texts.has(`${name}/${from.slice(2)}${end}`)), `${file}: ${from}`);
        } else if (!["react", "@/lib/utils", PACKAGE, `${PACKAGE}/react`].includes(from)) packages.add(from);
      }
    }
    assert.deepEqual([...components].sort(), registryDependencies);
    assert.deepEqual([...packages].sort(), dependencies);
    for (const c of components) assert.ok(existsSync(path.join(player, `example/app/components/ui/${c}.tsx`)), `the example has no ${c}`);
  });

  test(`${name} takes its colors from the page's variables, and shows a recording's text as text only`, () => {
    for (const [file, text] of texts) {
      assert.doesNotMatch(text, /innerHTML|insertAdjacentHTML|dangerouslySet|<style|href=/, file);
      assert.doesNotMatch(text, /#[0-9a-f]{3,8}\b|\b(rgba?|hsla?|oklch)\(/i, file);
      assert.doesNotMatch(text, /-(white|black|slate|gray|zinc|neutral|stone|red|orange|amber|yellow|green|teal|blue|indigo|violet|purple|pink)(-\d+)?\b/, file);
    }
  });

  test(`${name} as the file that shadcn's CLI installs`, () => {
    const one = item(name);
    assert.equal(one.$schema, "https://ui.shadcn.com/schema/registry-item.json");
    assert.deepEqual(one.files.map((f) => f.content), [...texts.values()]);
  });
}
