// Builds the example into a folder: node player/example/build.mjs <folder> [base|radix]. It needs player/build.sh first.
import { FLAVORS, load } from "./packages.mjs";
import { config } from "./vite.config.mjs";

export async function build(outDir, flavor = FLAVORS[0]) {
  const { build: bundle } = await load("vite", "dist/node/index.js");
  const own = config(flavor);
  await bundle({ ...own, configFile: false, logLevel: "warn", build: { ...own.build, outDir } });
}

if (import.meta.main) await build(...process.argv.slice(2));
