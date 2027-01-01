// A headless Chrome over its debugging protocol, with Node's own WebSocket: no package needed. $CHROME_BIN names it, which
// scripts/chrome-fetch.sh prints and CI's `chrome` action sets. It gets a profile folder of its own and is stopped
// through the process that started it, never by name.
import { spawn } from "node:child_process";
import { promises as fs } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const FLAGS = [
  "--headless=new",
  "--remote-debugging-port=0",
  // As crates/sim-whep-tests: Ubuntu 24.04 forbids the namespaces the sandbox needs. Only this folder's pages are opened.
  "--no-sandbox",
  "--no-first-run",
  "--no-default-browser-check",
  "--use-mock-keychain",
  "--password-store=basic",
  "--disable-sync",
  "--disable-background-networking",
  "--disable-component-update",
  "--disable-default-apps",
  "--disable-extensions",
  "--window-size=1280,720",
];

/** Starts Chrome; `flags` are added to the usual ones. */
export async function launch(flags = [], bin = process.env.CHROME_BIN) {
  if (!bin) throw new Error("CHROME_BIN isn't set: export CHROME_BIN=$(scripts/chrome-fetch.sh)");
  const profile = await fs.mkdtemp(path.join(tmpdir(), "player-chrome-"));
  const child = spawn(bin, [...FLAGS, ...flags, `--user-data-dir=${profile}`, "about:blank"], { stdio: ["ignore", "ignore", "pipe"] });
  let stderr = "";
  child.stderr.setEncoding("utf8").on("data", (s) => (stderr = (stderr + s).slice(-8000)));
  let exited = false;
  const gone = new Promise((done) => {
    for (const event of ["exit", "error"]) child.once(event, () => done((exited = true)));
  });
  let ws;
  const close = async () => {
    ws?.close();
    for (const signal of ["SIGTERM", "SIGKILL"]) {
      if (exited) break;
      child.kill(signal);
      let timer;
      await Promise.race([gone, new Promise((done) => (timer = setTimeout(done, 3000)))]);
      clearTimeout(timer);
    }
    await fs.rm(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  };
  try {
    let port;
    for (const end = Date.now() + 30_000; !port?.includes("\n"); await sleep(100)) {
      if (exited || Date.now() > end) throw new Error(`Chrome didn't open its debugging port\n${stderr}`);
      port = await fs.readFile(path.join(profile, "DevToolsActivePort"), "utf8").catch(() => undefined);
    }
    const [number, address] = port.trim().split("\n");
    ws = new WebSocket(`ws://127.0.0.1:${number}${address}`);
    await new Promise((done, fail) => {
      ws.onopen = done;
      ws.onerror = () => fail(new Error("no connection to Chrome"));
    });
  } catch (e) {
    await close();
    throw e;
  }

  let last = 0;
  const calls = new Map();
  ws.onmessage = ({ data }) => {
    const m = JSON.parse(data);
    const call = calls.get(m.id);
    if (!call) return;
    calls.delete(m.id);
    if (m.error) call.fail(new Error(`${call.method}: ${m.error.message}`));
    else call.done(m.result);
  };
  ws.onclose = () => {
    for (const c of calls.values()) c.fail(new Error(`${c.method}: Chrome went away\n${stderr}`));
    calls.clear();
  };
  const send = (method, params = {}, sessionId) =>
    new Promise((done, fail) => {
      if (ws.readyState !== WebSocket.OPEN) return fail(new Error(`${method}: Chrome went away\n${stderr}`));
      calls.set(++last, { done, fail, method });
      ws.send(JSON.stringify({ id: last, method, params, sessionId }));
    });

  /**
   * Opens an address in a tab of its own: `read` waits until an expression (a promise is awaited) has a value there, and
   * `send` calls the debugging protocol. Nothing turns the network log on: it would keep every body in the page's memory.
   */
  async function open(url) {
    const { targetId } = await send("Target.createTarget", { url });
    const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
    async function read(expression, ms = 30_000) {
      let timer;
      const late = new Promise((_, fail) => {
        timer = setTimeout(() => fail(new Error(`${url}: no answer after ${ms} ms`)), ms);
      });
      try {
        for (;;) {
          const answer = send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }, sessionId);
          const r = await Promise.race([answer, late]);
          if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text);
          if (r.result.value !== undefined && r.result.value !== null) return r.result.value;
          await Promise.race([sleep(50), late]);
        }
      } finally {
        // A timer that is left running keeps Node alive after the last test.
        clearTimeout(timer);
      }
    }
    const shut = () => send("Target.closeTarget", { targetId }).catch(() => {});
    return { read, close: shut, send: (method, params) => send(method, params, sessionId) };
  }

  /** The value of an expression in a tab that is open only as long. */
  async function read(url, expression, ms) {
    const page = await open(url);
    try {
      return await page.read(expression, ms);
    } finally {
      void page.close();
    }
  }
  return { open, read, close, stderr: () => stderr, version: (await send("Browser.getVersion")).product };
}
