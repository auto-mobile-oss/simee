// Builds the example into a folder: node player/example/build.mjs <folder>. It needs player/build.sh first.
import { load } from "./packages.mjs";
import config from "./vite.config.mjs";

export async function build(outDir) {
  const { build: bundle } = await load("vite", "dist/node/index.js");
  await bundle({ ...config, configFile: false, logLevel: "warn", build: { ...config.build, outDir } });
}

if (import.meta.main) await build(process.argv[2]);
