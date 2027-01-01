// Reads a recording's files: whole, by range through a cache of blocks, or piece by piece as they come in.
import { PlayerError } from "./errors.js";
import type { RecordingSource } from "./types.js";

/** The unit of a range request. */
const BLOCK_BYTES = 64 << 10;
/** Blocks and segments kept, the least recently used let go first. */
const KEEP_BYTES = 64 << 20;
/** The largest file read whole, as the core module's largest segment. */
const MAX_WHOLE_BYTES = 64 << 20;
/** The largest file from a host that sends all of it whatever is asked: it has to stay in memory. */
export const MAX_UNRANGED_BYTES = 512 << 20;
/** More than the largest track. */
const REST_BYTES = 1 << 30;
/** Waits before asking again. */
const RETRY_MS = [250, 1000, 3000];
/**
 * A request for which nothing comes for this long is made again, and again until something does: a host that hangs may
 * answer the next one. Each waits twice as long as the last, without an end to it: a host, or a page's own source that
 * answers once it has everything, may take minutes, and is heard in the end.
 */
const SILENT_MS = 3000;
/** The longest that a timer takes. */
const NEVER_MS = 2 ** 31 - 1;
/** A request that nobody waits for any more goes on this long: the next reader often wants the same bytes. */
const LEAVE_MS = 100;

/** A source of the player's own that asks again itself, after a silence too. What it has under this frees what it holds. */
export const OWN = Symbol("own");

export interface Bytes {
  bytes: Uint8Array;
  /** The file's length. */
  total: number;
}

/** `path` under the folder `src`; what follows a `?` in `src` stays at the end. */
export function addressOf(src: string, path: string): string {
  const url = new URL(src, globalThis.document?.baseURI);
  const parts = path.split("/").map(encodeURIComponent);
  url.pathname = [url.pathname.replace(/\/$/, ""), ...parts].join("/");
  return url.href;
}

function headers(range: { start: number; end: number } | null): HeadersInit {
  return range ? { Range: `bytes=${range.start}-${range.end - 1}` } : {};
}

/** The manifest and the lists grow while a recording is made: a cached copy is asked about first. */
const grows = (path: string) => /\.jsonl?$/.test(path);

/** A recording's folder on a web server. */
export function folderSource(src: string, ask?: typeof fetch): RecordingSource {
  return {
    // Not `fetch: ask`: the browser's own refuses to be a method of another object.
    read: (path, range, signal) =>
      (ask ?? fetch)(addressOf(src, path), { signal, headers: headers(range), cache: grows(path) ? "no-cache" : "default" }),
  };
}

/**
 * A recording whose files each have a signed address, as in a private bucket. `sign` gives a file's; when the host refuses
 * one with 403, as it does once it has run out, the file is signed again, once.
 */
export function signedSource(sign: (path: string) => Promise<string>, ask?: typeof fetch): RecordingSource {
  const signed = new Map<string, Promise<string>>();
  return {
    async read(path, range, signal) {
      for (let again = false; ; again = true) {
        let address = signed.get(path);
        if (!address) {
          signed.set(path, (address = sign(path)));
          address.catch(() => signed.delete(path));
        }
        const r = await (ask ?? fetch)(await address, { signal, headers: headers(range), cache: grows(path) ? "no-cache" : "default" });
        if (r.status !== 403 || again) return r;
        void r.body?.cancel();
        // Another read may have signed it anew already.
        if (signed.get(path) === address) signed.delete(path);
      }
    },
  };
}

/** One that asking again may help. */
class Passing extends PlayerError {}

function checked(path: string): string {
  if (!path || path.split("/").some((p) => p === "" || p === "." || p === "..") || /[\\\0]/.test(path)) {
    throw new PlayerError("format", `${path}: not a path inside the recording`);
  }
  return path;
}

/** `Content-Range`'s first byte and total; undefined without a usable one. */
/** `total` is left out by a host that doesn't know it. */
function rangeOf(r: Response): { start: number; total?: number } | undefined {
  const m = /^bytes (?:(\d+)-\d+|\*)\/(\d+|\*)$/.exec(r.headers.get("Content-Range") ?? "");
  return m ? { start: Number(m[1] ?? 0), total: m[2] === "*" ? undefined : Number(m[2]) } : undefined;
}

/** What says which version of a file this is. Another origin's `ETag` may not be readable: `Last-Modified` always is. */
const tagOf = (r: Response) => r.headers.get("ETag") ?? r.headers.get("Last-Modified");

function wait(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((done, fail) => {
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", stop);
      done();
    }, ms);
    const stop = () => {
      clearTimeout(timer);
      fail(gone());
    };
    signal.addEventListener("abort", stop, { once: true });
  });
}

const unplaced = (path: string) => new PlayerError("fetch", `${path}: no usable Content-Range; another origin's server must expose it`);
/** One request: `heard` says that something came. */
interface Attempt { signal: AbortSignal; heard: () => void }

const gone = () => new PlayerError("fetch", "the read was given up");

/** A request under way, for all who wait for it. */
interface Flight<T> {
  value: Promise<T>;
  readers: number;
  stop: AbortController;
  /** When something last came, or it began. */
  beat: { at: number };
  /** Its places in `#flights`. */
  keys: string[];
}

interface Known {
  total?: number;
  etag?: string;
  /** The host sent all of it when asked for a part. */
  whole?: Uint8Array;
}

export class Files {
  readonly #source: RecordingSource & { [OWN]?: () => void };
  readonly #block: number;
  readonly #retry: number[];
  readonly #keep: number;
  readonly #silent: number;
  /** How long this host may say nothing, from how long it last did. */
  #patience: number;
  readonly #stop = new AbortController();
  #known = new Map<string, Known>();
  /** By path and block, or path alone for a whole file; the least recently used first. */
  readonly #kept = new Map<string, Uint8Array>();
  #size = 0;
  readonly #flights = new Map<string, Flight<unknown>>();
  /** Goes up in `forget`: what was asked for before then isn't kept. */
  #age = 0;

  constructor(source: RecordingSource, o: { keep?: number; retry?: number[]; silent?: number; block?: number } = {}) {
    this.#source = source;
    this.#block = o.block ?? BLOCK_BYTES;
    this.#keep = o.keep ?? KEEP_BYTES;
    this.#retry = o.retry ?? RETRY_MS;
    this.#silent = this.#patience = this.#source[OWN] ? NEVER_MS : (o.silent ?? SILENT_MS);
  }

  /** Bytes `start` to `end` of a file, or fewer where it ends; all from `start` on for a null `end`. */
  async read(path: string, start: number, end: number | null, signal?: AbortSignal): Promise<Bytes> {
    checked(path);
    const BLOCK_BYTES = this.#block;
    if (end === null) {
      const bytes = await this.#whole(path, signal);
      return { bytes: bytes.subarray(start), total: bytes.length };
    }
    const known = this.#of(path);
    const cut = (whole: Uint8Array) => ({ bytes: whole.subarray(start, end), total: whole.length });
    if (known.whole) return cut(known.whole);
    const first = Math.floor(start / BLOCK_BYTES);
    const last = Math.floor((Math.min(end, known.total ?? end) - 1) / BLOCK_BYTES);
    const blocks: (Uint8Array | Promise<Uint8Array | undefined>)[] = [];
    for (let b = first; b <= last; b++) {
      const number = b;
      const kept = this.#use(`${path}\0${b}`);
      const flight = this.#flying(`${path}\0${b}`) as Flight<Map<number, Uint8Array>> | undefined;
      if (kept) blocks.push(kept);
      else if (flight) blocks.push(this.#join(flight, signal).then((got) => got.get(number)));
      else {
        // Missing blocks side by side are one request.
        let n = 1;
        while (b + n <= last && !this.#kept.has(`${path}\0${b + n}`) && !this.#flying(`${path}\0${b + n}`)) n++;
        const keys = Array.from({ length: n }, (_, i) => `${path}\0${number + i}`);
        const got = this.#join(this.#fly(keys, (a) => this.#blocks(path, number, n, a)), signal);
        for (let i = 0; i < n; i++) blocks.push(got.then((g) => g.get(number + i)));
        b += n - 1;
      }
    }
    const all = await Promise.all(blocks);
    // Read again: `forget` may have run meanwhile.
    if (known.whole) return cut(known.whole);
    const total = known.total ?? 0;
    const to = Math.max(start, Math.min(end, total));
    if (all.length === 1 && all[0]) return { bytes: all[0].subarray(start - first * BLOCK_BYTES, to - first * BLOCK_BYTES), total };
    const out = new Uint8Array(to - start);
    all.forEach((block, i) => {
      const from = (first + i) * BLOCK_BYTES;
      if (block && from < to) out.set(block.subarray(Math.max(0, start - from), to - from), Math.max(0, from - start));
    });
    return { bytes: out, total };
  }

  /**
   * Gives a file from byte `from` on to `take` as it comes in, each piece with its place. From a host without ranges, or
   * when the connection was cut, the pieces may begin again at 0. False when there is no such file.
   */
  async stream(path: string, from: number, take: (start: number, bytes: Uint8Array) => void): Promise<boolean> {
    checked(path);
    const { signal } = this.#stop;
    let at = from;
    let etag: string | null | undefined;
    for (let tries = 0; ; ) {
      try {
        const r = await this.#get(path, at > 0 ? { start: at, end: at + REST_BYTES } : null, signal);
        if (r.status === 416) return true;
        const tag = tagOf(r);
        if (etag !== undefined && tag !== etag) throw new PlayerError("changed", `${path} changed while it was read`);
        etag = tag;
        let skip = 0;
        if (at > 0 && r.status !== 206) {
          // All of it came. What was given in this call already isn't given again.
          if (at === from) at = 0;
          else skip = at;
        }
        const part = r.status === 206 ? rangeOf(r) : undefined;
        if (r.status === 206 && part?.start !== at) {
          void r.body?.cancel();
          throw unplaced(path);
        }
        const before = at;
        for await (const piece of this.#pieces(path, r)) {
          const bytes = piece.subarray(Math.min(skip, piece.length));
          skip -= piece.length - bytes.length;
          if (bytes.length === 0) continue;
          take(at, bytes);
          at += bytes.length;
          tries = 0;
        }
        // A host may send less than was asked for: the rest is asked for next, until it says that there is none.
        if (!part || (part.total !== undefined && at >= part.total)) return true;
        if (at === before) throw new Passing("fetch", `${path}: nothing came from byte ${at} on`);
      } catch (e) {
        if (e instanceof PlayerError && e.code === "missing") return false;
        if (!(e instanceof Passing) || tries >= this.#retry.length) throw e;
        await wait(this.#retry[tries++], signal);
      }
    }
  }

  /** The recording isn't what it was: nothing read so far is used again. */
  forget() {
    this.#age++;
    this.#known = new Map();
    this.#kept.clear();
    this.#size = 0;
    for (const f of this.#flights.values()) f.keys.length = 0;
    this.#flights.clear();
  }

  dispose() {
    this.#stop.abort("closed"); // Not the default reason: Chrome keeps that DOMException, and with it the closed player.
    this.forget();
    this.#source[OWN]?.();
  }

  // ----- requests

  #of(path: string): Known {
    let known = this.#known.get(path);
    if (!known) this.#known.set(path, (known = {}));
    return known;
  }

  /** One answer, whose status says that there are bytes, or 416. */
  async #get(path: string, range: { start: number; end: number } | null, signal: AbortSignal): Promise<Response> {
    let r: Response;
    try {
      r = await this.#source.read(path, range, signal);
    } catch (e) {
      if (signal.aborted) throw gone();
      if (e instanceof PlayerError) throw e;
      throw new Passing("fetch", `${path}: ${e instanceof Error ? e.message : e}`);
    }
    if (r.ok || (r.status === 416 && range)) return r;
    void r.body?.cancel();
    if (r.status === 404 || r.status === 410) throw new PlayerError("missing", `${path}: the host doesn't have it`);
    const passing = r.status >= 500 || [408, 425, 429].includes(r.status);
    throw new (passing ? Passing : PlayerError)("fetch", `${path}: HTTP ${r.status}`);
  }

  async *#pieces(path: string, r: Response): AsyncGenerator<Uint8Array> {
    const reader = r.body?.getReader();
    if (!reader) return;
    try {
      for (;;) {
        const { done, value } = await reader.read().catch((e: unknown) => {
          if (this.#stop.signal.aborted) throw gone();
          throw e instanceof PlayerError ? e : new Passing("fetch", `${path}: ${e instanceof Error ? e.message : e}`);
        });
        if (done) return;
        yield value;
      }
    } finally {
      // Nothing after its end; the rest of the body when it was left early.
      reader.cancel().catch(() => {});
    }
  }

  async #body(path: string, r: Response, max: number, heard: () => void): Promise<Uint8Array> {
    const pieces: Uint8Array[] = [];
    let size = 0;
    for await (const p of this.#pieces(path, r)) {
      heard();
      size += p.length;
      if (size > max) throw new PlayerError("limit", `${path} is larger than ${max >> 20} MiB`);
      pieces.push(p);
    }
    if (pieces.length === 1) return pieces[0];
    const all = new Uint8Array(size);
    let at = 0;
    for (const p of pieces) {
      all.set(p, at);
      at += p.length;
    }
    return all;
  }

  /** Undefined when nothing came for `silent` ms. */
  async #attempt<T>({ signal: stop, heard: beat }: Attempt, silent: number, f: (a: Attempt) => Promise<T>): Promise<{ value: T } | undefined> {
    const quiet = new AbortController();
    const signal = AbortSignal.any([stop, quiet.signal]);
    let [timer, last, longest] = [setTimeout(() => quiet.abort(), silent), performance.now(), 0];
    const heard = () => {
      // What still comes after it was given up begins no new wait.
      if (signal.aborted) return;
      const now = performance.now();
      longest = Math.max(longest, now - last);
      last = now;
      beat();
      clearTimeout(timer);
      timer = setTimeout(() => quiet.abort(), silent);
    };
    try {
      // A page's own source may not heed the signal.
      const given = new Promise<never>((_, fail) => signal.addEventListener("abort", () => fail(gone()), { once: true }));
      const value = await Promise.race([f({ signal, heard }), given]);
      this.#patience = Math.max(this.#silent, 2 * longest);
      return { value };
    } catch (e) {
      if (quiet.signal.aborted && !stop.aborted) return undefined;
      throw e;
    } finally {
      clearTimeout(timer);
    }
  }

  async #tries<T>(all: Attempt, f: (a: Attempt) => Promise<T>): Promise<T> {
    const { signal } = all;
    let silent = this.#patience;
    for (let tries = 0; ; tries++) {
      try {
        for (;;) {
          const got = await this.#attempt(all, silent, f);
          if (got) return got.value;
          silent *= 2;
        }
      } catch (e) {
        if (signal.aborted) throw gone();
        if (!(e instanceof Passing) || tries >= this.#retry.length) throw e;
      }
      await wait(this.#retry[tries], signal);
    }
  }

  async #whole(path: string, signal?: AbortSignal): Promise<Uint8Array> {
    const kept = this.#use(path);
    if (kept) return kept;
    const flight = this.#flying(path) ?? this.#fly([path], (a) =>
      this.#tries(a, async ({ signal, heard }) => {
        const age = this.#age;
        const r = await this.#get(path, null, signal);
        heard();
        const bytes = await this.#body(path, r, MAX_WHOLE_BYTES, heard);
        if (!grows(path) && age === this.#age) this.#store(path, bytes);
        return bytes;
      }));
    return this.#join(flight as Flight<Uint8Array>, signal);
  }

  /** Blocks by their numbers. None when the host sent the whole file: it is in `Known` then. */
  #blocks(path: string, first: number, n: number, a: Attempt): Promise<Map<number, Uint8Array>> {
    const [known, age, BLOCK_BYTES] = [this.#of(path), this.#age, this.#block];
    return this.#tries(a, async ({ signal, heard }) => {
      const got = new Map<number, Uint8Array>();
      const start = first * BLOCK_BYTES;
      const r = await this.#get(path, { start, end: start + n * BLOCK_BYTES }, signal);
      heard();
      if (r.status === 200) {
        known.whole = await this.#body(path, r, MAX_UNRANGED_BYTES, heard);
        known.total = known.whole.length;
        return got;
      }
      const { start: from, total } = rangeOf(r) ?? {};
      if (total === undefined || (r.status === 206 && from !== start)) {
        void r.body?.cancel();
        throw unplaced(path);
      }
      const etag = tagOf(r) ?? undefined;
      if ((known.total ?? total) !== total || (known.etag ?? etag) !== etag) {
        void r.body?.cancel();
        throw new PlayerError("changed", `${path} changed while it was read`);
      }
      known.total = total;
      known.etag = etag;
      if (r.status === 416) {
        void r.body?.cancel();
        return got;
      }
      const want = Math.min(n * BLOCK_BYTES, total - start);
      const body = await this.#body(path, r, n * BLOCK_BYTES, heard);
      if (body.length !== want) throw new Passing("fetch", `${path}: ${body.length} bytes came instead of ${want}`);
      for (let i = 0; i * BLOCK_BYTES < body.length; i++) {
        // A copy, so that a block that is let go frees its memory.
        const block = n === 1 ? body : body.slice(i * BLOCK_BYTES, (i + 1) * BLOCK_BYTES);
        got.set(first + i, block);
        if (age === this.#age) this.#store(`${path}\0${first + i}`, block);
      }
      return got;
    });
  }

  // ----- requests that several wait for

  /** The request under way that a new reader may wait for too. One that was silent for long may never answer: it gets its own. */
  #flying(key: string): Flight<unknown> | undefined {
    const flight = this.#flights.get(key);
    if (!flight || performance.now() - flight.beat.at <= this.#patience) return flight;
    this.#land(flight);
    return undefined;
  }

  #fly<T>(keys: string[], get: (a: Attempt) => Promise<T>): Flight<T> {
    const stop = new AbortController();
    const beat = { at: performance.now() };
    const value = get({ signal: AbortSignal.any([stop.signal, this.#stop.signal]), heard: () => (beat.at = performance.now()) });
    const flight: Flight<T> = { value, readers: 0, stop, beat, keys };
    for (const k of keys) this.#flights.set(k, flight);
    value.catch(() => {}).finally(() => this.#land(flight));
    return flight;
  }

  #land(flight: Flight<unknown>) {
    for (const k of flight.keys) this.#flights.delete(k);
    flight.keys.length = 0;
  }

  #join<T>(flight: Flight<T>, signal?: AbortSignal): Promise<T> {
    flight.readers++;
    return new Promise<T>((done, fail) => {
      const leave = () => {
        fail(gone());
        flight.readers--;
        setTimeout(() => {
          if (flight.readers > 0) return;
          this.#land(flight);
          flight.stop.abort();
        }, LEAVE_MS);
      };
      if (signal?.aborted) return leave();
      signal?.addEventListener("abort", leave, { once: true });
      flight.value.then(done, fail).finally(() => signal?.removeEventListener("abort", leave));
    });
  }

  // ----- what is kept

  #use(key: string): Uint8Array | undefined {
    const bytes = this.#kept.get(key);
    if (bytes) {
      this.#kept.delete(key);
      this.#kept.set(key, bytes);
    }
    return bytes;
  }

  #store(key: string, bytes: Uint8Array) {
    this.#size += bytes.length - (this.#kept.get(key)?.length ?? 0);
    this.#kept.delete(key);
    this.#kept.set(key, bytes);
    for (const [old, { length }] of this.#kept) {
      if (this.#size <= this.#keep || old === key) break;
      this.#kept.delete(old);
      this.#size -= length;
    }
  }
}
