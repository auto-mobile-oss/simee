// Stand-ins for WebCodecs, whose decoder answers when a test says so, for the page's sound, and for a server.

/** Every frame and decoder made, so that a test can count those that weren't closed. */
export class Codecs {
  frames = [];
  decoders = [];
  /** Gives a frame as soon as its chunk comes; else `release` gives them. */
  auto = true;
  /** Chunks that wait for `release`. */
  waiting = [];
  /** How many frames the decoder keeps until it is flushed. */
  keeps = 0;
  codedWidth = 100;
  /** Given an array, a flush gives nothing and ends when a test calls what it puts there. */
  flushing = null;
  /** Fails at a chunk for which this is true. */
  breaks = () => false;

  get openFrames() {
    return this.frames.filter((f) => !f.closed).length;
  }

  get openDecoders() {
    return this.decoders.filter((d) => d.state !== "closed").length;
  }

  /** Takes the newest open decoder away, as a browser does with one that has nothing to do. */
  reclaim() {
    const d = this.decoders.findLast((d) => d.state === "configured");
    d.close();
    d.o.error(new Error("Codec reclaimed due to inactivity."));
  }

  release(n = Infinity) {
    for (const give of this.waiting.splice(0, n)) give();
  }

  /** Puts the stand-ins in the place of the browser's; the answer takes them away. */
  install() {
    const all = this;
    class Chunk {
      constructor(o) {
        Object.assign(this, o);
      }
    }
    class Decoder {
      state = "unconfigured";
      #age = 0;
      #needsKey = true;
      constructor(o) {
        this.o = o;
        all.decoders.push(this);
      }
      static async isConfigSupported(config) {
        return { supported: config.codec !== "none", config };
      }
      configure(config) {
        Object.assign(this, { config, state: "configured" });
        this.#needsKey = true;
      }
      decode(chunk) {
        if (this.state !== "configured") throw new Error(`decode while ${this.state}`);
        if (this.#needsKey && chunk.type !== "key") throw new Error("a key frame is required after configure() or flush()");
        this.#needsKey = false;
        const age = this.#age;
        const give = () => {
          if (age !== this.#age || this.state !== "configured") return;
          if (all.breaks(chunk)) {
            this.state = "closed";
            return this.o.error(new Error("a damaged frame"));
          }
          const frame = { timestamp: chunk.timestamp, displayWidth: 100, displayHeight: 200, codedWidth: all.codedWidth, codedHeight: 200, data: chunk.data, closed: false, close: () => (frame.closed = true) };
          all.frames.push(frame);
          this.o.output(frame);
        };
        if (all.keeps > 0) {
          all.waiting.push(give);
          while (all.waiting.length > all.keeps) queueMicrotask(all.waiting.shift());
        } else if (all.auto) queueMicrotask(give);
        else all.waiting.push(give);
      }
      async flush() {
        this.#needsKey = true;
        if (all.flushing) return new Promise((done) => all.flushing.push(done));
        all.release();
        await new Promise((done) => setTimeout(done));
      }
      reset() {
        this.#age++;
        this.state = "unconfigured";
      }
      close() {
        this.#age++;
        this.state = "closed";
      }
    }
    const before = [globalThis.VideoDecoder, globalThis.EncodedVideoChunk];
    Object.assign(globalThis, { VideoDecoder: Decoder, EncodedVideoChunk: Chunk });
    return () => Object.assign(globalThis, { VideoDecoder: before[0], EncodedVideoChunk: before[1] });
  }
}

/** Web Audio with a clock that a test moves, and an `AudioDecoder` that gives `packet` seconds of ones for each packet. */
export class Speakers {
  /** The audio clock, in seconds. */
  now = 0;
  latency = 0;
  /** The browser lets the page play. */
  allowed = true;
  /** Every buffer given to the clock: when it starts, from where in it, how long it plays, and when it was stopped. */
  played = [];
  /** Those that haven't ended. */
  sounding = new Set();
  contexts = [];
  decoders = [];
  packet = 0.02;
  /** The decoder gives nothing, and its queue grows. */
  slow = false;
  /** A packet that closes the decoder. */
  breaks = () => false;

  /** What would be heard between two times of the clock, joined where there is no gap: `[from, to]`. */
  heard() {
    const out = [];
    for (const { from, to } of this.played.filter((p) => p.to > p.from).sort((a, b) => a.from - b.from)) {
      const last = out.at(-1);
      if (last && Math.abs(from - last[1]) < 1e-6) last[1] = to;
      else out.push([from, to]);
    }
    return out;
  }

  install() {
    const all = this;
    const param = () => ({ value: 1, calls: [], cancelScheduledValues() {}, setValueAtTime() {}, linearRampToValueAtTime() {}, setTargetAtTime(v) { this.value = v; } });
    const node = () => ({ connect() {}, disconnect() {}, gain: param() });
    class Context extends EventTarget {
      state = "suspended";
      destination = node();
      constructor(o) {
        super();
        this.sampleRate = o.sampleRate;
        all.contexts.push(this);
      }
      get currentTime() {
        for (const s of all.sounding) if (s.entry.to <= all.now && all.sounding.delete(s)) queueMicrotask(() => s.onended?.());
        return all.now;
      }
      get outputLatency() {
        return all.latency;
      }
      #to(state) {
        if (this.state === state || this.state === "closed") return;
        this.state = state;
        this.dispatchEvent(new Event("statechange"));
      }
      async resume() {
        if (!all.allowed) return new Promise(() => {});
        this.#to("running");
      }
      async suspend() {
        this.#to("suspended");
      }
      async close() {
        this.#to("closed");
      }
      createGain() {
        return (this.last = node());
      }
      createBuffer(channels, length, sampleRate) {
        const data = Array.from({ length: channels }, () => new Float32Array(length));
        return { duration: length / sampleRate, length, sampleRate, numberOfChannels: channels, getChannelData: (c) => data[c] };
      }
      createBufferSource() {
        const source = {
          connect() {}, disconnect() {},
          start(when, offset) {
            if (when < all.now) throw new Error(`late by ${all.now - when}`);
            this.entry = { from: when, offset, to: when + this.buffer.duration - offset, buffer: this.buffer };
            all.played.push(this.entry);
            all.sounding.add(this);
          },
          stop(at) {
            this.entry.to = Math.min(this.entry.to, at);
          },
        };
        return source;
      }
    }
    class Decoder {
      state = "unconfigured";
      constructor(o) {
        this.o = o;
        all.decoders.push(this);
      }
      static async isConfigSupported(config) {
        return { supported: config.codec !== "none", config };
      }
      configure(config) {
        Object.assign(this, { config, state: "configured" });
      }
      decode(chunk) {
        if (this.state !== "configured") throw new Error(`decode while ${this.state}`);
        if (all.slow) return void this.decodeQueueSize++;
        queueMicrotask(() => {
          if (this.state !== "configured") return;
          // As Chrome does: the first packet's time, and from there on the samples.
          this.at ??= chunk.timestamp;
          if (all.breaks(chunk)) {
            this.state = "closed";
            return this.o.error(new Error("a damaged packet"));
          }
          const n = Math.round(all.packet * 48000);
          const timestamp = this.at;
          this.at += all.packet * 1e6;
          this.o.output({ timestamp, numberOfFrames: n, numberOfChannels: 2, sampleRate: 48000, copyTo: (to) => to.fill(1), close() {} });
        });
      }
      async flush() {}
      decodeQueueSize = 0;
      close() {
        this.state = "closed";
      }
    }
    class Chunk {
      constructor(o) {
        Object.assign(this, o);
      }
    }
    const own = { AudioContext: Context, AudioDecoder: Decoder, EncodedAudioChunk: Chunk };
    const before = Object.keys(own).map((k) => [k, globalThis[k]]);
    Object.assign(globalThis, own);
    return () => Object.assign(globalThis, Object.fromEntries(before));
  }
}

/** A `RecordingSource` over bytes in memory. `log` has each request; `answer` may answer one itself. */
export function memorySource(files, { ranges = true, answer = () => undefined } = {}) {
  const log = [];
  return {
    log,
    files,
    async read(path, range, signal) {
      log.push(range ? `${path} ${range.start}-${range.end}` : path);
      const own = await answer(path, range, signal, log.length);
      if (own) return own;
      const bytes = files[path];
      if (!bytes) return new Response(null, { status: 404 });
      const headers = { ETag: `"${bytes.length}-${bytes[0]}"` };
      if (!range || !ranges) return new Response(bytes, { headers });
      if (range.start >= bytes.length) return new Response(null, { status: 416, headers: { "Content-Range": `bytes */${bytes.length}` } });
      const end = Math.min(range.end, bytes.length);
      return new Response(bytes.slice(range.start, end), { status: 206, headers: { ...headers, "Content-Range": `bytes ${range.start}-${end - 1}/${bytes.length}` } });
    },
  };
}
