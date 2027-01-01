// The page that the browser tests open, bundled by Vite as a dashboard would bundle the player: the two wasm files become
// files of their own beside it.
import { createRequire } from "node:module";
import path from "node:path";
import { pathToFileURL } from "node:url";

const js = path.resolve(import.meta.dirname, "../../js");
const from = createRequire(path.join(js, "package.json"));
const packageOf = (name) => path.dirname(from.resolve(`${name}/package.json`));

export async function build(outDir) {
  const { build: bundle } = await import(pathToFileURL(path.join(packageOf("vite"), "dist/node/index.js")).href);
  await bundle({
    configFile: false,
    root: import.meta.dirname,
    base: "./",
    logLevel: "warn",
    resolve: {
      alias: {
        "@simee/player/react": path.join(js, "dist/react.js"),
        "@simee/player": path.join(js, "dist/index.js"),
        "react-dom": packageOf("react-dom"),
        react: packageOf("react"),
      },
    },
    build: { outDir, emptyOutDir: true, minify: false, target: "es2024", assetsInlineLimit: 0, modulePreload: false },
  });
}
