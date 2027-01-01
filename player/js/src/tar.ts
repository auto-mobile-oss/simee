// A bundle, the tar that `recording_export {format: "bundle"}` writes, as the source of a recording's files. Its headers are
// found by going from one to the next, no further than the files asked for; the video stays where it is until it plays.
import { PlayerError } from "./errors.js";
import { Files, folderSource, MAX_UNRANGED_BYTES } from "./files.js";
import type { PlayerOptions, RecordingSource } from "./types.js";

/** A header, and what every file is filled up to. */
const BLOCK_BYTES = 512;
/** As `Files` reads: the headers in one of its blocks cost one request. */
const LOOK_BYTES = 64 << 10;
/** A file is handed on in pieces of this size. */
const PIECE_BYTES = 1 << 20;
/** `Files` keeps the files themselves: here it is the blocks with the headers, and what was just read. */
const KEEP_BYTES = 16 << 20;
const MAX_ENTRIES = 100_000;
/** What `Files` calls the tar in its errors. */
const NAME = "the bundle";

/** Where the files of `src` come from. */
export function sourceOf({ src, bundle, fetch }: PlayerOptions): RecordingSource {
  if (typeof src === "string") return bundle ? bundleSource(src, fetch) : folderSource(src, fetch);
  // Not `instanceof Blob`: one from another frame is a Blob too.
  return "read" in src ? src : bundleSource(src);
}

/** The files of a bundle at an address, or of one that a person picked or dropped. `o` is for the tests. */
export function bundleSource(src: string | Blob, ask?: typeof fetch, o: ConstructorParameters<typeof Files>[1] = {}): RecordingSource {
  let cache: RequestCache = "default";
  const raw: RecordingSource = {
    async read(_, range, signal) {
      if (typeof src !== "string") return slice(src, range!);
      const r = await (ask ?? fetch)(src, { signal, headers: { Range: `bytes=${range!.start}-${range!.end - 1}` }, cache });
      if (r.status === 200 && Number(r.headers.get("Content-Length")) > MAX_UNRANGED_BYTES) {
        void r.body?.cancel();
        throw new PlayerError("limit", `${NAME}: its host sends no byte ranges, and it is over the ${MAX_UNRANGED_BYTES >> 20} MiB that are read whole`);
      }
      return r;
    },
  };
  const open = () => new Bundle(new Files(raw, { keep: KEEP_BYTES, ...o }));
  let now = open();
  return {
    async read(path, range, signal) {
      const own = now;
      try {
        return await own.read(path, range, signal);
      } catch (e) {
        if (!(e instanceof PlayerError)) throw e;
        if (e.code === "changed" && own === now) {
          // Another tar is there: its files lie elsewhere.
          cache = "no-cache";
          now = open();
        }
        // A new one: `Files` has asked again already, and whoever reads from this needn't.
        throw new PlayerError(e.code, e.message, e);
      }
    },
  };
}

function slice(blob: Blob, { start, end }: { start: number; end: number }): Response {
  const to = Math.min(end, blob.size);
  return start < to ? part(blob.slice(start, to), start, to, blob.size) : none(blob.size);
}

const part = (body: BodyInit, start: number, end: number, total: number) =>
  new Response(body, { status: 206, headers: { "Content-Range": `bytes ${start}-${end - 1}/${total}` } });
const none = (total: number) => new Response(null, { status: 416, headers: { "Content-Range": `bytes */${total}` } });
const bad = (why: string) => new PlayerError("format", `${NAME}: ${why}`);

/** One tar, as long as it stays the same. */
class Bundle {
  readonly #files: Files;
  /** By the path in the recording. Of two with one name the first counts. */
  readonly #found = new Map<string, { start: number; size: number }>();
  /** Where the next header is. */
  #at = 0;
  #entries = 0;
  /** The folder that everything is in: the recording's id. */
  #top: string | undefined;
  /** Why no more files will be found. */
  #over: PlayerError | null = null;

  constructor(files: Files) {
    this.#files = files;
  }

  async read(path: string, range: { start: number; end: number } | null, signal: AbortSignal): Promise<Response> {
    const { start, size } = await this.#find(path, signal);
    const from = range?.start ?? 0;
    const to = Math.min(range?.end ?? size, size);
    if (from >= to) return range ? none(size) : new Response(null);
    const stop = new AbortController();
    const either = AbortSignal.any([signal, stop.signal]);
    let at = from;
    const next = async () => {
      const { bytes } = await this.#files.read(NAME, start + at, start + Math.min(at + PIECE_BYTES, to), either);
      at += bytes.length;
      return bytes;
    };
    // Here, so that its failure is this call's.
    let first: Uint8Array | undefined = await next();
    const body = new ReadableStream<Uint8Array<ArrayBuffer>>({
      async pull(c) {
        c.enqueue((first ?? (await next())) as Uint8Array<ArrayBuffer>);
        first = undefined;
        if (at >= to) c.close();
      },
      cancel: () => stop.abort(),
    });
    return range ? part(body, from, to, size) : new Response(body);
  }

  async #find(path: string, signal: AbortSignal): Promise<{ start: number; size: number }> {
    for (;;) {
      const found = this.#found.get(path);
      if (found) return found;
      if (this.#over) throw this.#over.code === "missing" ? new PlayerError("missing", `${path}: not in the bundle`) : this.#over;
      const at = this.#at;
      const { bytes, total } = await this.#files.read(NAME, at, (Math.floor(at / LOOK_BYTES) + 1) * LOOK_BYTES, signal).catch((e: unknown) => {
        // It was there: a file in it isn't one that the recording never had.
        throw at > 0 && e instanceof PlayerError && e.code === "missing" ? new PlayerError("fetch", e.message) : e;
      });
      // Several may have waited for the same bytes.
      if (at === this.#at) this.#take(bytes, total);
    }
  }

  /** The headers in `bytes`, which begin at the next one. */
  #take(bytes: Uint8Array, total: number) {
    const base = this.#at;
    try {
      do this.#header(bytes.subarray(this.#at - base, this.#at - base + BLOCK_BYTES), total);
      while (!this.#over && this.#at - base < bytes.length);
    } catch (e) {
      this.#over = e as PlayerError;
    }
  }

  #header(h: Uint8Array, total: number) {
    if (h.length < BLOCK_BYTES) throw bad("it ends too early: it was cut off");
    if (h.every((b) => b === 0)) {
      this.#over = new PlayerError("missing", "");
      return;
    }
    const sum = h.reduce((n, b, i) => n + (i >= 148 && i < 156 ? 32 : b), 0);
    if (octal(h, 148, 156) !== sum || text(h, 257, 262) !== "ustar") {
      if (this.#at > 0) throw bad(`it is damaged at byte ${this.#at}`);
      throw bad(h[0] === 0x1f && h[1] === 0x8b ? "it is compressed; unpack the .gz first" : "it isn't a tar file");
    }
    if (++this.#entries > MAX_ENTRIES) throw new PlayerError("limit", `${NAME}: it has more than ${MAX_ENTRIES} files`);
    const [name, prefix] = [text(h, 0, 100), text(h, 345, 500)];
    const path = prefix ? `${prefix}/${name}` : name;
    const type = h[156] || 0x30;
    const folder = type === 0x35;
    // simee writes files and folders. A link, or a header that changes the next one, is some other program's.
    if (!folder && type !== 0x30) throw bad(`${path}: an entry of type ${String.fromCharCode(type)}, which simee writes none of`);
    const parts = (folder && path.endsWith("/") ? path.slice(0, -1) : path).split("/");
    this.#top ??= parts[0];
    if (parts.some((p) => p === "" || p === "." || p === "..") || parts[0] !== this.#top || (!folder && parts.length < 2)) {
      throw bad(`${path}: not a path inside the recording's folder`);
    }
    const size = octal(h, 124, 136);
    const start = this.#at + BLOCK_BYTES;
    if (size === undefined || (folder && size > 0)) throw bad(`${path}: its size can't be read`);
    if (start + size > total) throw bad(`${path} goes on past the end: the bundle was cut off`);
    const inside = parts.slice(1).join("/");
    if (!folder && !this.#found.has(inside)) this.#found.set(inside, { start, size });
    this.#at = start + Math.ceil(size / BLOCK_BYTES) * BLOCK_BYTES;
  }
}

const utf8 = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });

/** A field up to its first zero byte. */
function text(h: Uint8Array, from: number, to: number): string {
  const end = h.indexOf(0, from);
  try {
    return utf8.decode(h.subarray(from, end < 0 ? to : Math.min(end, to)));
  } catch {
    throw bad("a name in it isn't UTF-8");
  }
}

/** A field's number; undefined for anything but octal digits, a negative or a binary number among it. */
function octal(h: Uint8Array, from: number, to: number): number | undefined {
  const digits = /^ *([0-7]+)[ \0]*$/.exec(String.fromCharCode(...h.subarray(from, to)))?.[1];
  return digits === undefined ? undefined : Number.parseInt(digits, 8);
}
