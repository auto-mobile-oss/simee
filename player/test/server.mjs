// Serves one folder on 127.0.0.1 for the browser tests. A page needs an address of this kind: `navigator.gpu` exists only
// in a secure context, which a file or an empty page isn't.
import { promises as fs } from "node:fs";
import http from "node:http";
import path from "node:path";

const TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".json": "application/json",
  ".wasm": "application/wasm",
};

/** Resolves to the server's address and a function that stops it. A path that leads out of `root` is a 404. */
export async function serve(root) {
  const real = await fs.realpath(root);
  const server = http.createServer(async (req, res) => {
    try {
      const name = decodeURIComponent(new URL(req.url, "http://localhost").pathname);
      const file = await fs.realpath(path.join(real, name));
      if (!file.startsWith(real + path.sep)) throw new Error("outside the folder");
      const body = await fs.readFile(file);
      res.writeHead(200, { "Content-Type": TYPES[path.extname(file)] ?? "application/octet-stream", "Cache-Control": "no-store" });
      res.end(body);
    } catch {
      res.writeHead(404).end();
    }
  });
  await new Promise((done, fail) => server.once("error", fail).listen(0, "127.0.0.1", done));
  return {
    url: `http://127.0.0.1:${server.address().port}`,
    close: () => new Promise((done) => server.close(done).closeAllConnections()),
  };
}
