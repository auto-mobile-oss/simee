// The example has no packages of its own: it is built with the ones of player/js, whose lock file pins them.
import { createRequire } from "node:module";
import path from "node:path";
import { pathToFileURL } from "node:url";

export const js = path.resolve(import.meta.dirname, "../js");
const from = createRequire(path.join(js, "package.json"));
const manifest = from("./package.json");

export const packageOf = (name) => path.join(js, "node_modules", name);

/** Imports a package's entry by its path in it. */
export const load = (name, entry) => import(pathToFileURL(path.join(packageOf(name), entry)).href);

/** shadcn's two kinds of styles, its default first. `ui/` has the components of each, and the parts one file for each. */
export const FLAVORS = ["base", "radix"];

/** Where the bundler finds what the sources import. */
export const alias = (flavor) => [
  { find: /^@simee\/player\/react$/, replacement: path.join(js, "dist/react.js") },
  { find: /^@simee\/player$/, replacement: path.join(js, "dist/index.js") },
  { find: /^tailwindcss$/, replacement: path.join(packageOf("tailwindcss"), "index.css") },
  ...Object.keys(manifest.devDependencies)
    .filter((name) => name !== "tailwindcss")
    .map((name) => ({ find: new RegExp(`^${name}(?=/|$)`), replacement: packageOf(name) })),
  { find: /^\.\/recording-ui$/, replacement: path.resolve(import.meta.dirname, `../registry/recording-ui/${flavor}/recording-ui.tsx`) },
  { find: /^@\/components\/ui\//, replacement: `${path.join(import.meta.dirname, "ui", flavor)}/` },
  { find: /^@\/components\/recording-player\//, replacement: `${path.resolve(import.meta.dirname, "../registry/recording-player")}/` },
  { find: /^@\//, replacement: `${path.join(import.meta.dirname, "app")}/` },
];
