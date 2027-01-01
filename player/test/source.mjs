// Lets a test import `js/src/*.ts` as it is: Node takes the types off, and this finds `x.ts` for an import of `./x.js`, which
// is what tsc wants written. No package and no build needed.
import { existsSync } from "node:fs";
import { registerHooks } from "node:module";
import { fileURLToPath } from "node:url";

registerHooks({
  resolve(name, context, next) {
    if (/^\.\.?\/.*\.js$/.test(name) && context.parentURL?.includes("/player/js/src/")) {
      const source = new URL(name.replace(/\.js$/, ".ts"), context.parentURL);
      if (existsSync(fileURLToPath(source))) return next(source.href, context);
    }
    return next(name, context);
  },
});

/** A module of the package's source. */
export const source = (name) => import(new URL(`../js/src/${name}.ts`, import.meta.url).href);
