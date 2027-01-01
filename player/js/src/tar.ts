// A bundle, the tar that `recording_export {format: "bundle"}` writes, as the source of a recording's files. Its headers are
// found by going from one to the next, no further than the files asked for; the video stays where it is until it plays. Over
// the segments it jumps: their index says how long each is, and the header of each is checked when the segment is read.
import { PlayerError } from "./errors.js";
import { Files, folderSource, MAX_UNRANGED_BYTES, OWN } from "./files.js";
import type { PlayerOptions, RecordingSource } from "./types.js";

/** A header, and what every file is filled up to. */
const BLOCK_BYTES = 512;
/** What is read for a header after a large file, and the unit of the requests. */
const HOP_BYTES = 4 << 10;
/** What is read for the headers of small files, which come one after the other. */
const LOOK_BYTES = 64 << 10;
/** A file is handed on in pieces of this size. */
const PIECE_BYTES = 1 << 20;
/** The reader's own `Files` keeps the recording's: here it is the headers, and what was just read. */
const KEEP_BYTES = 16 << 20;
const MAX_ENTRIES = 100_000;
/** Over a day of segments of 2 s. */
const MAX_INDEX_BYTES = 8 << 20;
/** An index with more of them is no index. */
const MAX_BAD_LINES = 4;
/** A jump goes as far as the index is right, and another begins after a segment that was lost. */
const MAX_JUMPS = 20;
/** What `Files` calls the tar in its errors. */
const NAME = "the bundle";

/** Where the files of `src` come from. */
export function sourceOf({ src, bundle, fetch }: PlayerOptions): RecordingSource {
  if (typeof src === "string") return bundle ? bundleSource(src, fetch) : folderSource(src, fetch);
  // Not `instanceof Blob`: one from another frame is a Blob too.
  return "read" in src ? src : bundleSource(src);
}

/** The files of a bundle at an address, or of one that a person picked or dropped. `o` is for the tests. */
export function bundleSource(src: string | Blob, ask?: typeof fetch, o: ConstructorParameters<typeof Files>[1] = {}): RecordingSource & { [OWN]: () => void } {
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
  let count = 0;
  const open = () => {
    const files = new Files(raw, { keep: KEEP_BYTES, block: HOP_BYTES, ...o });
    const bundle: Bundle = new Bundle(files, `"${++count}"`, () => {
      // Another tar is there: its files lie elsewhere. Whoever still reads this one hears the same.
      if (bundle !== now) return;
      cache = "no-cache";
      [now, close] = open();
    });
    return [bundle, () => files.dispose()] as const;
  };
  let [now, close] = open();
  return { read: (path, range, signal) => now.read(path, range, signal), [OWN]: () => close() };
}

function slice(blob: Blob, { start, end }: { start: number; end: number }): Response {
  const to = Math.min(end, blob.size);
  return start < to ? part(blob.slice(start, to), start, to, blob.size) : none(blob.size);
}

const part = (body: BodyInit, start: number, end: number, total: number, tag = {}) =>
  new Response(body, { status: 206, headers: { "Content-Range": `bytes ${start}-${end - 1}/${total}`, ...tag } });
const none = (total: number, tag = {}) => new Response(null, { status: 416, headers: { "Content-Range": `bytes */${total}`, ...tag } });
const bad = (why: string) => new PlayerError("format", `${NAME}: ${why}`);

/** What a header says; `path` is the one in the recording. */
interface Entry { top: string; path: string; folder: boolean; size: number }
/** Where a header should be, from the sizes in an index. */
interface Guess { path: string; at: number; size: number }

/** One tar, as long as it stays the same. */
class Bundle {
  readonly #files: Files;
  /** Each tar at the address has its own, so that nobody puts a file together from two. */
  readonly #tag: { ETag: string };
  readonly #changed: () => void;
  /** By the path in the recording. Of two with one name the first counts. */
  readonly #found = new Map<string, { start: number; size: number }>();
  /** Segments that were jumped over, by their paths. */
  readonly #guessed = new Map<string, Guess>();
  /** Where the next header is. */
  #at = 0;
  #look = LOOK_BYTES;
  #entries = 0;
  /** The folder that everything is in: the recording's id. */
  #top: string | undefined;
  /** Why no more files will be found. */
  #over: PlayerError | null = null;
  /** What each folder's index says, read once. */
  readonly #sizes = new Map<string, [number, number][]>();
  #jumping: Promise<void> | null = null;
  #jumps = 0;
  /** Where the first jump began. */
  #sure = { at: 0, entries: 0 };

  constructor(files: Files, tag: string, changed: () => void) {
    [this.#files, this.#tag, this.#changed] = [files, { ETag: tag }, changed];
  }

  async read(path: string, range: { start: number; end: number } | null, signal: AbortSignal): Promise<Response> {
    const { start, size } = await this.#find(path, signal);
    const from = range?.start ?? 0;
    const to = Math.min(range?.end ?? size, size);
    if (from >= to) return range ? none(size, this.#tag) : new Response(null, { headers: this.#tag });
    const stop = new AbortController();
    const either = AbortSignal.any([signal, stop.signal]);
    let at = from;
    const next = async () => {
      const { bytes } = await this.#bytes(start + at, start + Math.min(at + PIECE_BYTES, to), either);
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
    return range ? part(body, from, to, size, this.#tag) : new Response(body, { headers: this.#tag });
  }

  async #bytes(start: number, end: number, signal?: AbortSignal) {
    try {
      return await this.#files.read(NAME, start, end, signal);
    } catch (e) {
      if (!(e instanceof PlayerError)) throw e;
      if (e.code === "changed") this.#changed();
      // A new one: `Files` has asked again already, and whoever reads from this needn't. And once the tar was there, a file
      // in it isn't one that the recording never had.
      throw new PlayerError(e.code === "missing" && this.#at > 0 ? "fetch" : e.code, e.message, e);
    }
  }

  async #find(path: string, signal: AbortSignal): Promise<{ start: number; size: number }> {
    for (;;) {
      const found = this.#found.get(path);
      if (found) return found;
      const guess = this.#guessed.get(path);
      if (guess) {
        // With the file's first piece, which is asked for next.
        const { bytes } = await this.#bytes(guess.at, guess.at + BLOCK_BYTES + Math.min(guess.size, PIECE_BYTES), signal);
        // Another reader may have found out meanwhile.
        if (this.#guessed.get(path) !== guess) continue;
        if (this.#holds(guess, bytes)) {
          this.#guessed.delete(path);
          this.#found.set(path, { start: guess.at + BLOCK_BYTES, size: guess.size });
        } else this.#back();
        continue;
      }
      if (this.#jumping) {
        await this.#jumping;
        continue;
      }
      if (this.#over) throw this.#over.code === "missing" ? new PlayerError("missing", `${path}: not in the bundle`) : this.#over;
      const at = this.#at;
      const { bytes, total } = await this.#bytes(at, (Math.floor(at / HOP_BYTES) + 1) * HOP_BYTES + this.#look - HOP_BYTES, signal);
      // Several may have waited for the same bytes.
      if (at === this.#at && !this.#jumping) this.#take(bytes, total);
    }
  }

  // ----- over the segments

  /** Goes on behind segment `seq` of `folder`, whose header was read: behind all that the index has, if it is right. */
  async #jump(folder: string, seq: number, total: number): Promise<void> {
    const from = this.#at;
    let known = this.#sizes.get(folder);
    if (!known) {
      const index = this.#found.get(`${folder}/index.jsonl`);
      if (!index || index.size > MAX_INDEX_BYTES) return;
      known = sizes(folder, (await this.#bytes(index.start, index.start + index.size)).bytes);
      this.#sizes.set(folder, known);
    }
    const all: Guess[] = [];
    let at = from;
    for (const [n, size] of known) {
      if (n <= seq) continue;
      all.push({ path: segment(folder, n), at, size });
      at = after(at, size);
    }
    if (all.length === 0 || this.#entries + all.length > MAX_ENTRIES) return;
    // Whether one of them is where it should be: then those before it are, or there is another file in the place of one,
    // which shows when that is read. Zeros or some header behind the last say nothing: silence is zeros.
    const right = async ({ path, at, size }: Guess) =>
      at + BLOCK_BYTES + size <= total && this.#holds({ path, at, size }, (await this.#bytes(at, at + BLOCK_BYTES)).bytes);
    let low = (await right(all[all.length - 1])) ? all.length : 0;
    // Else as far as the first one that is missing.
    for (let high = all.length - 1; low < high; ) {
      const middle = (low + high + 1) >> 1;
      if (await right(all[middle - 1])) low = middle;
      else high = middle - 1;
    }
    // Meanwhile an earlier jump may have turned out wrong.
    if (low === 0 || this.#at !== from) return;
    if (this.#guessed.size === 0) this.#sure = { at: this.#at, entries: this.#entries };
    for (const g of all.slice(0, low)) if (!this.#found.has(g.path)) this.#guessed.set(g.path, g);
    this.#entries += low;
    this.#at = all[low]?.at ?? at;
  }

  #holds({ path, size }: Guess, bytes: Uint8Array): boolean {
    const h = bytes.subarray(0, BLOCK_BYTES);
    if (!isHeader(h)) return false;
    try {
      const e = read(h);
      return e.top === this.#top && e.path === path && e.size === size && !e.folder;
    } catch {
      return false;
    }
  }

  /** The index was wrong after all: from the first jump on it goes from header to header. */
  #back() {
    this.#guessed.clear();
    [this.#jumps, this.#at, this.#entries, this.#over] = [MAX_JUMPS, this.#sure.at, this.#sure.entries, null];
  }

  // ----- from header to header

  /** The headers in `bytes`, which begin at the next one. */
  #take(bytes: Uint8Array, total: number) {
    const base = this.#at;
    try {
      do this.#header(bytes.subarray(this.#at - base, this.#at - base + BLOCK_BYTES), total);
      while (!this.#over && !this.#jumping && this.#at - base < bytes.length);
    } catch (e) {
      this.#over = e as PlayerError;
    }
    this.#look = this.#at - base > bytes.length + LOOK_BYTES ? HOP_BYTES : LOOK_BYTES;
  }

  #header(h: Uint8Array, total: number) {
    if (h.length < BLOCK_BYTES) throw bad("it ends too early: it was cut off");
    if (isEnd(h)) {
      this.#over = new PlayerError("missing", "");
      return;
    }
    if (!isHeader(h)) {
      if (this.#at > 0) throw bad(`it is damaged at byte ${this.#at}`);
      throw bad(h[0] === 0x1f && h[1] === 0x8b ? "it is compressed; unpack the .gz first" : "it isn't a tar file");
    }
    if (++this.#entries > MAX_ENTRIES) throw new PlayerError("limit", `${NAME}: it has more than ${MAX_ENTRIES} files`);
    const { top, path, folder, size } = read(h);
    this.#top ??= top;
    if (top !== this.#top) throw outside(`${top}/${path}`);
    const start = this.#at + BLOCK_BYTES;
    if (start + size > total) throw bad(`${path} goes on past the end: the bundle was cut off`);
    if (!folder && !this.#found.has(path)) this.#found.set(path, { start, size });
    this.#at = after(this.#at, size);
    const [, kind, seq] = /^(video|audio)\/seg-(\d+)\./.exec(path) ?? [];
    if (!kind || this.#jumps >= MAX_JUMPS) return;
    this.#jumps++;
    // What it can't read, the way from header to header finds out too.
    this.#jumping = this.#jump(kind, Number(seq), total).catch(() => {}).finally(() => (this.#jumping = null));
  }
}

/** Where the header after a file is. */
const after = (at: number, size: number) => at + BLOCK_BYTES + Math.ceil(size / BLOCK_BYTES) * BLOCK_BYTES;
const segment = (folder: string, seq: number) => `${folder}/seg-${String(seq).padStart(6, "0")}.${folder === "video" ? "m4s" : "pcm"}`;

/** The segments that an index has lines for, by their number: how long each is. It ends where it isn't an index. */
function sizes(folder: string, index: Uint8Array): [number, number][] {
  const all = new Map<number, number>();
  const text = new TextDecoder().decode(index);
  let bad = 0;
  for (let at = 0, lines = 0; at < text.length && bad < MAX_BAD_LINES && lines < MAX_ENTRIES; lines++) {
    const end = (text.indexOf("\n", at) + 1 || text.length + 1) - 1;
    try {
      const { seq, bytes, samples } = JSON.parse(text.slice(at, end)) as { seq: unknown; bytes: unknown; samples: number };
      // PCM: 16 bits for each of two channels.
      const size = folder === "video" ? bytes : samples * 4;
      if (Number.isSafeInteger(seq) && Number.isSafeInteger(size) && (size as number) >= 0) all.set(seq as number, size as number);
      else bad++;
    } catch {
      // The last line of a recording that was cut off.
      bad++;
    }
    at = end + 1;
  }
  return [...all].sort(([a], [b]) => a - b);
}

// ----- one header

const isEnd = (h: Uint8Array) => h.length === BLOCK_BYTES && h.every((b) => b === 0);

function isHeader(h: Uint8Array): boolean {
  if (h.length < BLOCK_BYTES) return false;
  const sum = h.reduce((n, b, i) => n + (i >= 148 && i < 156 ? 32 : b), 0);
  return octal(h, 148, 156) === sum && text(h, 257, 262) === "ustar";
}

const outside = (path: string) => bad(`${path}: not a path inside the recording's folder`);

function read(h: Uint8Array): Entry {
  const [name, prefix] = [text(h, 0, 100), text(h, 345, 500)];
  const whole = prefix ? `${prefix}/${name}` : name;
  const type = h[156] || 0x30;
  const folder = type === 0x35;
  // simee writes files and folders. A link, or a header that changes the next one, is some other program's.
  if (!folder && type !== 0x30) throw bad(`${whole}: an entry of type ${String.fromCharCode(type)}, which simee writes none of`);
  const parts = (folder && whole.endsWith("/") ? whole.slice(0, -1) : whole).split("/");
  if (parts.some((p) => p === "" || p === "." || p === "..") || (!folder && parts.length < 2)) throw outside(whole);
  const size = octal(h, 124, 136);
  if (size === undefined || (folder && size > 0)) throw bad(`${whole}: its size can't be read`);
  return { top: parts[0], path: parts.slice(1).join("/"), folder, size };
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
