// The packed tarball in pages of somebody else's: player/consumer/ is copied out of the repository, gets the package from the
// tarball alone, and plays a committed recording from static files in the pinned Chrome. After player/build.sh:
//   CHROME_BIN=$(scripts/chrome-fetch.sh) node --test 'player/test/consumer/*.test.mjs'
// PLAYER_TARBALL names a tarball to test instead of packing one.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test, { after, before } from "node:test";
import { pack } from "../../pack.mjs";
import { launch } from "../chrome.mjs";
import { serve } from "../server.mjs";

const player = path.resolve(import.meta.dirname, "../..");
const recording = path.join(player, "../crates/sim-recording/testdata/recordings/v1/fold-duo");
const rows = JSON.parse(readFileSync(path.join(player, "test/corpus.json"), "utf8"))["fold-duo"].lanes;
const { name, version } = JSON.parse(readFileSync(path.join(player, "js/package.json"), "utf8"));
/** What docs/web-player.md tells a page to send, and nothing more. */
const CSP = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; style-src 'self'; base-uri 'none'; form-action 'none'";

let [work, app, installed, chrome] = [];
const run = (file, args, cwd) => execFileSync(file, args, { cwd, encoding: "utf8", stdio: ["ignore", "pipe", "inherit"] });

before(async () => {
  work = realpathSync(mkdtempSync(path.join(tmpdir(), "player-consumer-")));
  const tarball = process.env.PLAYER_TARBALL ? path.resolve(process.env.PLAYER_TARBALL) : pack(path.join(work, "packed"));
  app = path.join(work, "react");
  cpSync(path.join(player, "consumer/react"), app, { recursive: true, filter: (f) => !/[\\/](node_modules|dist)$/.test(f) });
  run("npm", ["ci", "--ignore-scripts"], app);
  run("npm", ["install", "--no-save", "--no-package-lock", "--ignore-scripts", tarball], app);
  installed = path.join(app, "node_modules", name);
  mkdirSync(path.join(app, "public/recordings"), { recursive: true });
  cpSync(recording, path.join(app, "public/recordings/fold-duo"), { recursive: true });
  chrome = await launch(process.env.CHROME_FLAGS?.split(" "));
}, { timeout: 300_000 });
after(async () => {
  await chrome?.close();
  if (work) rmSync(work, { recursive: true, force: true });
});

const filesIn = (folder) => readdirSync(folder, { recursive: true }).filter((f) => statSync(path.join(folder, f)).isFile()).map((f) => f.replaceAll("\\", "/")).sort();

test("the package holds the built files, its licenses and a README, and nothing else", (t) => {
  const files = filesIn(installed);
  for (const f of ["LICENSE", "README.md", "THIRD_PARTY_LICENSES.txt", "package.json", "dist/index.js", "dist/index.d.ts", "dist/react.js", "wasm/core/core_web_bg.wasm", "wasm/scene/scene_web_bg.wasm", "shadcn/recording-player.json", "shadcn/recording-player-radix.json"]) {
    assert.ok(files.includes(f), f);
  }
  for (const f of files) assert.match(f, /^(LICENSE|README\.md|THIRD_PARTY_LICENSES\.txt|package\.json|(dist|wasm)\/.*(\.js|\.d\.ts|\.wasm)|shadcn\/recording-player(-radix)?\.json)$/);
  const manifest = JSON.parse(readFileSync(path.join(installed, "package.json"), "utf8"));
  assert.equal(manifest.version, version);
  assert.match(readFileSync(path.join(installed, "THIRD_PARTY_LICENSES.txt"), "utf8"), /wasm-bindgen \d/);
  const sum = (ext) => files.filter((f) => f.endsWith(ext)).reduce((n, f) => n + statSync(path.join(installed, f)).size, 0);
  t.diagnostic(`unpacked bytes: ${[".wasm", ".js", ".d.ts", ".txt"].map((e) => `${e} ${sum(e)}`).join(", ")}`);
});

const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

/** In the page: opens, seeks to three times, plays. Returns what was on the screen. `player()` is the page's way to it. */
async function drive(player) {
  const CELLS = 19;
  const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
  const until = async (f) => {
    for (const end = performance.now() + 20_000; !f(); await sleep(20)) {
      if (performance.now() > end) throw new Error(`not so: ${f}, ${JSON.stringify(player()?.getState())}`);
    }
  };
  // The number that the recording's maker drew in each picture (crates/sim-recording/examples/make_corpus.rs).
  const numberIn = (canvas) => {
    const { width: w, height: h } = canvas;
    const size = Math.floor((w - 24) / CELLS / 2) * 2;
    const left = Math.floor((w - CELLS * size) / 4) * 2;
    const y = Math.floor((h - 48) / 2) * 2 + 8;
    const g = canvas.getContext("2d");
    return Array.from({ length: CELLS }, (_, i) => g.getImageData(left + (i + 0.5) * size, y, 1, 1).data[1]).slice(3).reduce((n, c) => n * 2 + (c > 127 ? 1 : 0), 0);
  };
  await until(() => player()?.getState().status === "ready");
  const p = player();
  // Flat, whatever this Chrome can do: the numbers are read from its canvases.
  await p.setView("2d");
  const seen = [];
  for (const t of [0, 3e9, 6e9]) {
    const { frameTNs } = await p.seek(t);
    seen.push([Math.round(frameTNs / (1e9 / 30)), numberIn([...p.stage.querySelectorAll("canvas")].find((c) => c.style.opacity === "1"))]);
  }
  await p.seek(0);
  p.setRate(4);
  p.play();
  await until(() => p.getState().tNs > 1e9);
  p.pause();
  return { seen, state: p.getState(), timeline: p.timeline.querySelectorAll("canvas").length, violations: window.violations };
}

/** Opens a page, drives it, and checks the frames and rows. */
async function plays(url, player) {
  const tab = await chrome.open("about:blank");
  try {
    await tab.send("Page.enable");
    await tab.send("Page.addScriptToEvaluateOnNewDocument", {
      source: `window.violations = [];
        document.addEventListener("securitypolicyviolation", (e) => violations.push(e.violatedDirective + " " + e.blockedURI));
        addEventListener("error", (e) => violations.push(e.message));
        addEventListener("unhandledrejection", (e) => violations.push(String(e.reason)));`,
    });
    await tab.send("Page.navigate", { url });
    await tab.read(`location.href !== "about:blank" && document.readyState === "complete" || undefined`);
    const got = await tab.read(`(${drive})(() => ${player})`, 60_000);
    assert.deepEqual(got.violations, []);
    assert.equal(got.state.error, null);
    const [[first, number]] = got.seen;
    for (const [frame, on] of got.seen) assert.equal(on - frame, number - first, `the picture at frame ${frame}`);
    assert.equal(new Set(got.seen.map(([, on]) => on)).size, 3);
    const counts = Object.fromEntries(got.state.lanes.map((l) => [l.name, l.count]));
    for (const [track, [count]] of Object.entries(rows)) assert.equal(counts[track], count, `rows of ${track}`);
    assert.ok(got.timeline > 0);
  } finally {
    await tab.close();
  }
}

/** What a page asked its server for, sorted into the page's own files and the recording's. */
async function served(root, f) {
  const asked = new Set();
  const server = await serve(root, { headers: { "Content-Security-Policy": CSP }, answer: (at) => void asked.add(at) });
  try {
    await f(server.url);
  } finally {
    await server.close();
  }
  asked.delete("/favicon.ico");
  return [...asked];
}

test("a Vite and React page type-checks, builds, and plays under a strict Content-Security-Policy", { timeout: 180_000 }, async () => {
  run("npm", ["run", "--silent", "check"], app);
  run("npm", ["run", "--silent", "build"], app);
  const asked = await served(path.join(app, "dist"), (url) => plays(`${url}/index.html`, "window.player"));
  for (const at of asked) assert.match(at, /^\/(index\.html|assets\/[\w.-]+|recordings\/fold-duo\/.+)$/);
});

test("the same page plays from Vite's development server", { timeout: 180_000 }, async () => {
  const vite = spawn(process.execPath, [path.join(app, "node_modules/vite/bin/vite.js"), "--host", "127.0.0.1", "--port", "0"], { cwd: app, stdio: ["ignore", "pipe", "inherit"] });
  const gone = new Promise((done) => vite.once("exit", done));
  try {
    let said = "";
    vite.stdout.setEncoding("utf8").on("data", (s) => (said += s));
    let url;
    for (let i = 0; !url; i++) {
      assert.ok(i < 300 && vite.exitCode === null, `Vite doesn't start: ${said}`);
      await sleep(100);
      url = /http:\/\/127\.0\.0\.1:\d+/.exec(said.replace(/\x1b\[[\d;]*m/g, ""))?.[0];
    }
    await plays(`${url}/`, "window.player");
  } finally {
    vite.kill();
    await gone;
  }
});

test("a page with the element, no React and no bundler plays under the same policy", { timeout: 120_000 }, async () => {
  const site = path.join(work, "element");
  cpSync(path.join(player, "consumer/element"), site, { recursive: true });
  cpSync(installed, path.join(site, "simee-player"), { recursive: true });
  cpSync(recording, path.join(site, "recordings/fold-duo"), { recursive: true });
  const asked = await served(site, (url) => plays(`${url}/index.html`, `document.querySelector("simee-player")?.player`));
  for (const at of asked) assert.match(at, /^\/(index\.html|page\.(js|css)|simee-player\/(dist|wasm)\/.+|recordings\/fold-duo\/.+)$/);
  assert.ok(existsSync(path.join(site, "simee-player/dist/index.js")));
});
