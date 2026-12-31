// Stand-ins for WebCodecs, whose decoder answers when a test says so, and for a server.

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
