// `npm run example` in player/js serves this page, after player/build.sh, with shadcn's components on Base UI, or with
// PARTS_UI=radix on Radix. The recordings are the committed ones.
import path from "node:path";
import { alias, FLAVORS, load } from "./packages.mjs";

const here = import.meta.dirname;
const [{ default: react }, { default: tailwind }] = await Promise.all([load("@vitejs/plugin-react", "dist/index.js"), load("@tailwindcss/vite", "dist/index.mjs")]);

export const config = (flavor) => ({
  root: here,
  base: "./",
  publicDir: path.resolve(here, "../../crates/sim-recording/testdata/recordings"),
  cacheDir: path.resolve(here, "../js/node_modules/.vite-example"),
  plugins: [react(), tailwind()],
  resolve: { alias: alias(flavor) },
  server: { host: "127.0.0.1", fs: { allow: [path.resolve(here, "..")] } },
  build: { target: "es2024", emptyOutDir: true, assetsInlineLimit: 0, modulePreload: false, chunkSizeWarningLimit: 1000 },
});

const flavor = process.env.PARTS_UI ?? FLAVORS[0];
if (!FLAVORS.includes(flavor)) throw new Error(`PARTS_UI is one of ${FLAVORS.join(", ")}, not ${flavor}`);
export default config(flavor);
