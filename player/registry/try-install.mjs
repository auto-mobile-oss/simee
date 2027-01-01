// Installs both items into empty projects with shadcn's own CLI, from a stand-in for its registry on this machine that has
// the example's components, and checks what the CLI made of them:
//   node player/registry/try-install.mjs <path to shadcn's dist/index.js>
// Not in CI, and no package here brings the CLI: `npm pack shadcn` and its dependencies come over the network. Once it is on
// the disk nothing more is fetched: the items' npm packages are left out, which the CLI would install.
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import path from "node:path";
import { item, registry } from "./build.mjs";

const cli = process.argv[2];
if (!cli || !existsSync(cli)) {
  console.error("usage: node player/registry/try-install.mjs <path to shadcn's dist/index.js>");
  process.exit(2);
}
const ui = path.resolve(import.meta.dirname, "../example/ui");
// Not the CLI's own names, so that a file with a fixed folder would be in the wrong place.
const ALIASES = { components: "@/widgets", ui: "@/widgets/kit", utils: "@/helpers/cn", lib: "@/helpers", hooks: "@/hooks" };
const STYLES = [["recording-player", "base-nova", "base"], ["recording-player-radix", "new-york", "radix"]];

async function install(name, style, flavor) {
  const project = mkdtempSync(path.join(tmpdir(), "player-install-"));
  const write = (file, text) => {
    mkdirSync(path.dirname(path.join(project, file)), { recursive: true });
    writeFileSync(path.join(project, file), typeof text === "string" ? text : JSON.stringify(text, null, 2));
  };
  const server = http.createServer((req, res) => {
    const wanted = /\/([a-z-]+)\.json/.exec(req.url)?.[1] ?? "";
    const file = path.join(ui, flavor, `${wanted}.tsx`);
    let body = null;
    if (req.url.includes("/colors/")) body = { inlineColors: { light: {}, dark: {} }, cssVars: {}, inlineColorsTemplate: "", cssVarsTemplate: "" };
    else if (wanted === "index") body = [];
    else if (existsSync(file)) {
      body = { name: wanted, type: "registry:ui", files: [{ path: `ui/${wanted}.tsx`, type: "registry:ui", content: readFileSync(file, "utf8") }] };
    }
    res.writeHead(body ? 200 : 404, { "Content-Type": "application/json" }).end(JSON.stringify(body ?? {}));
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  try {
    write("package.json", { name: "try", private: true, dependencies: { react: "19.0.0", tailwindcss: "4.1.0" } });
    write("tsconfig.json", { compilerOptions: { jsx: "react-jsx", baseUrl: ".", paths: { "@/*": ["./src/*"] } } });
    write("src/app.css", '@import "tailwindcss";\n');
    write("src/helpers/cn.ts", 'export const cn = (...all: string[]) => all.join(" ")\n');
    write("components.json", { style, rsc: false, tsx: true, tailwind: { config: "", css: "src/app.css", baseColor: "neutral", cssVariables: true }, aliases: ALIASES });
    const own = path.join(project, "item.json");
    writeFileSync(own, JSON.stringify({ ...item(name), dependencies: [] }));
    const env = { ...process.env, REGISTRY_URL: `http://127.0.0.1:${server.address().port}/r` };
    const code = await new Promise((done) => spawn(process.execPath, [cli, "add", own, "--yes", "--cwd", project], { env, stdio: ["ignore", "inherit", "inherit"] }).on("exit", done));

    const wrong = code === 0 ? [] : [`the CLI ended with ${code}`];
    const { files, registryDependencies } = registry().items.find((i) => i.name === name);
    const folder = path.join(project, "src/widgets/recording-player");
    const names = files.map((f) => path.basename(f.target)).sort();
    const there = existsSync(folder) ? readdirSync(folder).sort() : [];
    if (there.join() !== names.join()) wrong.push(`in the components' folder: ${there.join(", ") || "nothing"}`);
    for (const file of there) {
      const text = readFileSync(path.join(folder, file), "utf8");
      if (!text.includes("SPDX-License-Identifier: Apache-2.0")) wrong.push(`${file} has lost its license`);
      for (const [, from] of text.matchAll(/ from "([@.][^"]+)"$/gm)) {
        if (from.startsWith("@simee/")) continue;
        const at = from.startsWith("@/") ? path.join(project, "src", from.slice(2)) : path.join(folder, from);
        if (![".ts", ".tsx"].some((end) => existsSync(at + end))) wrong.push(`${file} imports ${from}, which isn't there`);
      }
    }
    for (const c of registryDependencies) if (!existsSync(path.join(project, `src/widgets/kit/${c}.tsx`))) wrong.push(`${c} wasn't installed`);
    console.log(wrong.length ? `${name} (${style}):\n  ${wrong.join("\n  ")}` : `${name} (${style}): ${there.length} files, ${registryDependencies.length} components, every import found`);
    return wrong.length === 0;
  } finally {
    server.close();
    server.closeAllConnections();
    rmSync(project, { recursive: true, force: true });
  }
}

let good = true;
for (const one of STYLES) good = (await install(...one)) && good;
process.exit(good ? 0 : 1);
