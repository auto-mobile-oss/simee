// Writes tar files as `recording_export {format: "bundle"}` does, and ones that it never would. tar.test.mjs holds it against
// a bundle that simee wrote.

const text = new TextEncoder();

/** A header. `fields` are bytes, or text, to put at an offset over what simee writes; the checksum is made after them. */
export function header(name, size, { type = "0", mtime = 0, prefix = "", fields = {}, sum } = {}) {
  const h = new Uint8Array(512);
  const put = (at, value) => h.set(typeof value === "string" ? text.encode(value) : value, at);
  const octal = (n, digits) => `${n.toString(8).padStart(digits, "0")}\0`;
  put(0, name);
  put(100, octal(type === "5" ? 0o700 : 0o600, 7));
  put(108, octal(0, 7));
  put(116, octal(0, 7));
  put(124, octal(size, 11));
  put(136, octal(mtime, 11));
  put(156, type);
  put(257, "ustar\x0000");
  put(345, prefix);
  for (const [at, value] of Object.entries(fields)) put(Number(at), value);
  h.fill(32, 148, 156);
  put(148, `${(sum ?? h.reduce((n, b) => n + b, 0)).toString(8).padStart(6, "0")}\0 `);
  return h;
}

/** `[name, bytes or text, how]` each: a tar file with its end, unless `end` is false. */
export function tar(files, { end = true } = {}) {
  const parts = files.flatMap(([name, content, how]) => {
    const bytes = typeof content === "string" ? text.encode(content) : content;
    return [header(name, bytes.length, how), bytes, new Uint8Array(-bytes.length & 511)];
  });
  return new Uint8Array(Buffer.concat([...parts, new Uint8Array(end ? 1024 : 0)]));
}

/** The files of a tar that is known to be good: `[name, bytes, mtime]`. */
export function untar(bytes) {
  const all = [];
  const field = (at, from, to) => Buffer.from(bytes.subarray(at + from, at + to)).toString().replace(/\0.*$/s, "");
  for (let at = 0; bytes[at]; ) {
    const size = parseInt(field(at, 124, 136), 8);
    all.push([field(at, 0, 100), bytes.slice(at + 512, at + 512 + size), parseInt(field(at, 136, 148), 8)]);
    at += 512 + Math.ceil(size / 512) * 512;
  }
  return all;
}
