// Makes the npm package's tarball from what player/build.sh left, as it would be published:
//
//   node player/pack.mjs [folder]     # prints the tarball's path; the folder is player/package unless said
//
// It publishes nothing. player/js/package.json stays `"private": true`, so npm refuses to publish that folder; the manifest in
// the tarball is written here from it, without what only building needs. test/pack.test.mjs and test/consumer/ check the result.
import { execFileSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { item, registry } from "./registry/build.mjs";

const here = import.meta.dirname;
const js = path.join(here, "js");
const root = path.resolve(here, "..");

/** What of js/package.json a page that installs the package needs, in the order it is written. */
const PUBLISHED = [
  "name", "version", "description", "keywords", "license", "homepage", "repository", "bugs", "type", "sideEffects", "exports",
  "peerDependencies", "peerDependenciesMeta",
];

/** The tarball's package.json. */
export function manifestOf(source) {
  const missing = PUBLISHED.filter((key) => source[key] === undefined);
  if (missing.length) throw new Error(`player/js/package.json has no ${missing.join(", ")}`);
  const out = Object.fromEntries(PUBLISHED.map((key) => [key, source[key]]));
  // A scoped package is private unless it says otherwise.
  return { ...out, files: [...source.files, "shadcn", "THIRD_PARTY_LICENSES.txt"], publishConfig: { access: "public" } };
}

/** Packs into `out`, which is made anew, and returns the tarball's path. */
export function pack(out) {
  for (const f of ["dist/index.js", "wasm/core/core_web_bg.wasm", "wasm/scene/scene_web_bg.wasm"]) {
    if (!existsSync(path.join(js, f))) throw new Error(`player/js/${f} isn't there: run player/build.sh first`);
  }
  const source = JSON.parse(readFileSync(path.join(js, "package.json"), "utf8"));
  const stage = path.join(out, "package");
  rmSync(out, { recursive: true, force: true });
  mkdirSync(stage, { recursive: true });
  for (const folder of source.files) cpSync(path.join(js, folder), path.join(stage, folder), { recursive: true });
  cpSync(path.join(js, "README.md"), path.join(stage, "README.md"));
  cpSync(path.join(root, "LICENSE"), path.join(stage, "LICENSE"));
  writeFileSync(path.join(stage, "package.json"), `${JSON.stringify(manifestOf(source), null, 2)}\n`);
  // The parts for a shadcn dashboard, always those for this version: npx shadcn add ./node_modules/@simee/player/shadcn/recording-player.json
  mkdirSync(path.join(stage, "shadcn"));
  for (const { name } of registry().items) writeFileSync(path.join(stage, "shadcn", `${name}.json`), `${JSON.stringify(item(name), null, 2)}\n`);
  // The crates in the two wasm modules. The package has no npm dependency, so there is no other notice.
  execFileSync("python3", [
    path.join(root, "scripts/release/licenses.py"), path.join(stage, "THIRD_PARTY_LICENSES.txt"), "--manifest", path.join(here, "Cargo.toml"),
    "--target", "wasm32-unknown-unknown", "--package", "simee-player-core-web", "--package", "simee-player-scene-web", "--crates-only",
  ], { stdio: ["ignore", "ignore", "inherit"] });
  const [made] = JSON.parse(execFileSync("npm", ["pack", "--json", "--ignore-scripts", "--pack-destination", out], { cwd: stage, encoding: "utf8" }));
  return path.join(out, made.filename);
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) console.log(pack(path.resolve(process.argv[2] ?? path.join(here, "package"))));
