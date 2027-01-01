// Whether this machine's headless Chrome can draw with WebGPU, on a graphics card or in software: opens webgpu.html with
// each set of flags below and says what came back. `node player/test/webgpu.mjs` always exits 0, since the answer is what
// it is for. With `--require` it tries only software drawing, as CI's browser tests use it, and exits 1 unless that
// worked. In GitHub Actions the answer is also a notice and a table in the job's summary.
import { appendFileSync } from "node:fs";
import { launch } from "./chrome.mjs";
import { isMain } from "./main.mjs";
import { serve } from "./server.mjs";

const ADAPTER = ["--enable-unsafe-webgpu", "--use-webgpu-adapter=swiftshader"];
const VULKAN = ["--enable-features=Vulkan", "--use-vulkan=swiftshader", "--use-angle=swiftshader", "--enable-unsafe-swiftshader"];
/**
 * Software WebGPU: what a hosted runner, which has no graphics card, draws with (2026-12-31). On Linux all of Chrome's
 * graphics have to be SwiftShader's Vulkan: with the adapter's alone Chrome can make no canvas or video frame that both
 * WebGPU and the rest of the page reach, and ends the device.
 */
export const SOFTWARE = process.platform === "linux" ? [...ADAPTER, ...VULKAN] : ADAPTER;
const SETS = [
  ["no flags", []],
  ["SwiftShader for WebGPU", ADAPTER],
  ["SwiftShader for all graphics", [...ADAPTER, ...VULKAN]],
];

/** The page's answer as { works, said }. */
export function judge(answer) {
  if (answer.failed) return { works: false, said: `failed: ${answer.failed}` };
  if (answer.missing) return { works: false, said: `no ${answer.missing}` };
  const { adapter, inside, outside } = answer;
  const name = [adapter.vendor, adapter.architecture, adapter.model, adapter.description].filter(Boolean).join(" ") || "unnamed adapter";
  const works = String(inside) === "255,0,0,255" && String(outside) === "0,0,255,255";
  const drew = works ? "drew the triangle" : `drew the wrong colors (inside ${inside}, outside ${outside})`;
  return { works, said: `${drew} on ${name}${adapter.fallback ? " (fallback adapter)" : ""}` };
}

async function attempt(flags, url) {
  let chrome;
  try {
    chrome = await launch(flags);
    return { version: chrome.version, ...judge(await chrome.read(`${url}/webgpu.html`, "window.answer")) };
  } catch (e) {
    return { works: false, said: `not known: ${e.message}` };
  } finally {
    await chrome?.close();
  }
}

if (isMain(import.meta.url)) {
  const server = await serve(import.meta.dirname);
  const required = process.argv.includes("--require");
  const rows = [];
  for (const [name, flags] of SETS.filter(([, f]) => !required || String(f) === String(SOFTWARE))) rows.push({ name, flags, ...(await attempt(flags, server.url)) });
  await server.close();
  const first = rows.find((r) => r.works);
  const version = rows.find((r) => r.version)?.version ?? "Chrome";
  const verdict = first
    ? `WebGPU works in ${version} here with ${first.name}: ${first.said}`
    : `WebGPU isn't shown to work in ${version} here`;
  const cell = (s) => s.replaceAll("|", "\\|").replaceAll(/\s*\n\s*/g, " ").slice(0, 600);
  const table = ["| flags | works | what happened |", "|---|---|---|"]
    .concat(rows.map((r) => `| ${r.name}: \`${r.flags.join(" ") || "-"}\` | ${r.works ? "yes" : "no"} | ${cell(r.said)} |`))
    .join("\n");
  console.log(`${verdict}\n\n${table}`);
  if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, `### WebGPU in headless Chrome\n\n${verdict}\n\n${table}\n\n`);
  if (process.env.GITHUB_ACTIONS) console.log(`::notice title=WebGPU in headless Chrome::${verdict}`);
  if (!first && required) process.exitCode = 1;
}
