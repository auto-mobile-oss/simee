// Serves one folder on 127.0.0.1 for the browser tests. A page needs an address of this kind: `navigator.gpu` exists only
// in a secure context, which a file or an empty page isn't.
import { promises as fs } from "node:fs";
import http from "node:http";
import path from "node:path";

const TYPES = {
  ".html": "text/html; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".json": "application/json",
  ".wasm": "application/wasm",
};

/**
 * Resolves to the server's address and a function that stops it. A path that leads out of `root` is a 404. `headers` go
 * with every answer. `answer(path, request)` may give another body, `{ status, body, headers }`, or a promise of one.
 */
export async function serve(root, { headers = {}, answer = () => undefined } = {}) {
  const real = await fs.realpath(root);
  const server = http.createServer(async (req, res) => {
    try {
      const name = decodeURIComponent(new URL(req.url, "http://localhost").pathname);
      const own = await answer(name, req);
      let body = own?.body;
      if (!own) {
        const file = await fs.realpath(path.join(real, name));
        if (!file.startsWith(real + path.sep)) throw new Error("outside the folder");
        body = await fs.readFile(file);
      }
      const type = TYPES[path.extname(name)] ?? "application/octet-stream";
      const all = { "Content-Type": type, "Cache-Control": "no-store", ...headers, ...own?.headers };
      const range = /^bytes=(\d+)-(\d*)$/.exec(req.headers.range ?? "");
      if (own?.status || !range) return void res.writeHead(own?.status ?? 200, all).end(body);
      const start = Number(range[1]);
      const end = Math.min(body.length, range[2] ? Number(range[2]) + 1 : Infinity);
      if (start >= end) return void res.writeHead(416, { ...all, "Content-Range": `bytes */${body.length}` }).end();
      res.writeHead(206, { ...all, "Content-Range": `bytes ${start}-${end - 1}/${body.length}` }).end(body.subarray(start, end));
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
