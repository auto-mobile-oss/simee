// Writes each item of registry.json as the one file that shadcn's CLI installs, with the text of its files in it:
//   node player/registry/build.mjs <folder>      then, in a dashboard: npx shadcn add <folder>/recording-player.json
// It does what `shadcn build` does, without that package.
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";

const here = import.meta.dirname;
export const registry = () => JSON.parse(readFileSync(path.join(here, "registry.json"), "utf8"));

export function item(name) {
  const found = registry().items.find((i) => i.name === name);
  if (!found) throw new Error(`the registry has no item ${name}`);
  const files = found.files.map((f) => ({ ...f, content: readFileSync(path.join(here, f.path), "utf8") }));
  return { $schema: "https://ui.shadcn.com/schema/registry-item.json", ...found, files };
}

if (import.meta.main) {
  const [out] = process.argv.slice(2);
  if (!out) {
    console.error("usage: node player/registry/build.mjs <folder>");
    process.exit(2);
  }
  mkdirSync(out, { recursive: true });
  for (const { name } of registry().items) writeFileSync(path.join(out, `${name}.json`), `${JSON.stringify(item(name), null, 2)}\n`);
}
