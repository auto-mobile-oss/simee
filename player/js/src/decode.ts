// The recording's video as decoded frames: bytes in, WebCodecs `VideoFrame`s out. The core module's `Video` says which
// bytes a frame needs and where it lies in them, for a WebM and for H.264 segments alike.
//
// Who owns a frame: `Video` does. The one given to `onFrame` (and `current`) stays open until the next one is given.
// Draw it before returning.
import { asPlayerError, CLOSED, PlayerError } from "./errors.js";
import type { Files } from "./files.js";
import type { Display, Ns } from "./types.js";

/** The core module's `Video`. A question answered with undefined may need the bytes that `need` names. */
export interface VideoIndex {
  open(): boolean;
  need(): string;
  needMore(): string;
  feed(file: string, start: number, bytes: Uint8Array, total: number): void;
  frameAt(tNs: Ns): Float64Array | undefined;
  keyframeOf(chunk: number, frame: number): Float64Array | undefined;
  next(chunk: number, frame: number): Float64Array | undefined;
  file(chunk: number): string | undefined;
  config(config: number): string | undefined;
  description(config: number): Uint8Array | undefined;
}

interface Need { file: string; start: number; end: number | null }

/** One encoded frame. `order` grows from frame to frame, with gaps. */
interface Rec { chunk: number; index: number; tNs: Ns; key: boolean; offset: number; length: number; config: number; order: number }

/** The picture in a frame: which display's, and where, in the frame's pixels. */
export interface Picture { display: Display; rect: { x: number; y: number; width: number; height: number } | null }

/** A decoded frame, and the picture in it: draw `rect`, never the whole frame. */
export interface Shown {
  frame: VideoFrame;
  tNs: Ns;
  display: Display;
  rect: { x: number; y: number; width: number; height: number };
}

/** `at` is when it was decoded. */
type Held = Shown & { order: number; at: number };

export interface VideoOptions {
  files: Files;
  index: VideoIndex;
  /** The picture that the frame of a time has; null for one that is the whole frame. */
  picture(frameTNs: Ns): Picture | null;
  /** A new frame to draw: `sought` by a seek, else the next one of `tick`. */
  onFrame(s: Shown, sought: boolean): void;
  /** Decoding stopped. A seek starts it again. */
  onError(e: PlayerError): void;
  /** No seek is under way any more, whether it brought a new frame or not. */
  onRest?(): void;
}

/** What `tick` found: the right frame shows, the decoder is behind, or bytes are still to come. */
export type Ticked = "ok" | "late" | "buffering";

/** A seek's answer: no frame when the video has none, or when the player went away. */
export interface Sought { shown: Shown | null; superseded: boolean }

interface Waiter { done(s: Sought): void; fail(e: PlayerError): void; superseded: boolean }

/**
 * Frames fed ahead while playing. With the one shown and one in the decoder's hands at most 8 are open. A decoder that
 * takes long for each frame, but works on many at a time, gets more while its frames come too late: `widest`.
 */
const AHEAD = 6;
/**
 * At most 14 frames are open then, and 18 above 2x. The largest screens (2853x2007) take 8.6 MB a frame: 120 and 155 MB.
 * That many are open only when such a decoder turns quick; else most of them are still in its hands.
 */
const widest = (rate: number) => (rate > 2 ? 16 : 12);
/** Pictures that came too late within a second before more is fed. */
const LATE_MOST = 3;
/** How often it is asked whether fewer would do: when this many were always ready. */
const JUDGE_MS = 1000;
const SPARE = 4;
/** A decoder that more frames only made slower isn't given more again for this long. */
const SERIAL_MS = 10_000;
/** The most frames that a decoder may keep to itself before it gives the first: H.264 has at most 16 waiting for their turn. */
const MOST_KEPT = 24;
/** A decoder that took all it was fed and gives nothing for this long keeps them; a shorter wait may be a busy machine. */
const KEEPS_MS = 250;
/**
 * A seek under way is given up for a newer one at once, but not when the last picture is this old: then it goes on until
 * the newer one's bytes are there, so that a drag shows some picture all the same, and at most this much longer.
 */
const PATIENCE_MS = 700;
const LAST_MS = 2000;
/** How much recording is fetched ahead while playing. */
const FETCH_AHEAD_NS = 4e9;
/** A decoder that says nothing for this long is told that no more comes. */
const QUIET_MS = 80;
/** And one that says nothing for this many of those has failed. */
const QUIET_MOST = 100;
/** The largest side of a frame: the decoder would ask for that much memory because a file says so. */
const MAX_SIDE = 8192;

function rec(a: Float64Array): Rec {
  const [chunk, index, tNs, key, offset, length, config] = a;
  return { chunk, index, tNs, key: key === 1, offset, length, config, order: chunk * 2 ** 24 + index };
}

/** The file may say one size, and its frames have another. */
function tooLarge({ codedWidth, codedHeight }: VideoFrame): PlayerError | null {
  if (codedWidth <= MAX_SIDE && codedHeight <= MAX_SIDE) return null;
  return new PlayerError("limit", `a frame is ${codedWidth}x${codedHeight}, and at most ${MAX_SIDE} are shown`);
}

export class Video {
  decoded = 0;
  /** While playing: frames shown, frames that came out too late, and ones that no animation frame came for. */
  shown = 0;
  late = 0;
  missed = 0;
  current: Shown | null = null;

  readonly #o: VideoOptions;
  #disposed = false;
  #decoder: VideoDecoder | null = null;
  /** Its settings; -1 when it has none. */
  #config = -1;
  /** The last frame fed; null when decoding starts anew. */
  #last: Rec | null = null;
  /** It was told that no more comes: the next frame it is fed must be a keyframe. */
  #flushed = false;
  /** Fed and not out yet, by the number they carry as their timestamp. */
  readonly #fed = new Map<number, Rec & { at: number }>();
  #stamp = 0;
  /** Decoded frames after `current`, in order. */
  #ready: Held[] = [];
  /** Frames before this one are closed as they come out. */
  #from = 0;
  #failed: PlayerError | null = null;
  #wake: (() => void)[] = [];
  /** Closes the decoder of the still being made, and its frame. */
  #dropStill: (() => void) | null = null;

  #next: { tNs: Ns; waiters: Waiter[] } | null = null;
  #seeking: Promise<void> | null = null;
  /** The last seek failed. */
  #lost = false;
  /** Gives up the bytes that the seek at work waits for. */
  #giveUp: AbortController | null = null;
  /** The bytes of the newest seek, fetched beside those. */
  #newer: AbortController | null = null;
  #playing = false;
  #feeding: Promise<void> | null = null;
  /** How many frames the decoder keeps before it gives one, as far as it has shown. */
  #keeps = 0;
  /** How many frames are fed ahead, and how many decoded ones are held: more come when a decoder gives many at once. */
  #ahead = AHEAD;
  #most = AHEAD + 1;
  /** Since `#ahead` changed, of the frames fed from then on: how many came out, and how long the last ones took. */
  #changed = 0;
  #outs = 0;
  #took = 0;
  /** What it was before it grew, and how long a frame took then. */
  #was: { ahead: number; took: number } | null = null;
  #serial = -Infinity;
  /** Within the second that began at `#judged`: pictures too late with none ready, and the fewest that were ready. */
  #judged = 0;
  #behind = 0;
  #spare = Infinity;
  /** When the feeding began to wait for a frame's bytes; null when it doesn't. */
  #awaits: number | null = null;
  /** Gives up what a seek reads, whichever is at work. */
  readonly #closed = new AbortController();
  /** Gives up what playing reads. */
  #reading = new AbortController();
  /** When the decoder last gave a frame, or was last given one while it had none. */
  #given = 0;
  /** It gave more than is held: decoding goes on after the last one that is, from its keyframe. */
  #dropped = false;
  /** When the last picture came, or the seeks after it began. */
  #pictured = 0;
  #fetching = false;
  #now: Ns = 0;
  #rate = 1;
  /** Seeking and playing feed one decoder: whoever does holds this. */
  #tail: Promise<unknown> = Promise.resolve();
  readonly #configs = new Map<number, VideoDecoderConfig>();

  private constructor(o: VideoOptions) {
    this.#o = o;
  }

  /** Reads what finding frames needs: a WebM's start and Cues, or the list of segments. */
  static async open(o: VideoOptions): Promise<Video> {
    if (typeof VideoDecoder === "undefined") throw new PlayerError("decode", "this browser has no WebCodecs, which decodes the video");
    const v = new Video(o);
    while (!v.#ask(() => o.index.open())) await v.#fetch(v.#needs(o.index.need()));
    return v;
  }

  /** The frames held open. */
  get open(): number {
    return this.#ready.length + (this.current ? 1 : 0);
  }

  /**
   * Shows the frame of a time; the answer comes after `onFrame` had it. Seeks made while one is at work become one, to the
   * newest time, whose frame answers all of them. The one at work is finished first when its bytes are there, so a drag
   * keeps showing pictures.
   */
  seek(tNs: Ns): Promise<Sought> {
    return new Promise((done, fail) => {
      if (this.#disposed) return done({ shown: null, superseded: true });
      this.#now = tNs;
      this.#stopReading();
      // One for the same time takes nothing away from it.
      for (const w of this.#next?.waiters ?? []) w.superseded ||= this.#next!.tNs !== tNs;
      this.#next = { tNs, waiters: [...(this.#next?.waiters ?? []), { done, fail, superseded: false }] };
      if (!this.#seeking) this.#pictured = performance.now();
      if (performance.now() - this.#pictured < PATIENCE_MS) this.#giveUp?.abort(CLOSED);
      else this.#overtake(tNs);
      this.#startSeeking();
    });
  }

  /** Whether another frame was sought than the one on the glass: it is still to come, or couldn't be had. */
  get behind(): boolean {
    return this.#seeking !== null || this.#lost;
  }

  /** Ends the wait of the seek at work once a newer one needs no wait of its own, or fails sooner. */
  #overtake(tNs: Ns) {
    const old = this.#giveUp;
    if (!old) return;
    this.#newer?.abort(CLOSED);
    const { signal } = (this.#newer = new AbortController());
    const over = () => {
      if (!signal.aborted) old.abort(CLOSED);
    };
    this.#locate(tNs, signal).then(over, over);
  }

  #startSeeking() {
    this.#seeking ??= this.#seekLoop().finally(() => {
      this.#seeking = null;
      // Whoever waited may have sought again before this ran.
      if (this.#next && !this.#disposed) this.#startSeeking();
      else this.#o.onRest?.();
      this.#notify();
    });
  }

  /** Decodes ahead of the playhead from now on. Call `tick` every animation frame. */
  play() {
    if (this.#disposed) return;
    this.#playing = true;
    this.#measure();
    this.#judge(performance.now());
    this.#feeding ??= this.#feedLoop()
      .catch((e: unknown) => {
        const error = asPlayerError(e, "decode");
        this.#playing = false;
        if (this.#disposed) return;
        this.#reset();
        this.#o.onError(error);
      })
      .finally(() => {
        this.#feeding = null;
        // Paused and played again before the loop saw it.
        if (this.#playing) this.play();
      });
  }

  pause() {
    this.#playing = false;
    this.#stopReading();
    this.#notify();
  }

  /** What playing waits for may never come, and is of no use once the playhead is elsewhere. */
  #stopReading() {
    this.#reading.abort(CLOSED);
    this.#reading = new AbortController();
  }

  /**
   * Shows the newest decoded frame at or before a time. Hold the clock on "buffering"; on "late" let it run, and frames
   * are dropped. `now` is the animation frame's time, and `gap` says that at least one before it didn't come.
   */
  tick(tNs: Ns, { rate, now, gap }: { rate: number; now: number; gap: boolean }): Ticked {
    this.#now = tNs;
    this.#rate = rate;
    if (this.#disposed) return "ok";
    // The clock waits for the picture that was sought.
    if (this.#seeking) {
      this.#measure();
      return "buffering";
    }
    const want = this.#find((i) => i.frameAt(tNs));
    if (Array.isArray(want)) {
      this.#notify();
      return "buffering";
    }
    if (!want) return "ok";
    const shown = this.#order();
    if (want.order < shown) {
      // The clock went back (a loop): that takes a seek, whose failure `onError` tells.
      this.seek(tNs).catch(() => {});
      return "buffering";
    }
    let show: Held | null = null;
    while (this.#ready.length > 0 && this.#ready[0].order <= want.order) {
      if (show) {
        show.frame.close();
        if (show.at > now - (tNs - show.tNs) / 1e6 / rate) this.late++;
        else if (gap) this.missed++;
        // Else two frames are nearer to each other than the display's: at 4x, most are.
      }
      show = this.#ready.shift()!;
    }
    if (show) {
      this.shown++;
      this.#show(show, false);
    }
    const behind = this.#order() !== want.order;
    this.#resize(performance.now(), behind);
    this.#notify();
    if (!behind) return "ok";
    // Bytes are missing, and not only time. A decoder may keep what it has until it is fed more.
    const waits = this.#ready.length === 0 && this.#awaits !== null && (this.#fed.size === 0 || performance.now() - this.#awaits > KEEPS_MS);
    return waits ? "buffering" : "late";
  }

  /** Feeds further ahead while pictures come too late and that helps, and less far again when it isn't needed. */
  #resize(now: number, behind: boolean) {
    const ready = this.#ready.length;
    if (ready + this.#fed.size <= this.#ahead + this.#keeps) this.#most = this.#ahead + 1;
    this.#spare = Math.min(this.#spare, ready);
    if (behind && ready === 0 && this.#fed.size > 0) this.#behind++;
    const took = this.#outs >= this.#ahead / 2 ? this.#took : null;
    if (took !== null && this.#was) {
      const { ahead, took: before } = this.#was;
      this.#was = null;
      // One that decodes a frame after the other only has a longer queue, and its pictures are older when they come.
      if (took > before * (1 + (this.#ahead / ahead - 1) / 2)) {
        this.#serial = now;
        return this.#feedAhead(ahead, now);
      }
    }
    if (took !== null && this.#behind >= LATE_MOST && now - this.#serial > SERIAL_MS && this.#ahead < widest(this.#rate)) {
      this.#was = { ahead: this.#ahead, took };
      this.#feedAhead(widest(this.#rate), now);
    } else if (now - this.#judged > JUDGE_MS) {
      if (this.#spare >= SPARE && this.#ahead > AHEAD) return this.#feedAhead(this.#ahead - 1, now);
      this.#judge(now);
    }
  }

  #feedAhead(n: number, now: number) {
    const was = this.#was;
    this.#ahead = n;
    // Never fewer than are on their way already.
    this.#most = Math.max(this.#most, n + 1);
    this.#measure();
    this.#was = was;
    this.#judge(now);
  }

  #judge(now: number) {
    this.#judged = now;
    this.#behind = 0;
    this.#spare = Infinity;
  }

  /** Counts frames from the next one fed on: those of a seek say nothing about playing. */
  #measure() {
    this.#changed = this.#stamp;
    this.#outs = this.#took = 0;
    this.#was = null;
  }

  /** When the frame after or before the one of a time starts; null when there is none. */
  async beside(tNs: Ns, by: 1 | -1): Promise<Ns | null> {
    const c = await this.#found((i) => i.frameAt(tNs));
    if (!c) return null;
    // Of frames at one time only the last is ever shown.
    const other = await this.#found((i) => (by > 0 ? i.next(c.chunk, c.index) : c.tNs > 0 ? i.frameAt(c.tNs - 1) : undefined));
    return other && (by > 0 ? other.tNs > c.tNs : other.tNs < c.tNs) ? other.tNs : null;
  }

  /** When the frame of a time starts; null without one. */
  async timeOf(tNs: Ns): Promise<Ns | null> {
    return (await this.#found((i) => i.frameAt(tNs)))?.tNs ?? null;
  }

  /** The time of the last frame there is so far; null without any. */
  async last(): Promise<Ns | null> {
    return (await this.#found((i) => i.frameAt(Number.MAX_SAFE_INTEGER)))?.tNs ?? null;
  }

  /** The frame of a time, for the glass that is off, from a decoder of its own. One at a time; the caller closes it. */
  async still(tNs: Ns): Promise<Shown | null> {
    const want = await this.#found((i) => i.frameAt(tNs));
    const key = want && (await this.#found((i) => i.keyframeOf(want.chunk, want.index)));
    if (!want || !key) return null;
    const settings = await this.#settings(key.config);
    this.#check();
    let kept: VideoFrame | null = null;
    let failed: unknown = null;
    const decoder = new VideoDecoder({
      output: (f) => {
        kept?.close();
        kept = f;
      },
      error: (e) => {
        failed = e;
      },
    });
    const drop = () => {
      kept?.close();
      kept = null;
      if (decoder.state !== "closed") decoder.close();
    };
    this.#dropStill = drop;
    try {
      decoder.configure(settings);
      for (let r: Rec | null = key; r && r.order <= want.order; ) {
        const chunk = await this.#encoded(r, 0);
        this.#check();
        decoder.decode(chunk);
        const { chunk: c, index }: Rec = r;
        r = await this.#found((i) => i.next(c, index));
      }
      await decoder.flush();
      this.#check();
      const frame = kept as VideoFrame | null;
      const large = frame && tooLarge(frame);
      if (large) throw large;
      kept = null;
      return frame && this.#describe(frame, want.tNs);
    } catch (e) {
      throw asPlayerError(failed ?? e, "decode");
    } finally {
      drop();
      this.#dropStill = null;
    }
  }

  /** Reads what there is more of a video that is still being recorded. */
  async grow(): Promise<void> {
    this.#check();
    await this.#fetch(this.#needs(this.#o.index.needMore()));
    this.#notify();
  }

  dispose() {
    if (this.#disposed) return;
    this.#disposed = true;
    this.#playing = false;
    this.#dropStill?.();
    this.#reset();
    if (this.#decoder && this.#decoder.state !== "closed") this.#decoder.close();
    this.#decoder = null;
    this.current?.frame.close();
    this.current = null;
    const waiting = this.#next?.waiters ?? [];
    this.#next = null;
    this.#closed.abort(CLOSED);
    this.#newer?.abort(CLOSED);
    this.#reading.abort(CLOSED);
    for (const w of waiting) w.done({ shown: null, superseded: true });
    this.#notify();
  }

  // ----- finding frames. After `dispose` the index is gone: every use comes after a `#check`.

  #check() {
    if (this.#disposed) throw new PlayerError("decode", "the player was closed");
  }

  #ask<T>(f: () => T): T {
    this.#check();
    try {
      return f();
    } catch (e) {
      throw asPlayerError(e, "format");
    }
  }

  #needs(json: string): Need[] {
    return JSON.parse(json) as Need[];
  }

  /** A frame, what finding it needs, or null for none. */
  #find(question: (index: VideoIndex) => Float64Array | undefined): Rec | Need[] | null {
    const { index } = this.#o;
    const a = this.#ask(() => question(index));
    if (a) return rec(a);
    const needs = this.#needs(index.need());
    return needs.length > 0 ? needs : null;
  }

  async #found(question: (index: VideoIndex) => Float64Array | undefined, signal?: AbortSignal): Promise<Rec | null> {
    for (;;) {
      const found = this.#find(question);
      if (!Array.isArray(found)) return found;
      await this.#fetch(found, signal);
    }
  }

  /** The frame of a time, once what it is decoded from can be found too. */
  async #locate(tNs: Ns, signal: AbortSignal): Promise<Rec | null> {
    const want = await this.#found((i) => i.frameAt(tNs), signal);
    if (want) await this.#found((i) => i.keyframeOf(want.chunk, want.index), signal);
    return want;
  }

  async #fetch(needs: Need[], signal?: AbortSignal): Promise<void> {
    await Promise.all(needs.map(async ({ file, start, end }) => {
      const { bytes, total } = await this.#o.files.read(file, start, end, signal);
      this.#ask(() => this.#o.index.feed(file, start, bytes, total));
    }));
  }

  async #encoded(r: Rec, timestamp: number, signal?: AbortSignal): Promise<EncodedVideoChunk> {
    const file = this.#ask(() => this.#o.index.file(r.chunk))!;
    // A segment is kept whole, as it was needed; a WebM in blocks.
    const data = file.endsWith(".m4s")
      ? (await this.#o.files.read(file, 0, null, signal)).bytes.subarray(r.offset, r.offset + r.length)
      : (await this.#o.files.read(file, r.offset, r.offset + r.length, signal)).bytes;
    return new EncodedVideoChunk({ type: r.key ? "key" : "delta", timestamp, data: data as BufferSource });
  }

  // ----- the decoder

  #alone<T>(f: () => Promise<T>): Promise<T> {
    const p = this.#tail.then(f);
    this.#tail = p.catch(() => {});
    return p;
  }

  async #settings(n: number): Promise<VideoDecoderConfig> {
    const have = this.#configs.get(n);
    if (have) return have;
    const { index } = this.#o;
    const { codec, width, height } = JSON.parse(this.#ask(() => index.config(n))!) as { codec: string; width: number; height: number };
    if (width > MAX_SIDE || height > MAX_SIDE) throw new PlayerError("limit", `the video is ${width}x${height}, and at most ${MAX_SIDE} are shown`);
    const description = index.description(n);
    const config: VideoDecoderConfig = {
      codec,
      ...(width > 0 && height > 0 ? { codedWidth: width, codedHeight: height } : {}),
      ...(description ? { description: description as BufferSource } : {}),
      optimizeForLatency: true,
    };
    const { supported } = await VideoDecoder.isConfigSupported(config).catch(() => ({ supported: false }));
    if (!supported) throw new PlayerError("decode", `this browser can't decode ${codec} at ${width}x${height}`);
    this.#configs.set(n, config);
    return config;
  }

  /** Forgets what was fed and decoded, but not the frame on screen. */
  #reset() {
    for (const h of this.#ready) h.frame.close();
    this.#ready = [];
    this.#rewind();
  }

  /** Has decoding start anew from a keyframe, for the frames after those that are held. */
  #rewind() {
    this.#from = (this.#ready.at(-1)?.order ?? this.#order()) + 1;
    this.#dropped = false;
    this.#fed.clear();
    this.#last = null;
    this.#flushed = false;
    this.#failed = null;
    this.#config = -1;
    this.#measure();
    if (this.#decoder?.state === "configured") this.#decoder.reset();
  }

  /** Makes the decoder give what it holds. */
  async #flush() {
    if (this.#decoder?.state !== "configured") return;
    this.#flushed = true;
    const fed = [...this.#fed.keys()];
    await this.#decoder.flush().catch(() => {});
    // A seek may have fed others since: a flush that a reset ended can be heard of after them.
    for (const k of fed) this.#fed.delete(k);
  }

  async #feed(r: Rec, signal: AbortSignal): Promise<void> {
    this.#awaits = performance.now();
    const chunk = await this.#encoded(r, ++this.#stamp, signal).finally(() => (this.#awaits = null));
    if (this.#config !== r.config) {
      const config = await this.#settings(r.config);
      // What the old settings still owe comes out first.
      if (this.#config !== -1) await this.#flush();
      this.#check();
      if (!this.#decoder || this.#decoder.state === "closed") this.#decoder = this.#make();
      this.#decoder.configure(config);
      this.#config = r.config;
      this.#keeps = 0;
      this.#flushed = false;
    }
    this.#check();
    this.#last = r;
    if (r.key) this.#flushed = false;
    if (this.#fed.size === 0) this.#given = performance.now();
    this.#fed.set(chunk.timestamp, { ...r, at: performance.now() });
    if (this.#decoder?.state === "configured") this.#decoder.decode(chunk);
  }

  /** What to feed after the last one; the keyframe before it when the decoder starts anew. */
  async #following(last: Rec, signal: AbortSignal): Promise<Rec | null> {
    const r = await this.#found((i) => i.next(last.chunk, last.index), signal);
    if (!r || r.key || !this.#flushed) return r;
    return this.#found((i) => i.keyframeOf(r.chunk, r.index), signal);
  }

  #make(): VideoDecoder {
    const decoder: VideoDecoder = new VideoDecoder({
      output: (frame) => {
        const r = this.#fed.get(frame.timestamp);
        // Fed before a reset.
        if (!r || this.#disposed) return frame.close();
        for (const k of this.#fed.keys()) if (k <= frame.timestamp) this.#fed.delete(k);
        this.decoded++;
        this.#given = performance.now();
        if (frame.timestamp > this.#changed) {
          this.#outs++;
          this.#took += (this.#given - r.at - this.#took) / Math.min(this.#outs, 4);
        }
        // It was only slow when it has fewer left than it was taken to keep. A flush says nothing: that gives all.
        if (!this.#flushed) this.#keeps = Math.min(this.#keeps, this.#fed.size);
        const large = tooLarge(frame);
        if (large) this.#failed ??= large;
        if (large || r.order < this.#from) frame.close();
        else if (this.#dropped || this.#ready.length >= this.#most) {
          this.#dropped = true;
          frame.close();
        }
        else this.#ready.push({ ...this.#describe(frame, r.tNs), order: r.order, at: performance.now() });
        this.#notify();
      },
      error: (e) => {
        if (this.#decoder !== decoder) return;
        this.#failed = new PlayerError("decode", e.message, e);
        this.#notify();
      },
    });
    return decoder;
  }

  #describe(frame: VideoFrame, tNs: Ns): Shown {
    const [w, h] = [frame.displayWidth, frame.displayHeight];
    const picture = this.#o.picture(tNs);
    const given = picture?.rect;
    const rect = { x: 0, y: 0, width: w, height: h };
    // A damaged manifest may say more than there is.
    if (given && given.x < w && given.y < h && given.width > 0 && given.height > 0) {
      Object.assign(rect, { x: given.x, y: given.y, width: Math.min(given.width, w - given.x), height: Math.min(given.height, h - given.y) });
    }
    return { frame, tNs, display: picture?.display ?? "inner", rect };
  }

  /** The number of the frame on screen. */
  #order(): number {
    return (this.current as Held | null)?.order ?? -1;
  }

  #show(h: Held, sought: boolean) {
    const old = this.current;
    this.current = h;
    this.#pictured = performance.now();
    // Frames after it may be held already; a seek back has set this anew.
    this.#from = Math.max(this.#from, h.order + 1);
    try {
      this.#o.onFrame(h, sought);
    } finally {
      old?.frame.close();
    }
  }

  // ----- waiting: every wait is for something that calls `#notify`

  #notify() {
    const wake = this.#wake;
    this.#wake = [];
    for (const w of wake) w();
  }

  #change(ms?: number): Promise<void> {
    return new Promise((done) => {
      const timer = ms === undefined ? undefined : setTimeout(done, ms);
      this.#wake.push(() => {
        clearTimeout(timer);
        done();
      });
    });
  }

  // ----- seeking

  async #seekLoop(): Promise<void> {
    while (this.#next && !this.#disposed) {
      const job = this.#next;
      this.#next = null;
      try {
        const shown = await this.#seekTo(job.tNs);
        if (shown === "superseded") {
          // Its bytes were still on their way: the newer seek answers for it.
          const newer = this.#next as { tNs: Ns; waiters: Waiter[] } | null;
          for (const w of job.waiters) w.superseded ||= newer?.tNs !== job.tNs;
          newer?.waiters.unshift(...job.waiters);
        } else {
          this.#lost = false;
          for (const w of job.waiters) w.done({ shown, superseded: w.superseded });
        }
      } catch (e) {
        if (this.#disposed) {
          for (const w of job.waiters) w.done({ shown: null, superseded: true });
          return;
        }
        const error = asPlayerError(e, "decode");
        this.#lost = true;
        this.#reset();
        this.#o.onError(error);
        for (const w of job.waiters) w.fail(error);
      }
    }
  }

  async #seekTo(tNs: Ns): Promise<Shown | null | "superseded"> {
    const giveUp = (this.#giveUp = new AbortController());
    // A host that never answers holds no newer seek for longer.
    const late = setInterval(() => this.#next && giveUp.abort(CLOSED), PATIENCE_MS + LAST_MS);
    const closed = () => giveUp.abort(CLOSED);
    this.#closed.signal.addEventListener("abort", closed);
    try {
      const want = await this.#locate(tNs, giveUp.signal);
      // From here on a newer one waits for this picture, but not for ever.
      this.#giveUp = null;
      return want && (await this.#alone(() => this.#decodeTo(want, giveUp.signal)));
    } catch (e) {
      if (giveUp.signal.aborted && this.#next) return "superseded";
      throw e;
    } finally {
      clearInterval(late);
      this.#closed.signal.removeEventListener("abort", closed);
      this.#giveUp = null;
    }
  }

  async #decodeTo(want: Rec, signal: AbortSignal): Promise<Shown> {
    this.#check();
    if (this.#failed || this.#dropped) this.#reset();
    if (this.#order() === want.order) return this.current!;
    const key = (await this.#found((i) => i.keyframeOf(want.chunk, want.index), signal)) ?? want;
    // Carrying on is right when the frame is still to come and its keyframe isn't: that one was fed.
    const has = this.#ready.some((h) => h.order === want.order) || [...this.#fed.values()].some((r) => r.order === want.order);
    const carryOn = this.#last !== null && !this.#flushed && this.#last.order < want.order && key.order <= this.#last.order;
    if (!has && !carryOn) this.#reset();
    this.#from = want.order;
    while (this.#ready.length > 0 && this.#ready[0].order < want.order) this.#ready.shift()!.frame.close();
    if (!has) {
      let r = this.#last ? await this.#following(this.#last, signal) : key;
      while (r && r.order <= want.order) {
        await this.#feed(r, signal);
        // Not a frame further: its bytes may be in a file that isn't here.
        r = r.order < want.order ? await this.#following(r, signal) : null;
      }
    }
    for (let quiet = 0; ; ) {
      this.#check();
      if (this.#failed) throw this.#failed;
      const i = this.#ready.findIndex((h) => h.order >= want.order);
      if (i >= 0) {
        const [h] = this.#ready.splice(i, 1);
        this.#show(h, true);
        return h;
      }
      const before = this.decoded;
      await this.#change(QUIET_MS);
      if (this.decoded !== before) quiet = 0;
      // Some decoders keep the last frames until they are told that no more come.
      else if (++quiet === 2) await this.#flush();
      else if (quiet > QUIET_MOST) throw new PlayerError("decode", "the decoder gave no frame");
    }
  }

  // ----- playing

  async #feedLoop(): Promise<void> {
    let ended = false;
    /** The last frame fed when the decoder failed. */
    let broke = -1;
    while (this.#playing && !this.#disposed) {
      if (this.#failed && !this.#seeking) {
        // A browser may take a decoder away while it has nothing to do: a new one starts from the keyframe. When that
        // fails before it is any further, it is the video.
        if (this.#order() <= broke || this.#failed.code === "limit") throw this.#failed;
        broke = Math.max(this.#last?.order ?? 0, this.#order());
        this.#reset();
      }
      if (this.#dropped && !this.#seeking && this.#ready.length < this.#most / 2) this.#rewind();
      const { signal } = this.#reading;
      if (this.#seeking || this.#dropped || this.#ready.length + this.#fed.size >= this.#ahead + this.#keeps) {
        // The clock may be past what is known of the video, with older frames ready: it waits for this, and they for it.
        const lacks = this.#seeking ? null : this.#find((i) => i.frameAt(this.#now));
        if (Array.isArray(lacks)) {
          await this.#fetch(lacks, signal).catch((e: unknown) => {
            if (!signal.aborted) throw e;
          });
          continue;
        }
        const starved = !this.#seeking && this.#ready.length === 0 && this.#keeps < MOST_KEPT && !this.#decoder?.decodeQueueSize;
        // `tick` ends a wait in every frame: only the clock says how long the decoder has been silent.
        const left = this.#given + KEEPS_MS - performance.now();
        if (starved && left <= 0) {
          this.#keeps += 4;
          this.#given = performance.now();
        } else await this.#change(starved ? left : undefined);
        continue;
      }
      try {
        ended = await this.#feedNext(ended, signal);
      } catch (e) {
        // Given up: it goes on from where the playhead is now.
        if (!signal.aborted) throw e;
      }
    }
  }

  /** Feeds one frame; the answer says that there is none. `ended` says that there was none before. */
  async #feedNext(ended: boolean, signal: AbortSignal): Promise<boolean> {
    const now = this.#now;
    const want = await this.#found((i) => i.frameAt(now), signal);
    if (!want) return (this.#playing = false);
    this.#fetchAhead(now + FETCH_AHEAD_NS * Math.max(1, this.#rate), signal);
    const key = await this.#found((i) => i.keyframeOf(want.chunk, want.index), signal);
    const last = this.#last;
    let r = key;
    if (last && !(key && key.order > last.order)) r = await this.#following(last, signal);
    else if (last && key) this.late += this.#between(last, key);
    if (!r) {
      // The end: let the decoder give what it holds, and wait for a seek, or for more of a running recording.
      if (!ended && this.#fed.size > 0) await this.#flush();
      await this.#change();
      return true;
    }
    await this.#alone(async () => {
      // Not when a seek moved the decoder while this waited its turn.
      if (!this.#seeking && this.#last === last && !this.#disposed) await this.#feed(r, signal);
    });
    return false;
  }

  /** How many frames are passed over when decoding goes on from a later keyframe. */
  #between(last: Rec, key: Rec): number {
    let n = 0;
    for (let r: Rec | Need[] | null = last; r && !Array.isArray(r) && r.order < key.order; n++) {
      const { chunk, index }: Rec = r;
      r = this.#find((i) => i.next(chunk, index));
    }
    return Math.max(0, n - 1);
  }

  #fetchAhead(tNs: Ns, signal: AbortSignal) {
    if (this.#fetching) return;
    const need = this.#find((i) => i.frameAt(tNs));
    if (!Array.isArray(need)) return;
    this.#fetching = true;
    // Its failure is told when the frame's turn comes.
    this.#fetch(need, signal).catch(() => {}).finally(() => {
      this.#fetching = false;
    });
  }
}
