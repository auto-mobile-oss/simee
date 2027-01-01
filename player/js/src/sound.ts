// The recording's sound, in time with the picture: Opus through WebCodecs, or the PCM of a recording whose WebM isn't
// made yet, as buffers that the page's audio clock plays one after another. It never holds the picture: what is missing,
// late or damaged is silence. While it sounds, its clock leads: `pace` lets the playhead run a little faster or slower
// than the wall's clock, which keeps both together without a jump in the sound.
//
// It is silent at another speed than 1x, while the page is hidden, and while the picture waits or is dragged.
import { asPlayerError, PlayerError } from "./errors.js";
import type { Files } from "./files.js";
import type { VideoIndex } from "./decode.js";
import { stops } from "./modules.js";
import type { Ns, SoundState } from "./types.js";

/** The core module's `Video` of the sound's frames. */
export interface SoundIndex extends VideoIndex {
  readonly form: string;
  free(): void;
}

export interface SoundOptions {
  files: Files;
  changed(s: SoundState): void;
  /** Something may play now that couldn't before: the next frame should ask. */
  wake(): void;
  /** The core module stopped. */
  stopped(e: unknown): void;
}

/** What Opus decodes to; other sound is made to fit. */
const RATE = 48_000;
/** This much is given to the audio clock ahead of time. */
const AHEAD_NS = 1.5e9;
/** An Opus decoder is only right after it has had this much. */
const PREROLL_NS = 8e7;
/** Further apart than this, the sound begins anew at the playhead. */
const APART_NS = 8e7;
/** The playhead's speed changes by at most this share, which nobody sees, and by all of it when this far apart. */
const SLEW = 0.05;
const SLEW_NS = 4e7;
/** Times in a file are rounded: packets nearer than this to the end of the one before follow it without a gap. */
const JOIN_S = 0.004;
/** What is given to the audio clock and not heard yet takes at most about this much, counted with what a node takes. */
const MOST_HELD = 8 << 20;
const NODE_BYTES = 4096;
/** Packets that wait for the decoder. */
const MOST_QUEUED = 64;
/** The page gets its turn after this long. */
const BUSY_MS = 8;
/** Sound that is this late is left out. */
const LATE_NS = 5e8;
/** How long sound takes to come and go, against clicks. */
const FADE_S = 0.008;
/** The audio clock is stopped after this long without sound. */
const IDLE_MS = 3000;
/** A browser that lets the page play does so sooner than this. */
const BLOCKED_MS = 400;
/** Without an animation frame for this long no more is given: the browser may have stopped them, and the playhead with them. */
const AWAY_S = 1.5;
/** An audio device that was let go may take longer to come back. */
const AGAIN_MS = 2000;
/** A sound that had to begin anew twice within this is left out for as long. */
const RESTART_MS = 500;
/** Decoders lost one after another, without any sound between them, until the sound is given up. */
const MOST_BROKEN = 5;

/** The core module's name for 16 bits a sample as they are, which needs no decoder. */
const PCM = "pcm-s16";

interface Frame { chunk: number; index: number; tNs: Ns; offset: number; length: number; config: number }
interface Config { codec: string; sampleRate: number; channels: number; delayNs: number }

/** Sound without a break in its clock: `tNs` is heard when the audio clock is at `at`. */
interface Run {
  tNs: Ns;
  at: number;
  gain: GainNode;
  sources: Set<AudioBufferSourceNode>;
  /** Where the next buffer goes when it follows the last one. */
  end: number;
  over: AbortController;
  decoder: AudioDecoder | null;
  /** When the packets that the decoder has are, in the file. */
  times: Ns[];
  /** How much earlier than its frames' times it is played. */
  delayNs: Ns;
  /** Bytes of the buffers in `sources`. */
  held: number;
}

/**
 * The page's one audio clock, for all its players: a browser may refuse to open many. It stands still while none of
 * them wants to be heard, and is closed with the last one that had it.
 */
const page = { context: null as AudioContext | null, holders: new Set<Sound>(), busy: new Set<Sound>() };

export class Sound {
  readonly #o: SoundOptions;
  #index: SoundIndex | null = null;
  /** Its start is read, which is asked for once somebody listens. */
  #opened = false;
  /** Gives up the last look at what there is more of it. */
  #growing = new AbortController();
  #context: AudioContext | null = null;
  #volume: GainNode | null = null;
  #run: Run | null = null;
  #state: SoundState = { status: "none", message: null };
  #muted: boolean;
  #level: number;
  #disposed = false;
  /** The browser has let it play before. */
  #allowed = false;
  #asked = 0;
  #resuming = false;
  #idle: ReturnType<typeof setTimeout> | undefined;
  /** It was to be heard in the last frame. */
  #wanted = false;
  /** The audio clock at the last frame. */
  #followed = 0;
  #began = 0;
  #notBefore = 0;
  readonly #stop = new AbortController();
  #wakeUp: (() => void)[] = [];

  constructor(o: SoundOptions, muted: boolean, volume: number) {
    [this.#o, this.#muted, this.#level] = [o, muted, volume];
    const { signal } = this.#stop;
    document.addEventListener("visibilitychange", () => (document.hidden ? this.#end() : o.wake()), { signal });
    // Once the browser refused, whatever the viewer does next may be what it waits for.
    for (const type of ["pointerup", "keydown"]) {
      document.addEventListener(type, () => this.#asked > 0 && this.#wanted && this.#resume(true), { signal, capture: true });
    }
  }

  /**
   * Takes where the sound is, now or once more; undefined for none. Of the same file as before it reads what is new,
   * unless that was written `anew`. The index is freed here.
   */
  offer(index: SoundIndex | undefined, anew = false) {
    if (this.#disposed) return index?.free();
    if (!anew && index && index.form === this.#index?.form && this.#state.status !== "failed") {
      index.free();
      if (this.#opened) {
        this.#growing.abort("read anew");
        this.#growing = new AbortController();
        void this.#fetch(JSON.parse(this.#index.needMore()) as Need[], this.#growing.signal).then(() => this.#notify(), () => {});
      }
      return;
    }
    this.#growing.abort("read anew");
    this.#end();
    this.#index?.free();
    [this.#index, this.#opened] = [index ?? null, false];
    this.#tell(index ? "ready" : "none");
    this.#o.wake();
  }

  /** Call it while the viewer does something: that is when a browser lets sound begin. */
  arm() {
    if (this.#disposed || this.#muted || !this.#index || this.#state.status === "unsupported") return;
    this.#resume(true);
    this.#rest();
  }

  set muted(muted: boolean) {
    this.#muted = muted;
    if (muted) this.#end();
    this.#o.wake();
  }

  set volume(volume: number) {
    this.#level = volume;
    if (this.#context) this.#volume!.gain.setTargetAtTime(volume, this.#context.currentTime, FADE_S);
  }

  /**
   * How long the playhead goes for `ms` of the wall's clock, so that it stays with what is heard; at most `leap` when
   * nothing is. Sound goes on while the page is busy, as far as it was given ahead.
   */
  pace(tNs: Ns, ms: number, leap = Infinity): number {
    const apart = this.#apart(tNs + ms * 1e6);
    if (apart === null || Math.abs(apart) > APART_NS || ms * 1e6 > AHEAD_NS) return Math.min(leap, ms);
    return ms * (1 + SLEW * Math.max(-1, Math.min(1, apart / SLEW_NS)));
  }

  /** Once a frame: where the playhead is, and whether it goes at the recording's own speed. */
  follow(tNs: Ns, plays: boolean) {
    const wanted = plays && !this.#muted && !document.hidden && !!this.#index;
    // Whoever plays again tries again.
    if (wanted && !this.#wanted && this.#state.status === "failed") this.#tell("ready");
    this.#wanted = wanted;
    const { status } = this.#state;
    if (!wanted || status === "unsupported" || status === "failed") {
      return this.silence(wanted);
    }
    if (this.#context?.state !== "running") {
      this.#end();
      return this.#resume();
    }
    clearTimeout(this.#idle);
    this.#idle = undefined;
    page.busy.add(this);
    this.#followed = this.#context.currentTime;
    const apart = this.#apart(tNs);
    if (apart !== null && Math.abs(apart) <= APART_NS) return this.#notify();
    this.#end();
    const now = performance.now();
    // An audio device that stands still would have it begin in every frame.
    if (apart !== null && now - this.#began < RESTART_MS) this.#notBefore = now + RESTART_MS;
    if (now < this.#notBefore) return;
    this.#began = now;
    this.#start(tNs);
  }

  /** Ends it at once, whether or not an animation frame comes. The next one that wants it begins anew. */
  silence(wanted = false) {
    this.#wanted = wanted;
    this.#end();
    // Also when it was paused before any of it was heard.
    if (page.busy.has(this)) this.#rest();
  }

  dispose() {
    if (this.#disposed) return;
    this.#end();
    this.#disposed = true;
    // Not the default reason, here and above: Chrome keeps that DOMException, and with it the closed player.
    this.#stop.abort("closed");
    this.#growing.abort("closed");
    clearTimeout(this.#idle);
    this.#notify();
    this.#volume?.disconnect();
    this.#leave();
    if (page.holders.delete(this) && page.holders.size === 0) {
      void page.context?.close().catch(() => {});
      page.context = null;
    }
    this.#context = null;
    try {
      this.#index?.free();
    } catch {
      // A module that stopped can't free anything.
    }
    this.#index = null;
  }

  // ----- what is said of it

  #tell(status: SoundState["status"], message: string | null = null) {
    if (this.#disposed || (status === this.#state.status && message === this.#state.message)) return;
    this.#state = { status, message };
    this.#o.changed(this.#state);
  }

  #failed(e: unknown) {
    if (this.#disposed) return;
    this.#end();
    if (stops(e)) {
      this.dispose();
      return this.#o.stopped(e);
    }
    const { code, message } = asPlayerError(e, "decode");
    this.#tell(code === "decode" && e instanceof Unsupported ? "unsupported" : "failed", message);
  }

  // ----- the audio clock

  /** Makes the clock go; whether it does is seen in a later frame. `again`: the viewer does something, so ask again. */
  #resume(again = false) {
    if (typeof AudioContext === "undefined") return this.#tell("unsupported", "this browser has no Web Audio, which plays the sound");
    try {
      this.#context ??= this.#open();
    } catch (e) {
      return this.#failed(e);
    }
    const context = this.#context;
    page.busy.add(this);
    if (context.state === "running") return;
    const now = performance.now();
    this.#asked ||= now;
    if (again || !this.#resuming) {
      this.#resuming = true;
      // It stays open while the browser refuses.
      void context.resume().catch(() => {}).finally(() => (this.#resuming = false));
    }
    if (this.#asked > 0 && now - this.#asked > (this.#allowed ? AGAIN_MS : BLOCKED_MS)) this.#tell("blocked", "the browser plays sound once the page was clicked");
  }

  #open(): AudioContext {
    const context = (page.context ??= new AudioContext({ sampleRate: RATE, latencyHint: "interactive" }));
    page.holders.add(this);
    this.#volume = context.createGain();
    this.#volume.gain.value = this.#level;
    this.#volume.connect(context.destination);
    context.addEventListener("statechange", () => {
      this.#asked = 0;
      if (context.state !== "running") return this.#o.wake();
      this.#allowed = true;
      if (this.#state.status === "blocked") this.#tell("ready");
      this.#o.wake();
    }, { signal: this.#stop.signal });
    return context;
  }

  /** How much later than `tNs` what is heard now is; null when nothing plays. */
  #apart(tNs: Ns): number | null {
    const run = this.#run;
    return run && this.#reached(run) - tNs;
  }

  /** What leaves the speakers now was at the audio clock then. */
  #heardAt(): number {
    const c = this.#context!;
    return c.currentTime - (c.outputLatency || c.baseLatency || 0);
  }

  // ----- a run

  #start(tNs: Ns) {
    const gain = this.#context!.createGain();
    gain.connect(this.#volume!);
    gain.gain.value = 0;
    const run: Run = { tNs, at: this.#heardAt(), gain, sources: new Set(), end: -1, over: new AbortController(), decoder: null, times: [], delayNs: 0, held: 0 };
    this.#run = run;
    this.#feed(run).catch((e: unknown) => {
      if (this.#run === run) this.#failed(e);
    }).finally(() => {
      if (run.decoder && run.decoder.state !== "closed") run.decoder.close();
    });
  }

  #end() {
    const run = this.#run;
    this.#run = null;
    if (!run) return;
    run.over.abort("ended");
    const now = this.#context!.currentTime;
    run.gain.gain.cancelScheduledValues(now);
    run.gain.gain.setTargetAtTime(0, now, FADE_S / 3);
    for (const s of run.sources) s.stop(now + 2 * FADE_S);
    setTimeout(() => run.gain.disconnect(), 100);
    this.#rest();
    this.#notify();
  }

  #rest() {
    this.#idle ??= setTimeout(() => {
      this.#idle = undefined;
      this.#leave();
    }, IDLE_MS);
  }

  /** The audio clock stands still once no player wants it. */
  #leave() {
    page.busy.delete(this);
    if (page.busy.size === 0) void this.#context?.suspend().catch(() => {});
  }

  /** What the playhead has come to, by the sound. */
  #reached(run: Run): Ns {
    return run.tNs + (this.#heardAt() - run.at) * 1e9;
  }

  /** Decodes from the run's start on, and stays ahead of what is heard until the run is over. */
  async #feed(run: Run): Promise<void> {
    const { signal } = run.over;
    await this.#read(signal);
    let r: Frame | null = null;
    let last: Frame | null = null;
    let configured = -1;
    let broken = 0;
    let flushed = true;
    let rested = performance.now();
    while (!signal.aborted) {
      r ??= (last && (await this.#after(last, signal))) || (await this.#here(run, last));
      if (!r) {
        // The end, for now: a recording may still be made, and after a long silence nothing is found from before it.
        if (run.decoder?.state === "configured" && !flushed) {
          await run.decoder.flush().catch(() => {});
          // All is out. A packet that gave nothing moves none after it.
          run.times.length = 0;
        }
        flushed = true;
        await this.#change();
        continue;
      }
      if (performance.now() - rested > BUSY_MS) {
        await new Promise((done) => setTimeout(done));
        rested = performance.now();
      }
      await this.#room(run, r.tNs);
      if (signal.aborted) return;
      // What came too late isn't worth decoding.
      if (r.tNs - run.delayNs < this.#reached(run) - LATE_NS) r = (await this.#here(run, r)) ?? r;
      if (signal.aborted) return;
      const config = this.#config(r.config);
      const file = this.#index!.file(r.chunk)!;
      if (config.codec !== PCM) {
        if (run.decoder?.state !== "configured") {
          if (configured >= 0 && ++broken > MOST_BROKEN) throw new PlayerError("decode", "the sound is damaged");
          configured = -1;
          run.decoder = this.#decoder(run, () => (broken = 0));
        }
        if (configured !== r.config) {
          await this.#supported(r.config, config);
          if (signal.aborted) return;
          run.decoder.configure(this.#settings(r.config, config));
          configured = r.config;
        }
        const { bytes } = await this.#o.files.read(file, r.offset, r.offset + r.length, signal);
        if (signal.aborted) return;
        // A damaged packet closes the decoder, now or later.
        if (run.decoder.state === "configured") {
          run.times.push(r.tNs);
          run.decoder.decode(new EncodedAudioChunk({ type: "key", timestamp: Math.round(r.tNs / 1000), data: bytes as BufferSource }));
        }
        flushed = false;
      } else {
        const { bytes } = await this.#o.files.read(file, 0, null, signal);
        // A second at a time: a file may have many minutes.
        const second = config.sampleRate * config.channels * 2;
        // A file may have less than the list says: the rest is silence.
        const length = Math.min(r.length, bytes.length - (bytes.length % (config.channels * 2)));
        const gone = Math.floor((this.#reached(run) - (r.tNs - run.delayNs)) / 1e9);
        for (let n = Math.max(0, gone); n * second < length; n++) {
          await this.#room(run, r.tNs + n * 1e9);
          if (signal.aborted) return;
          this.#place(run, this.#pcm(bytes.subarray(n * second, Math.min((n + 1) * second, length)), config), r.tNs + n * 1e9);
        }
      }
      [last, r] = [r, null];
    }
  }

  /** The frame to begin with where the sound is now, when it comes after `last`. */
  async #here(run: Run, last: Frame | null): Promise<Frame | null> {
    const { signal } = run.over;
    const now = this.#reached(run);
    const some = await this.#found((i) => i.frameAt(Math.max(0, now)), signal);
    if (!some) return null;
    // How much earlier the sound is played than its frames' times say is the same for all of it.
    run.delayNs = this.#config(some.config).delayNs;
    const r = await this.#found((i) => i.frameAt(Math.max(0, now + run.delayNs - PREROLL_NS)), signal);
    return r && (!last || r.chunk > last.chunk || (r.chunk === last.chunk && r.index > last.index)) ? r : null;
  }

  /** Waits until a frame's time is near, and what was given before doesn't take up too much, whatever times a file says. */
  async #room(run: Run, tNs: Ns): Promise<void> {
    while (!run.over.signal.aborted && (this.#context!.currentTime - this.#followed > AWAY_S || tNs - run.delayNs - AHEAD_NS > this.#reached(run) || run.held > MOST_HELD
      || (run.decoder?.decodeQueueSize ?? 0) > MOST_QUEUED)) await this.#change();
  }

  #decoder(run: Run, heard: () => void): AudioDecoder {
    // Each packet comes out as one piece, in order. Which one it was can't be told by its `timestamp`: Chrome gives the
    // time of the first one and the samples since, which knows of no gap between two packets and no overlap, and of
    // none that is left out either.
    const times: Ns[] = (run.times = []);
    return new AudioDecoder({
      output: (data) => {
        const tNs = times.shift() ?? data.timestamp * 1000;
        if (this.#run === run && data.numberOfFrames > 0) {
          heard();
          const buffer = this.#context!.createBuffer(data.numberOfChannels, data.numberOfFrames, data.sampleRate);
          for (let c = 0; c < data.numberOfChannels; c++) data.copyTo(buffer.getChannelData(c), { planeIndex: c, format: "f32-planar" });
          this.#place(run, buffer, tNs);
        }
        data.close();
      },
      // Seen in its state: the next packet gets a new one.
      error: () => {},
    });
  }

  /** 16 bits a sample, little-endian, the channels in turn. */
  #pcm(bytes: Uint8Array, { sampleRate, channels }: Config): AudioBuffer {
    const n = Math.floor(bytes.length / 2 / channels);
    const buffer = this.#context!.createBuffer(channels, n, sampleRate);
    const samples = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    for (let c = 0; c < channels; c++) {
      const out = buffer.getChannelData(c);
      for (let i = 0; i < n; i++) out[i] = samples.getInt16(2 * (i * channels + c), true) / 32768;
    }
    return buffer;
  }

  /** Has the audio clock play a frame's buffer at the frame's time, or what is left of it. */
  #place(run: Run, buffer: AudioBuffer, tNs: Ns) {
    const context = this.#context!;
    let when = run.at + (tNs - run.delayNs - run.tNs) / 1e9;
    if (Math.abs(when - run.end) < JOIN_S) when = run.end;
    // On a sample of the clock: between two the browser would blend neighbors, and each seam would be heard.
    else when = Math.round(when * RATE) / RATE;
    run.end = when + buffer.duration;
    const from = Math.max(when, context.currentTime + 0.005, run.at);
    // The last of a packet isn't worth a start: by the next one the clock may have gone on.
    if (from >= run.end || (from > when && run.end - from < 0.005)) return;
    if (run.sources.size === 0) {
      run.gain.gain.cancelScheduledValues(from);
      run.gain.gain.setValueAtTime(0, from);
      run.gain.gain.linearRampToValueAtTime(1, from + FADE_S);
    }
    const source = context.createBufferSource();
    source.buffer = buffer;
    source.connect(run.gain);
    const bytes = buffer.length * buffer.numberOfChannels * 4 + NODE_BYTES;
    run.held += bytes;
    source.onended = () => {
      run.held -= bytes;
      run.sources.delete(source);
      source.disconnect();
      // More is given also while animation frames come seldom.
      this.#notify();
    };
    run.sources.add(source);
    source.start(from, from - when);
    if (this.#state.status !== "ready") this.#tell("ready");
  }

  // ----- finding frames, as `Video` does

  /** Each run asks anew for what the last one didn't get. */
  async #read(signal: AbortSignal): Promise<void> {
    while (!this.#opened) {
      const index = this.#index!;
      if (index.open()) this.#opened = true;
      else await this.#fetch(JSON.parse(index.need()) as Need[], signal);
      if (signal.aborted) return;
    }
  }

  async #fetch(needs: Need[], signal?: AbortSignal): Promise<void> {
    const index = this.#index;
    await Promise.all(needs.map(async ({ file, start, end }) => {
      const { bytes, total } = await this.#o.files.read(file, start, end, signal);
      if (!index || this.#index !== index) throw gone();
      index.feed(file, start, bytes, total);
    }));
  }

  async #found(question: (index: SoundIndex) => Float64Array | undefined, signal: AbortSignal): Promise<Frame | null> {
    for (;;) {
      if (signal.aborted || !this.#index) return null;
      const a = question(this.#index);
      if (a) {
        const [chunk, index, tNs, , offset, length, config] = a;
        return { chunk, index, tNs, offset, length, config };
      }
      const needs = JSON.parse(this.#index.need()) as Need[];
      if (needs.length === 0) return null;
      await this.#fetch(needs, signal);
    }
  }

  #after({ chunk, index }: Frame, signal: AbortSignal): Promise<Frame | null> {
    return this.#found((i) => i.next(chunk, index), signal);
  }

  #config(n: number): Config {
    return JSON.parse(this.#index!.config(n)!) as Config;
  }

  #settings(n: number, { codec, sampleRate, channels }: Config): AudioDecoderConfig {
    // Given an `OpusHead`, Chrome leaves out what the encoder put before the sound, wherever decoding begins; `delayNs`
    // counts that already. Stereo needs none, and then every browser gives all of a packet.
    const description = channels > 2 ? this.#index!.description(n) : undefined;
    return { codec, sampleRate, numberOfChannels: channels, ...(description ? { description: description as BufferSource } : {}) };
  }

  async #supported(n: number, config: Config): Promise<void> {
    if (typeof AudioDecoder === "undefined") throw new Unsupported("this browser has no WebCodecs for sound");
    const { supported } = await AudioDecoder.isConfigSupported(this.#settings(n, config)).catch(() => ({ supported: false }));
    if (!supported) throw new Unsupported(`this browser can't decode ${config.codec} with ${config.channels} channels`);
  }

  // ----- waiting

  #notify() {
    for (const f of this.#wakeUp.splice(0)) f();
  }

  /** Until the next frame, until a run ends, or until there is more of the sound. */
  #change(): Promise<void> {
    return new Promise((done) => this.#wakeUp.push(done));
  }
}

interface Need { file: string; start: number; end: number | null }

class Unsupported extends PlayerError {
  constructor(message: string) {
    super("decode", message);
  }
}

const gone = () => new PlayerError("fetch", "the recording has other sound now");
