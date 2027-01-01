// The shadcn registry against its files, without a package: what it lists, what the parts import, and what they may not
// contain. That they compile and work is `built/parts.test.mjs`'s and `browser/parts.test.mjs`'s; that shadcn's own CLI
// installs them is `registry/try-install.mjs`'s, which isn't run in CI.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { registry } from "../registry/build.mjs";

const player = path.resolve(import.meta.dirname, "..");
const read = (file) => readFileSync(path.join(player, file), "utf8");
const { name: PACKAGE } = JSON.parse(read("js/package.json"));
/** The items, by the folder of shadcn's components in the example that each is for. */
const ITEMS = { base: "recording-player", radix: "recording-player-radix" };

const { items } = registry();
const listed = (name) => items.find((i) => i.name === name).files.map((f) => f.path);

test("one item for each of shadcn's flavors, the same but for one file", () => {
  assert.deepEqual(items.map((i) => i.name), Object.values(ITEMS));
  for (const [flavor, name] of Object.entries(ITEMS)) {
    const shared = readdirSync(path.join(player, "registry/recording-player")).sort();
    assert.deepEqual(listed(name), [...shared.map((f) => `recording-player/${f}`), `recording-ui/${flavor}/recording-ui.tsx`]);
  }
  assert.deepEqual(readdirSync(path.join(player, "registry/recording-ui")).sort(), Object.keys(ITEMS).sort());
  const names = (flavor) => [...read(`registry/recording-ui/${flavor}/recording-ui.tsx`).matchAll(/^export function (\w+)\((.*)\) \{$/gm)].map(([, name, props]) => `${name} ${props}`);
  assert.ok(names("base").length > 0);
  assert.deepEqual(names("radix"), names("base"), "the two files have the same functions, with the same properties");
});

for (const [flavor, name] of Object.entries(ITEMS)) {
  const { files, dependencies, registryDependencies } = items.find((i) => i.name === name);
  const texts = new Map(files.map((f) => [f.path, read(`registry/${f.path}`)]));

  test(`${name} imports the player, shadcn's components and what the registry says it needs`, () => {
    const [components, packages] = [new Set(), new Set()];
    for (const text of texts.values()) {
      for (const [, from] of text.matchAll(/ from "([^"]+)"$/gm)) {
        const component = /^@\/components\/ui\/([a-z-]+)$/.exec(from)?.[1];
        if (component) components.add(component);
        else if (!from.startsWith("./") && !["react", "@/lib/utils", PACKAGE, `${PACKAGE}/react`].includes(from)) packages.add(from);
      }
    }
    assert.deepEqual([...components].sort(), registryDependencies);
    assert.deepEqual([...packages].sort(), dependencies);
    for (const c of components) assert.ok(existsSync(path.join(player, `example/ui/${flavor}/${c}.tsx`)), `the example has no ${c}`);
  });

  test(`${name} uses nothing that only one of shadcn's flavors has`, () => {
    for (const [file, text] of texts) {
      if (file.startsWith("recording-ui/")) continue;
      assert.doesNotMatch(text, /^ .*(\b(asChild|delayDuration|closeOnClick|onSelect|render|delay)=|<\w+ asChild|<DropdownMenu\w*Item\b)/m, file);
      assert.doesNotMatch(text, /size="icon-/, `${file}: older button files have no such size`);
    }
  });

  test(`${name} takes its colors from the page's variables, and shows a recording's text as text only`, () => {
    for (const [file, text] of texts) {
      assert.doesNotMatch(text, /innerHTML|insertAdjacentHTML|dangerouslySet|<style|href=/, file);
      assert.doesNotMatch(text, /#[0-9a-f]{3,8}\b|\b(rgba?|hsla?|oklch)\(/i, file);
      assert.doesNotMatch(text, /-(white|black|slate|gray|zinc|neutral|stone|red|orange|amber|yellow|green|teal|blue|indigo|violet|purple|pink)(-\d+)?\b/, file);
      // At the end: shadcn's CLI drops what stands before the first statement.
      assert.match(text, /\n\/\/ SPDX-License-Identifier: Apache-2\.0\n.*\n$/, `${file}: its license goes with it`);
    }
  });
}

test("the files that build.mjs writes hold each item whole: every import finds its file in the place that it is copied to", () => {
  const out = mkdtempSync(path.join(tmpdir(), "player-registry-"));
  try {
    const { status, stderr } = spawnSync(process.execPath, [path.join(player, "registry/build.mjs"), out], { encoding: "utf8" });
    assert.equal(status, 0, stderr);
    assert.deepEqual(readdirSync(out).sort(), Object.values(ITEMS).map((n) => `${n}.json`).sort());
    for (const [flavor, name] of Object.entries(ITEMS)) {
      const { files } = JSON.parse(readFileSync(path.join(out, `${name}.json`), "utf8"));
      const placed = new Map(files.map((f) => [f.target, f.content]));
      assert.equal(placed.size, files.length, "two files in one place");
      for (const [target, content] of placed) {
        assert.match(target, /^@components\/recording-player\/[a-z-]+\.tsx?$/);
        for (const [, from] of content.matchAll(/ from "\.\/([^"]+)"$/gm)) {
          assert.ok([".ts", ".tsx"].some((end) => placed.has(`@components/recording-player/${from}${end}`)), `${target}: ./${from}`);
        }
      }
      assert.match(placed.get("@components/recording-player/recording-ui.tsx"), flavor === "base" ? /for Base UI/ : /for Radix\./);
    }
  } finally {
    rmSync(out, { recursive: true, force: true });
  }
});
