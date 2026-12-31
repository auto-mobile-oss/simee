// The gzipped size of what a page downloads, against player/size.json's limits: `node player/test/size.mjs [group...]`.
// Exits 1 over a limit, when a group matches no file, and for a shipped .js or .wasm file that no group counts. In GitHub Actions the table also goes to the job's summary.
import { appendFileSync, globSync, readFileSync } from "node:fs";
import path from "node:path";
import { gzipSync } from "node:zlib";
import { isMain } from "./main.mjs";

/** Each group's file count, bytes and gzipped bytes; a pattern that matches nothing is an error. */
export function measure(root, limits) {
  return Object.entries(limits).map(([group, { max, files }]) => {
    if (!Number.isSafeInteger(max) || max <= 0) throw new Error(`${group}: max is ${JSON.stringify(max)}, not a positive whole number`);
    let raw = 0;
    let gzip = 0;
    let count = 0;
    for (const pattern of files) {
      const found = globSync(pattern, { cwd: root }).sort();
      if (!found.length) throw new Error(`${group}: no file matches ${pattern}`);
      for (const f of found) {
        const bytes = readFileSync(path.join(root, f));
        raw += bytes.length;
        gzip += gzipSync(bytes, { level: 9 }).length;
        count += 1;
      }
    }
    return { group, count, raw, gzip, max, over: gzip > max };
  });
}

/** The .js and .wasm files the package ships (js/wasm, js/dist) that no group counts. */
export function uncounted(root, limits) {
  const counted = new Set(Object.values(limits).flatMap(({ files }) => files.flatMap((p) => globSync(p, { cwd: root }))));
  return globSync("js/{wasm,dist}/**/*.{js,wasm}", { cwd: root }).filter((f) => !counted.has(f)).sort();
}

export function table(rows) {
  const line = (r) => `| ${r.group} | ${r.count} | ${r.raw} | ${r.gzip} | ${r.max} | ${r.over ? "too large" : "ok"} |`;
  return ["| part | files | bytes | gzip | limit | |", "|---|---|---|---|---|---|", ...rows.map(line)].join("\n");
}

if (isMain(import.meta.url)) {
  const root = path.resolve(import.meta.dirname, "..");
  const { limits } = JSON.parse(readFileSync(path.join(root, "size.json"), "utf8"));
  const wanted = process.argv.slice(2);
  const unknown = wanted.filter((g) => !limits[g]);
  if (unknown.length) throw new Error(`size.json has no ${unknown.join(", ")}`);
  const rows = measure(root, wanted.length ? Object.fromEntries(wanted.map((g) => [g, limits[g]])) : limits);
  console.log(table(rows));
  if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, `### Player download size\n\n${table(rows)}\n\n`);
  const over = rows.filter((r) => r.over);
  for (const r of over) console.error(`player: ${r.group} is ${r.gzip} bytes gzipped, over size.json's ${r.max}`);
  const missed = uncounted(root, limits);
  for (const f of missed) console.error(`player: ${f} ships, and no group of size.json counts it`);
  if (over.length || missed.length) process.exitCode = 1;
}
