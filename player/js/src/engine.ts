// The player without a page around it: files, clock, decoder, stage and timeline behind the `Player` interface. What
// changes now and then is in `getState`, what changes every frame goes to `onTick`: a page can follow both without
// drawing itself anew for each frame.
import { type Picture, type Shown, type Sought, Video } from "./decode.js";
import { asPlayerError, CLOSED, PlayerError, visible } from "./errors.js";
import { Events, Listeners } from "./events.js";
import { Files } from "./files.js";
import { type LanePlace, Lanes } from "./lanes.js";
import { type CoreModule, loadCore, stops } from "./modules.js";
import { afterPaint, channels, readTheme, watchTheme } from "./page.js";
import { Solid } from "./scene.js";
import { Sound } from "./sound.js";
import { Stage } from "./stage.js";
import { sourceOf } from "./tar.js";
import type {
  CameraMode, ClientRow, Display, ErrorCode, Hover, LaneInfo, Ns, Player, PlayerEvents, PlayerOptions, PlayerState, PlayerStats,
  SelectedRow, Theme, Tick, Track, VideoPart, ViewSetting,
} from "./types.js";

const MANIFEST = "manifest.json";
/** The clock never leaps further than this in one frame: a hidden page has none for minutes. */
const LEAP_MS = 250;
/** The time in the state changes this often while playing. */
const COARSE_MS = 250;
/** A selected row is looked for among this many at its time. */
const SAME_TIME = 1000;
/** What a client's `end` says, and so may change in the row of an open span or call. */
const ENDS = new Set(["open", "d", "ok", "result", "error", "data", "redacted"]);
/** Playing waits this long before the state says so. */
const WAIT_MS = 250;
/**
 * A running recording is read again after this long, or after this many times what the last reading took: the core
 * module reads every row again on the page's thread.
 */
const LIVE_MS = 10_000;
const LIVE_SHARE = 20;
/** A bundle that changes more than three times in this long, and says the same, is a host that says `changed` to all. */
const AGAIN_MS = 60_000;

interface Info {
  label: string | null;
  device: string;
  live: boolean;
  durationNs: Ns;
  displays: { name: string; width: number; height: number }[];
  video: {
    state: string;
    width: number;
    height: number;
    pictures: { tNs: Ns; display: string | null; width: number; height: number; rect: [number, number, number, number] | null }[];
  } | null;
}

interface Names { displays: string[]; postures: string[]; screens: string[] }

const isDisplay = (name: string | null | undefined): name is Display => name === "inner" || name === "outer";
const same = (a: Uint8Array, b: Uint8Array) => a.length === b.length && a.every((v, i) => v === b[i]);

export function createPlayer(o: PlayerOptions): Player {
  return new Engine(o);
}

class Engine implements Player {
  readonly #events = new Events();
  readonly #files: Files;
  /** A bundle made while the recording ran stays as it is. */
  readonly #grows: boolean;
  readonly #stage: Stage;
  readonly #lanes: Lanes;
  readonly #solid: Solid;
  readonly #sound: Sound;
  readonly #stop = new AbortController();
  readonly #subscribers = new Listeners<void>();
  readonly #tickers = new Listeners<Tick>();
  readonly #hoverers = new Listeners<Hover | null>();
  #state: PlayerState;
  /** The page's variables are read when there is none. */
  #theme: Theme | null;
  #background = "#ffffff";
  #disposed = false;

  #core: CoreModule | null = null;
  #names: Names = { displays: [], postures: [], screens: [] };
  #recording: InstanceType<CoreModule["Recording"]> | null = null;
  #timeline: InstanceType<CoreModule["Timeline"]> | null = null;
  #index: InstanceType<CoreModule["Video"]> | null = null;
  #video: Video | null = null;
  #memory: WebAssembly.Memory | null = null;
  #manifest = new Uint8Array();
  #info: Info | null = null;
  /** The picture can be asked for. */
  readonly #opened: Promise<void>;
  /** The rows have their numbers. */
  readonly #ready: Promise<void>;
  /** Why nothing can be shown any more. */
  #ended: PlayerError | null = null;
  /** The state's error when it is the video's. */
  #videoError: PlayerState["error"] = null;
  /** The recording is read again: a file isn't there any more, or isn't what it was. */
  #reopening: Promise<boolean> | null = null;
  /** When a changed bundle had the same manifest. */
  #again: number[] = [];
  /** The tracks being read. One at a time: the core module takes a file's bytes in their order. */
  #reading: Promise<unknown> = Promise.resolve();
  #liveTimer: ReturnType<typeof setTimeout> | undefined;

  #raf = 0;
  /** The last animation frame, and the shortest time between two of late. */
  #before = 0;
  #between = 1000 / 60;
  /** Since when playing waits for bytes. */
  #waiting: number | null = null;
  #told = { tNs: -1, playing: false, at: 0 };
  /** Rows were read since the last tick: the device may have been held otherwise than it said. */
  #reread = false;
  /** A time dragged to, sought in the next frame. */
  #scrub: Ns | null = null;
  /** Where the drag began, and whether playing goes on after it. */
  #dragged: Ns = 0;
  #resume = false;
  /** Where the last step goes, until its frame is there or something else moves the playhead. */
  #stepped: Promise<{ tNs: Ns; moves: boolean }> | null = null;
  /** Goes up when something other than a step moves the playhead. */
  #turn = 0;
  /** The drag after whose seek playing goes on, unless something else comes first. */
  #resuming: object | null = null;
  /** The time asked for before the recording was there. */
  #asked: Ns | null = null;

  /** The time of the frame on each glass; null for dark. */
  readonly #glass = new Map<Display, Ns | null>();
  /** The glass that is on. */
  #live: Display | null = null;
  /** The time that the scene is drawn at. Until a seek's frame is there, which may fail, it stays with the one on the glass. */
  #seen: Ns | null = null;
  /**
   * Those that went off while playing: a frame before their last may be on them, when that came too late. Finding it takes
   * the decoder's time, so it waits until the playhead rests.
   */
  readonly #passed = new Set<Display>();
  #filling: Promise<void> | null = null;
  /** The glasses whose picture couldn't be had. The next jump tries again. */
  readonly #dark = new Set<Display>();

  constructor(o: PlayerOptions) {
    this.#theme = o.theme ?? null;
    this.#files = new Files(sourceOf(o));
    this.#grows = typeof o.src === "string" ? !o.bundle : "read" in o.src;
    this.#stage = new Stage({ click: () => this.#toggle(), shown: () => this.#colors() });
    this.#solid = this.#makeSolid(o);
    this.#state = {
      status: "loading", error: null, title: "", live: false, durationNs: 0, tNs: 0, playing: false, buffering: false, rate: 1,
      ...this.#solid.state, displays: [], lanes: [], ruler: 0, laneGap: 0, video: [], metrics: [], span: { t0: 0, t1: 0, whole: true },
      range: null, selected: null, sound: { status: "none", message: null }, muted: o.muted ?? false, volume: Math.min(1, Math.max(0, o.volume ?? 1)),
    };
    this.#lanes = new Lanes({
      scrub: (t, phase) => this.#drag(t, phase),
      pick: ({ lane, tNs, row }) => {
        if (row === null) void this.seek(tNs);
        else this.select({ track: lane as Track, row });
      },
      range: (a, b) => this.selectRange({ t0: a, t1: b }),
      hover: (h) => this.#hoverers.tell(h),
      invalidate: () => this.#wake(),
      moved: () => this.#spanChanged(),
      shown: () => this.#colors(),
    });
    if (this.#theme) this.#lanes.theme(this.#theme);
    watchTheme(() => this.#colors(), this.#stop.signal);

    this.#sound = new Sound({
      files: this.#files, changed: (sound) => this.#set({ sound }), wake: () => this.#wake(), stopped: (e) => this.#fail(e),
    }, this.#state.muted, this.#state.volume);

    let rows: Promise<void> | undefined;
    this.#opened = this.#open((r) => (rows = r));
    this.#ready = this.#opened.then(() => rows);
    this.#ready.then(() => this.#isReady(), (e: unknown) => this.#fail(e));
  }

  get stage(): HTMLElement {
    return this.#stage.root;
  }

  get timeline(): HTMLElement {
    return this.#lanes.root;
  }

  // ----- opening

  async #open(rows: (reading: Promise<void>) => void) {
    const [core, manifest] = await Promise.all([
      loadCore().catch((e: unknown) => {
        throw asPlayerError(e, "fetch");
      }),
      this.#readManifest(),
    ]);
    if (this.#disposed) return;
    this.#core = core;
    this.#names = JSON.parse(core.names()) as Names;
    this.#memory = (await core.default()).memory;
    if (this.#disposed) return;
    try {
      this.#recording = new core.Recording(manifest);
      this.#timeline = new core.Timeline(this.#recording, 600);
    } catch (e) {
      throw asPlayerError(e, "format");
    }
    this.#manifest = manifest;
    this.#lanes.open(core, this.#recording, this.#timeline);
    this.#metricsChanged();
    this.#learn();
    const reading = this.#readRows();
    this.#reading = reading.catch(() => {});
    rows(reading);
    this.#offerSound();
    // Its failure leaves the rows and the clock.
    await this.#openVideo().catch((e: unknown) => this.#videoFailed(e));
  }

  async #readManifest(): Promise<Uint8Array<ArrayBuffer>> {
    return new Uint8Array((await this.#files.read(MANIFEST, 0, null)).bytes);
  }

  /** Takes what the recording says of itself. */
  #learn() {
    const [r, timeline] = [this.#recording!, this.#timeline!];
    const info = (this.#info = JSON.parse(r.info()) as Info);
    timeline.resize(r);
    const seen = new Set(info.video?.pictures.map((p) => p.display).filter(isDisplay));
    const own = new Map(info.displays.filter((d) => isDisplay(d.name)).map((d) => [d.name as Display, d]));
    // A screen that the video never shows has no glass here.
    const names = (["outer", "inner"] as const).filter((d) => seen.has(d));
    const shown: Display[] = names.length > 0 ? names : ["inner"];
    if (shown.join() !== this.#stage.displays.join()) {
      this.#stage.open(shown.map((name) => ({ name, own: own.get(name) ?? null })));
      if (this.#live && !shown.includes(this.#live)) this.#live = null;
      // Another screen came: this one's picture stays, and the other gets its last.
      if (this.#live) void this.#redraw();
    }
    const displays = own.size > 0 ? [...own.keys()] : shown;
    const pictures = info.video?.pictures ?? [];
    const video = pictures.map(({ tNs, display, width, height }, i): VideoPart => ({
      t0: tNs, t1: pictures[i + 1]?.tNs ?? Math.max(tNs, r.durationNs), display: isDisplay(display) ? display : null, width, height,
    }));
    // One without a fold needs no list of what it shows.
    if (info.video && video.length === 0) video.push({ t0: 0, t1: r.durationNs, display: null, width: info.video.width, height: info.video.height });
    // All of a running recording, over and over, stays all of it.
    const { range, durationNs: was } = this.#state;
    if (range?.loop && range.t0 === 0 && range.t1 === was && r.durationNs > was) {
      r.selectRange(0, r.durationNs);
      this.#rangeChanged();
    }
    this.#lanes.parts = video;
    this.#set({ title: visible(info.label ?? info.device), live: info.live && this.#grows, durationNs: r.durationNs, displays, video });
    this.#spanChanged();
    this.#lanesChanged();
  }

  /** Reads what is new of the tracks, all at once. One that can't be read keeps the rows it had, and says so. */
  async #readRows(): Promise<void> {
    const r = this.#recording!;
    const files = JSON.parse(r.files()) as { path: string; have: number }[];
    const failed: PlayerError[] = [];
    const attempt = (f: () => void) => {
      if (this.#disposed) throw new PlayerError("fetch", "the player was closed");
      try {
        f();
      } catch (e) {
        throw stops(e) ? e : asPlayerError(e, "format");
      }
    };
    await Promise.all(files.map(async ({ path, have }, i) => {
      try {
        // A bundle that was exported again needn't begin with the rows that were there.
        const found = await this.#files.stream(path, this.#grows ? have : 0, (start, bytes) => attempt(() => r.feed(i, start, bytes)));
        if (found) attempt(() => r.end(i));
      } catch (e) {
        if (stops(e)) throw e;
        failed.push(asPlayerError(e, "fetch"));
      }
    }));
    if (this.#disposed) return;
    try {
      r.finish();
    } catch (e) {
      if (stops(e)) throw e;
      failed.push(asPlayerError(e, "format"));
    }
    this.#learn();
    this.#findSelected(r);
    this.#reread = true;
    this.#wake();
    const changed = failed.find((e) => e.code === "changed");
    if (changed && !this.#reopening) void this.#reopen(changed);
    else if (failed.length > 0) this.#tell(failed[0]);
  }

  async #openVideo(): Promise<void> {
    if (!this.#info?.video) return;
    const recording = this.#recording!;
    let index: InstanceType<CoreModule["Video"]>;
    try {
      index = new this.#core!.Video(recording, null);
    } catch (e) {
      throw asPlayerError(e, "format");
    }
    let video: Video;
    try {
      video = await Video.open({
        files: this.#files, index, picture: (t) => this.#pictureAt(t), onFrame: (s, sought) => this.#shown(s, sought), onError: (e) => this.#videoFailed(e),
        onRest: () => this.#wake(),
      });
    } catch (e) {
      index.free();
      throw e;
    }
    if (this.#disposed) {
      video.dispose();
      return index.free();
    }
    this.#closeVideo();
    [this.#video, this.#index] = [video, index];
    // A frame of the same time may be another picture now.
    this.#glass.clear();
    this.#dark.clear();
    this.#passed.clear();
    if (this.#asked !== null) recording.seek(this.#asked);
    this.#asked = null;
    if (recording.playing) video.play();
    // Its failure is `onError`'s to tell.
    await video.seek(recording.tNs).catch(() => {});
    await this.#reach().catch(() => {});
  }

  /** Its failure is told in the state, and never stops the picture. */
  #offerSound(anew = false) {
    try {
      this.#sound.offer(this.#core!.Video.sound(this.#recording!), anew);
    } catch (e) {
      if (stops(e)) this.#fail(e);
      else this.#set({ sound: { status: "failed", message: asPlayerError(e, "format").message } });
    }
  }

  #closeVideo() {
    this.#video?.dispose();
    this.#index?.free();
    this.#video = this.#index = null;
  }

  #pictureAt(frameTNs: Ns): Picture | null {
    const i = this.#recording?.pictureAt(frameTNs);
    const p = i === undefined ? undefined : this.#info?.video?.pictures[i];
    if (!p) return null;
    const [x, y, width, height] = p.rect ?? [0, 0, 0, 0];
    return { display: isDisplay(p.display) ? p.display : this.#stage.displays[0], rect: p.rect && { x, y, width, height } };
  }

  #isReady() {
    const r = this.#recording;
    if (this.#disposed || !r) return;
    const rows = (JSON.parse(r.lanes()) as { count: number }[]).reduce((n, l) => n + l.count, 0);
    const { durationNs } = r;
    this.#set({ status: "ready" });
    this.#events.emit("ready", { durationNs, displays: this.#state.displays, rows });
    this.#solid.start();
    this.#follow(LIVE_MS);
  }

  // ----- failures

  #tell(e: PlayerError) {
    if (this.#disposed) return;
    this.#set({ error: e.told });
    this.#events.emit("error", e.told);
  }

  /** Nothing more can be shown. */
  #fail(e: unknown, code: ErrorCode = "fetch") {
    if (this.#disposed || this.#ended) return;
    const stopped = stops(e);
    const error = (this.#ended = stopped ? new PlayerError("format", "The recording's reader stopped. Load the page again.", e) : asPlayerError(e, code));
    clearTimeout(this.#liveTimer);
    cancelAnimationFrame(this.#raf);
    this.#raf = 0;
    // The last picture stays on screen.
    if (stopped) this.#video?.dispose();
    this.#sound.dispose();
    this.#set({ status: "failed", playing: false, buffering: false });
    this.#solid.end();
    this.#tell(error);
  }

  #videoFailed(e: unknown) {
    if (this.#disposed) return;
    if (stops(e)) return this.#fail(e);
    const error = asPlayerError(e, "decode");
    // Segments are gone once a recording has its WebM, and a file may have been written anew.
    if (error.code === "missing" || error.code === "changed") {
      // While that is found out, the old video's other seeks fail in the same way: they are made again after it.
      if (!this.#reopening) void this.#reopen(error);
      return;
    }
    this.#pause(false);
    this.#tell(error);
    this.#videoError = this.#state.error;
  }

  /** A picture came: the video's failure is over. A track's stays. */
  #showsAgain() {
    if (this.#videoError && this.#state.error === this.#videoError) this.#set({ error: null });
    this.#videoError = null;
  }

  /** Reads the manifest again and goes on at the same time. When it says what it said before, `cause` is told, and the answer is false. */
  #reopen(cause: PlayerError): Promise<boolean> {
    return (this.#reopening ??= (async () => {
      try {
        await this.#reading;
        this.#files.forget();
        if (!(await this.#update())) {
          // The same recording exported again has its files elsewhere in the tar. A host that always says `changed` ends here.
          const now = performance.now();
          this.#again = this.#again.filter((t) => now - t < AGAIN_MS);
          if (this.#disposed || this.#grows || cause.code !== "changed" || this.#again.length >= 3) throw cause;
          this.#again.push(now);
          this.#recording!.update(this.#manifest);
        }
        await this.#readRows();
        if (this.#disposed) return true;
        this.#solid.renew();
        // Who heard of the view may have closed the player.
        if (this.#disposed) return true;
        this.#offerSound(true);
        await this.#openVideo();
        return true;
      } catch (e) {
        if (stops(e)) this.#fail(e);
        else if (!this.#disposed) {
          this.#pause(false);
          this.#tell(asPlayerError(e, "fetch"));
          this.#videoError = this.#state.error;
        }
        return false;
      } finally {
        this.#reopening = null;
      }
    })());
  }

  /** Fetches the manifest and gives it to the core module; whether it is another. */
  async #update(): Promise<boolean> {
    const manifest = await this.#readManifest();
    if (this.#disposed || same(manifest, this.#manifest)) return false;
    this.#recording!.update(manifest);
    this.#manifest = manifest;
    return true;
  }

  // ----- a recording that is still being made

  #follow(ms: number) {
    clearTimeout(this.#liveTimer);
    if (this.#disposed || this.#ended || !this.#state.live) return;
    this.#liveTimer = setTimeout(async () => {
      const before = performance.now();
      if (!document.hidden && !this.#reopening) {
        // What fails is tried again next time.
        this.#reading = this.#grow().catch((e: unknown) => stops(e) && this.#fail(e));
        await this.#reading;
      }
      this.#follow(Math.max(LIVE_MS, LIVE_SHARE * (performance.now() - before)));
    }, ms);
  }

  async #grow() {
    const was = this.#info?.video?.state;
    // The rows may have grown under the same manifest.
    if (!(await this.#update())) {
      if (this.#disposed) return;
      this.#recording!.update(this.#manifest);
    }
    // The video before the state says how long the recording is now: a seek to there needs its frames.
    const failed = await this.#video?.grow().then(() => null, (e: unknown) => ({ e }));
    if (this.#disposed) return;
    await this.#readRows();
    if (this.#disposed) return;
    this.#offerSound();
    if (!this.#video || this.#info?.video?.state !== was) await this.#openVideo().catch((e: unknown) => this.#videoFailed(e));
    else if (failed) throw failed.e;
    else await this.#reach();
  }

  /** A running recording's manifest is behind its video, which says itself how far it goes. */
  async #reach() {
    if (!this.#info?.live) return;
    const last = await this.#video?.last();
    if (this.#disposed || !last) return;
    this.#recording!.reach(last);
    this.#learn();
  }

  // ----- the state

  readonly getState = () => this.#state;

  readonly subscribe = (f: () => void) => this.#subscribers.add(f);

  #set(change: Partial<PlayerState>) {
    if (this.#disposed) return;
    this.#state = { ...this.#state, ...change };
    this.#subscribers.tell();
  }

  onTick(f: (t: Tick) => void): () => void {
    const off = this.#tickers.add(f);
    if (this.#recording) f(this.#tick());
    return off;
  }

  onHover(f: (h: Hover | null) => void): () => void {
    return this.#hoverers.add(f);
  }

  #tick(): Tick {
    const r = this.#recording!;
    const { tNs, durationNs } = r;
    const held = r.stateAt(tNs);
    let device: Tick["device"] = null;
    if (held) {
      const [, angle, moving, display, posture] = held;
      const on = this.#names.displays[display];
      device = {
        angle: Number.isNaN(angle) ? null : angle,
        moving: moving === 1,
        display: on === "both" || isDisplay(on) ? on : null,
        posture: this.#names.postures[posture] ?? null,
      };
    }
    return { tNs, time: this.#core!.clock(tNs), share: durationNs > 0 ? tNs / durationNs : 0, device };
  }

  // ----- the one loop

  #wake() {
    if (!this.#disposed && this.#state.status !== "failed") this.#raf ||= requestAnimationFrame(this.#frame);
  }

  readonly #frame = (now: number) => {
    this.#raf = 0;
    const r = this.#recording;
    if (this.#disposed || !r) return;
    try {
      this.#step(r, now);
    } catch (e) {
      this.#fail(e, "format");
    }
  };

  #step(r: InstanceType<CoreModule["Recording"]>, now: number) {
    const video = this.#video;
    const passed = now - this.#before;
    if (this.#scrub !== null) {
      r.seek(this.#scrub);
      this.#scrub = null;
      video?.seek(r.tNs).catch(() => {});
    } else if (r.playing) {
      // Slowly up, at once down: the display's own time between frames, which moving to another display changes.
      if (passed > 2) this.#between = Math.min(this.#between * 1.02, passed);
      // The clock waits for bytes, but not for a slow decoder.
      if (this.#waiting === null) r.advance(this.#sound.pace(r.tNs, passed, LEAP_MS) * 1e6);
      const ticked = video?.tick(r.tNs, { rate: r.rate, now: performance.now(), gap: passed > 1.5 * this.#between });
      if (this.#disposed) return;
      if (ticked === "buffering") this.#waiting ??= now;
      else this.#waiting = null;
      // At the end the last frame may still be on its way.
      if (!r.playing) this.#rest();
      this.#lanes.follow(r.tNs);
    }
    if (!r.playing) this.#waiting = null;
    this.#sound.follow(r.tNs, r.playing && r.rate === 1 && this.#waiting === null);
    const buffering = this.#waiting !== null && now - this.#waiting > WAIT_MS;
    if (buffering !== this.#state.buffering) this.#set({ buffering });
    // Whoever follows the state may have closed the player.
    if (this.#disposed) return;
    this.#before = now;
    const { playing, tNs } = r;
    if (tNs !== this.#told.tNs || playing !== this.#told.playing) {
      const coarse = !playing || playing !== this.#told.playing || now - this.#told.at > COARSE_MS;
      this.#told = { tNs, playing, at: coarse ? now : this.#told.at };
      if (coarse) this.#set({ tNs, playing });
      if (this.#disposed) return;
      if (this.#tickers.size > 0) this.#tickers.tell(this.#tick());
      this.#events.emit("timeupdate", { tNs, playing });
      // A listener may have closed the player.
      if (this.#disposed) return;
    } else if (this.#reread) {
      this.#tickers.tell(this.#tick());
      if (this.#disposed) return;
    }
    this.#reread = false;
    const s = this.#state.selected;
    this.#lanes.frame(s && { lane: s.track, row: s.row });
    const more = this.#solid.frame();
    // Whoever heard of the view or its camera may have closed the player.
    if (!this.#disposed && !this.#ended && (more || r.playing)) this.#wake();
  }

  /** Playing is over: what shows from now on is what a seek to the same time shows, late frames or not. */
  #rest() {
    this.#video?.pause();
    this.#sound.silence();
    this.#video?.seek(this.#recording!.tNs).catch(() => {});
    this.#passed.clear();
    void this.#fill();
  }

  // ----- pictures

  /** A new frame from the decoder, open until the next one. */
  #shown(s: Shown, sought: boolean) {
    this.#showsAgain();
    if (this.#disposed) return;
    this.#draw(s);
    this.#stage.light(s.display);
    if (sought) {
      this.#dark.clear();
      this.#passed.clear();
    } else if (this.#live && this.#live !== s.display) this.#passed.add(this.#live);
    this.#passed.delete(s.display);
    this.#live = s.display;
    // A seek that a newer one followed: the scene goes as far as this frame.
    this.#seen = s.tNs;
    void this.#fill();
    this.#wake();
  }

  /** Puts a frame on its glass, where that is seen. */
  #draw(s: Shown) {
    if (!this.#solid.picture(s)) this.#stage.draw(s);
    this.#glass.set(s.display, s.tNs);
  }

  /** Gives every glass its picture anew, in the view that takes over. */
  #redraw(): Promise<void> {
    if (this.#disposed) return Promise.resolve();
    this.#glass.clear();
    this.#passed.clear();
    const live = this.#video?.current;
    if (live) this.#draw(live);
    return this.#fill();
  }

  /** Gives the glass that is off the last picture it had, after a jump. */
  #fill(): Promise<void> {
    return (this.#filling ??= this.#fillAll().finally(() => {
      this.#filling = null;
    }));
  }

  async #fillAll(): Promise<void> {
    try {
      for (;;) {
        const [video, r] = [this.#video, this.#recording];
        const live = video?.current;
        if (!video || !r || !live) return;
        const off = this.#stage.displays.filter((d) => d !== live.display && !this.#dark.has(d) && !this.#passed.has(d));
        const missing = (e: unknown) => (stops(e) && this.#fail(e), null);
        let display: Display | undefined;
        let at: Ns | null = null;
        for (const d of off) {
          const last = r.glassAt(d, live.tNs);
          // Without its time the still fails too, and says why.
          at = last === undefined ? null : await video.timeOf(last).catch((e: unknown) => (missing(e), last));
          if (this.#glass.get(d) === at) continue;
          display = d;
          break;
        }
        if (!display) return;
        if (this.#disposed || this.#ended) return;
        const still = at === null ? null : await video.still(at).catch(missing);
        try {
          if (this.#disposed || this.#ended) return;
          // Another video, or the screen went on meanwhile: look again.
          if (this.#video !== video || video.current?.display === display) continue;
          if (still?.display === display) this.#draw(still);
          else {
            this.#stage.blank(display);
            this.#solid.dark(display);
            // The video's own errors are told by its seeks.
            if (at !== null) this.#dark.add(display);
            this.#glass.set(display, null);
          }
        } finally {
          still?.frame.close();
        }
      }
    } catch (e) {
      this.#fail(e, "format");
    }
  }

  // ----- the 3D view

  #makeSolid(o: PlayerOptions): Solid {
    /** Asks the core module, whose end is the player's and not the view's. */
    const ask = <T>(f: (r: InstanceType<CoreModule["Recording"]>) => T): T | undefined => {
      const r = this.#recording;
      if (this.#disposed || this.#ended || !r) return undefined;
      try {
        return f(r);
      } catch (e) {
        this.#fail(e, "format");
        return undefined;
      }
    };
    const SCREEN = 6;
    return new Solid({
      root: this.stage,
      info: () => ask((r) => r.info()) ?? "",
      displays: () => this.#stage.displays,
      now: () => ask((r) => {
        const { playing } = r;
        const behind = this.#reopening !== null || this.#video?.behind;
        const tNs = (this.#seen = behind ? this.#seen ?? r.tNs : r.tNs);
        const held = r.stateAt(tNs);
        return {
          tNs, playing, live: this.#live ?? this.#stage.displays[0], hinge: held?.[1] ?? NaN, on: !held || this.#names.screens[held[SCREEN]] !== "off",
        };
      }) ?? null,
      hingeAt: (tNs) => ask((r) => r.stateAt(tNs)?.[1]) ?? NaN,
      touches: (tNs) => ask((r) => r.touches(tNs)),
      background: () => channels(this.#background),
      set: (change) => this.#set(change),
      viewed: (view, reason) => this.#events.emit("viewchange", reason ? { view, reason } : { view }),
      moved: (mode, camera) => this.#events.emit("camerachange", { mode, camera }),
      redraw: () => this.#redraw(),
      wake: () => this.#wake(),
      wrong: (message) => this.#tell(new PlayerError("format", message)),
    }, { view: o.view ?? "auto", camera: o.camera, script: o.cameraScript });
  }

  async setView(view: ViewSetting): Promise<void> {
    if (this.#disposed) return;
    this.#solid.ask(view);
    await this.#ready.catch(() => {});
    await this.#solid.settled();
  }

  setCamera(mode: CameraMode) {
    if (!this.#disposed) this.#solid.camera(mode);
  }

  setVolume(volume: number) {
    this.#set({ volume: Math.min(1, Math.max(0, volume)) });
    this.#sound.volume = this.#state.volume;
  }

  setMuted(muted: boolean) {
    this.#set({ muted });
    this.#sound.muted = muted;
    this.#sound.arm();
  }

  setTheme(theme: Theme | null) {
    this.#theme = theme;
    this.#colors();
  }

  #colors() {
    if (this.#disposed) return;
    // The variables of the place it is in; before it is in the page there are none to read.
    const at = [this.stage, this.timeline].find((el) => el.isConnected);
    const theme = this.#theme ?? (at && readTheme(at));
    if (!theme) return;
    this.#lanes.theme(theme);
    if (theme.background !== this.#background) {
      this.#background = theme.background;
      this.#solid.background(channels(theme.background));
    }
    this.#metricsChanged();
  }

  #metricsChanged() {
    const { metrics } = this.#lanes;
    if (JSON.stringify(metrics) !== JSON.stringify(this.#state.metrics)) this.#set({ metrics });
  }

  /** Does something with the recording: now, or once it is there. */
  #when(f: (r: InstanceType<CoreModule["Recording"]>, t: InstanceType<CoreModule["Timeline"]>) => void) {
    const now = () => {
      const [r, t] = [this.#recording, this.#timeline];
      if (this.#disposed || this.#ended || !r || !t) return;
      try {
        f(r, t);
      } catch (e) {
        if (stops(e)) this.#fail(e);
        else this.#tell(asPlayerError(e, "format"));
      }
    };
    if (this.#timeline) now();
    else void this.#opened.then(now, () => {});
  }

  // ----- the timeline

  #lanesChanged() {
    const r = this.#recording;
    if (this.#disposed || !r) return;
    const places = this.#lanes.lay();
    const placed = new Map(places.map((l): [string, LanePlace] => [l.name, l]));
    const all = JSON.parse(r.lanes()) as { name: string; label: string; color: string | null; client: number | null; count: number }[];
    // The recording's own text, which a page puts into its styles: a color and nothing else.
    for (const lane of all) if (!/^#[0-9a-f]{6}$/i.test(lane.color ?? "")) lane.color = null;
    this.#lanes.clients = all.filter((l) => l.client !== null).map((l) => l.color);
    // The core's lanes are those with rows.
    if (this.#info?.video) all.unshift({ name: "video", label: "Video", color: null, client: null, count: this.#state.video.length });
    const lanes = all.map(({ name, label, color, count }): LaneInfo => {
      const at = placed.get(name);
      return { name: name as LaneInfo["name"], label: visible(label), color, count, place: at ? { y: at.y, height: at.height } : null };
    });
    const [first, second] = places;
    this.#set({ lanes, ruler: this.#lanes.ruler, laneGap: second ? second.y - first.y - first.height : 0 });
  }

  #spanChanged() {
    const t = this.#timeline;
    if (t) this.#set({ span: { t0: t.startNs, t1: t.endNs, whole: t.whole } });
  }

  hideLanes(names: string[]) {
    this.#when((_, timeline) => {
      // One that it doesn't draw, as `state`, is hidden as it is.
      const drawn = names.filter((name) => {
        try {
          timeline.hide([name]);
          return true;
        } catch (e) {
          if (stops(e)) throw e;
          return false;
        }
      });
      timeline.hide(drawn);
      this.#lanesChanged();
    });
  }

  zoomTimeline(t0: Ns, t1: Ns) {
    void this.#opened.then(() => {
      if (this.#disposed || !this.#timeline) return;
      if (t0 <= 0 && t1 >= this.#state.durationNs) this.#timeline.fit();
      else this.#timeline.show(t0, t1);
      this.#lanes.moved();
    }).catch(() => {});
  }

  zoomBy(factor: number) {
    this.#when((r) => this.#lanes.zoom(factor, r.tNs));
  }

  #drag(tNs: Ns, phase: "start" | "move" | "end" | "cancel") {
    const r = this.#recording;
    if (!r) return;
    this.#elsewhere();
    if (phase === "start") {
      const resume = r.playing || this.#resuming !== null;
      this.#dragged = r.tNs;
      this.pause();
      this.#resume = resume;
    }
    const to = phase === "cancel" ? this.#dragged : tNs;
    if (phase === "start" || phase === "move" || !this.#resume) {
      this.#scrub = to;
      return this.#wake();
    }
    const turn = (this.#resuming = {});
    this.seek(to).then(() => {
      if (this.#resuming === turn) this.play();
    }, () => {
      if (this.#resuming === turn) this.#resuming = null;
    });
  }

  selectRange(range: { t0: Ns; t1: Ns } | null) {
    this.#when((r) => {
      r.selectRange(range?.t0 ?? 0, range?.t1 ?? 0);
      this.#rangeChanged();
    });
  }

  #rangeChanged() {
    const r = this.#recording;
    const range = r?.range();
    this.#set({ range: r && range ? { t0: range[0], t1: range[1], loop: r.looping } : null });
    this.#wake();
  }

  setLoop(loop: boolean) {
    this.#when((r) => {
      if (r.looping !== loop) r.press("l", false);
      this.#rangeChanged();
    });
  }

  rowAt(track: Track, tNs: Ns): number | null {
    const r = this.#recording;
    if (this.#disposed || this.#ended || !r || !this.#state.lanes.some((l) => l.name === track)) return null;
    return r.rowAt(track, tNs) ?? null;
  }

  select(row: { track: Track; row: number } | null) {
    this.#select(row, false);
  }

  /**
   * The selected row after the rows were read anew: it may have ended or have another number, or be gone. It is looked for
   * from its number on to both sides.
   */
  #findSelected(r: InstanceType<CoreModule["Recording"]>) {
    const { selected } = this.#state;
    if (!selected) return;
    const { track, tNs } = selected;
    const own = ({ json }: SelectedRow) => JSON.stringify(Object.entries(json).filter(([key]) => !selected.client?.open || !ENDS.has(key)));
    const is = own(selected);
    const last = this.rowAt(track, tNs) ?? -1;
    const first = Math.min(last, tNs > 0 ? (this.rowAt(track, tNs - 1) ?? -1) + 1 : 0);
    const from = Math.min(last, Math.max(first, selected.row));
    for (let n = 0; last >= 0 && n < SAME_TIME; n++) {
      const row = from + (n % 2 ? (n + 1) / 2 : -n / 2);
      if (row < first || row > last) continue;
      const found = this.#row(r, track, row);
      if (found?.tNs !== tNs || own(found) !== is) continue;
      if (JSON.stringify(found) !== JSON.stringify(selected)) this.#set({ selected: found });
      if (row !== selected.row) this.#events.emit("select", found);
      return;
    }
    this.select(null);
  }

  /** `stepped`: a key moved the playhead to the row, and the next step goes on from it. */
  #select(row: { track: Track; row: number } | null, stepped: boolean) {
    if (!row) {
      if (!this.#state.selected) return;
      this.#set({ selected: null });
      this.#events.emit("select", null);
      return this.#wake();
    }
    void this.#ready.then(() => {
      const r = this.#recording;
      if (this.#disposed || !r) return;
      if (!Number.isInteger(row.row) || row.row < 0 || row.row >= r.count(row.track)) return;
      const selected = this.#row(r, row.track, row.row);
      if (!selected) return;
      const { tNs } = selected;
      this.pause();
      this.#set({ selected });
      this.#events.emit("select", selected);
      this.#elsewhere();
      this.#seek(tNs, stepped).catch(() => {});
    }).catch((e: unknown) => {
      if (stops(e)) this.#fail(e);
      // Why the recording couldn't be opened is told already.
      else if (!this.#ended) this.#tell(asPlayerError(e, "missing"));
    });
  }

  #row(r: InstanceType<CoreModule["Recording"]>, track: Track, row: number): SelectedRow | null {
    const text = r.row(track, row);
    if (text === undefined) return null;
    const { tNs, endNs, summary, row: json } = JSON.parse(text) as { tNs: Ns; endNs: Ns | null; summary: string | null; row: Record<string, unknown> };
    const kind = json.kind ?? json.type;
    return {
      track, row, count: r.count(track), tNs, endNs, summary: visible(summary ?? ""), kind: typeof kind === "string" ? visible(kind) : null, json,
      // The core module has read it as one.
      client: track.startsWith("client:") ? (json as unknown as ClientRow) : null,
    };
  }

  // ----- keys

  key(e: KeyboardEvent): boolean {
    const r = this.#recording;
    if (!r || this.#state.status !== "ready" || e.ctrlKey || e.metaKey || e.altKey || e.isComposing || e.defaultPrevented) return false;
    const on = e.target instanceof Element ? e.target : null;
    if (on?.closest("input,textarea,select,[contenteditable]:not([contenteditable=false])")) return false;
    // A control's own keys: a button's, and the arrows inside a group of them.
    if ((e.key === " " || e.key === "Enter") && on?.closest("button,a[href],summary,[role=radio],[role^=menuitem]")) return false;
    if (/^(Arrow|Home|End|Page)/.test(e.key) && on?.closest("[role=radio],[role=menu],[role=slider],[role=tab],[role=listbox]")) return false;
    if (
      !this.#solid.key(e.key, e.shiftKey, !!on && this.stage.contains(on)) && !this.#ownKey(e.key, r, !!on && this.timeline.contains(on)) &&
      !this.#transportKey(e.key, e.shiftKey, r)
    ) return false;
    e.preventDefault();
    e.stopPropagation();
    return true;
  }

  /** The row nearest to the playhead in the lanes that are drawn. */
  #nearest(r: InstanceType<CoreModule["Recording"]>): { track: Track; row: number } | null {
    let nearest = null;
    let away = Infinity;
    for (const { name, place } of this.#state.lanes) {
      if (!place || name === "video") continue;
      const row = r.nearest(name, r.tNs);
      const t = row === undefined ? undefined : r.time(name, row);
      if (row === undefined || t === undefined || Math.abs(t - r.tNs) >= away) continue;
      away = Math.abs(t - r.tNs);
      nearest = { track: name, row };
    }
    return nearest;
  }

  /** The row before or after one in its lane; at the lane's end the nearest row in time of the lane above or below. */
  #besideRow(r: InstanceType<CoreModule["Recording"]>, at: SelectedRow, by: 1 | -1): { track: Track; row: number } {
    const row = at.row + by;
    if (row >= 0 && row < r.count(at.track)) return { track: at.track, row };
    const drawn = this.#state.lanes.filter((l) => l.place && l.count > 0 && l.name !== "video").sort((a, b) => a.place!.y - b.place!.y);
    const lane = drawn.findIndex((l) => l.name === at.track);
    const track = lane < 0 ? undefined : (drawn[lane + by]?.name as Track | undefined);
    const nearest = track ? r.nearest(track, at.tNs) : undefined;
    return track && nearest !== undefined ? { track, row: nearest } : { track: at.track, row: at.row };
  }

  /** `inLanes`: the timeline has the focus. */
  #ownKey(key: string, r: InstanceType<CoreModule["Recording"]>, inLanes: boolean): boolean {
    const { selected, range } = this.#state;
    switch (key) {
      case "ArrowUp":
      case "ArrowDown":
        if (!selected) {
          const nearest = inLanes ? this.#nearest(r) : null;
          if (nearest) this.select(nearest);
          return nearest !== null;
        }
        this.select(this.#besideRow(r, selected, key === "ArrowUp" ? -1 : 1));
        return true;
      case "Escape":
        if (!selected && !range) return false;
        if (selected) this.select(null);
        else this.selectRange(null);
        return true;
      case "PageUp":
      case "PageDown":
        void this.seek(r.tNs + (key === "PageUp" ? 0.1 : -0.1) * r.durationNs);
        return true;
      case "+":
      case "=":
        this.zoomBy(2);
        return true;
      case "-":
        this.zoomBy(0.5);
        return true;
      case "0":
        this.zoomTimeline(0, r.durationNs);
        return true;
      case "v":
      case "V":
        void this.setView(this.#solid.wanted ? "2d" : "3d");
        return true;
      default:
        return false;
    }
  }

  #transportKey(key: string, shift: boolean, r: InstanceType<CoreModule["Recording"]>): boolean {
    const [was, t, row] = [r.playing, r.tNs, r.chosen()];
    const did = r.press(key, shift);
    if (did === 0) return false;
    if (did > 1) {
      void this.step(did === 2 ? -1 : 1);
      return true;
    }
    if (r.playing !== was) {
      this.#elsewhere();
      if (r.playing) this.#started();
      else this.#rest();
    }
    const chosen = r.chosen();
    if (chosen !== undefined && chosen !== row) {
      const { lane, row } = JSON.parse(chosen) as { lane: Track; row: number };
      this.#select({ track: lane, row }, true);
    } else if (r.tNs !== t) void this.seek(r.tNs);
    if (r.rate !== this.#state.rate) this.#rated(r.rate);
    this.#rangeChanged();
    return true;
  }

  // ----- playing

  #started() {
    this.#video?.play();
    this.#before = performance.now();
    this.#wake();
  }

  #toggle() {
    if (this.#recording?.playing) this.pause();
    else this.play();
  }

  /** The steps under way are over: something else says where the playhead goes. */
  #elsewhere() {
    this.#turn++;
    this.#stepped = null;
  }

  play() {
    this.#elsewhere();
    this.#resuming = null;
    this.#sound.arm();
    void this.#opened.then(() => {
      const r = this.#recording;
      if (this.#disposed || this.#ended || !r || r.playing) return;
      const t = r.tNs;
      r.play();
      // At the end, playing starts over.
      if (r.tNs !== t) this.#video?.seek(r.tNs).catch(() => {});
      this.#started();
    }).catch(() => {});
  }

  pause() {
    this.#pause(true);
  }

  /** `rest`: the picture is made what a seek shows; not when the video has failed. */
  #pause(rest: boolean) {
    this.#resuming = null;
    this.#resume = false;
    // One that was asked for before the recording was there.
    void this.#opened.then(() => {
      if (this.#disposed || this.#ended) return;
      const was = this.#recording?.playing;
      this.#recording?.pause();
      this.#video?.pause();
      this.#sound.silence();
      if (was && rest) this.#rest();
      this.#wake();
    }).catch(() => {});
  }

  seek(tNs: Ns): Promise<{ frameTNs: Ns; superseded: boolean }> {
    this.#elsewhere();
    const sought = this.#seek(tNs, false);
    // The `error` event tells a failure to who doesn't wait for this.
    sought.catch(() => {});
    return sought;
  }

  /** `there`: the playhead may be there already; moving it would forget the row that it stepped to. */
  async #seek(tNs: Ns, there: boolean): Promise<{ frameTNs: Ns; superseded: boolean }> {
    this.#asked = tNs;
    await this.#opened;
    const r = this.#recording;
    if (this.#disposed || !r) return { frameTNs: tNs, superseded: true };
    if (this.#ended) throw this.#ended;
    this.#asked = this.#scrub = null;
    if (!there || r.tNs !== tNs) r.seek(tNs);
    this.#sound.silence();
    const { tNs: at } = r;
    this.#lanes.follow(at);
    this.#wake();
    let sought: Sought | null = null;
    for (let again = false; ; again = true) {
      const video = this.#video;
      try {
        sought = (await video?.seek(at)) ?? null;
        // Its frame may be the one on screen since before.
        if (sought?.shown && !sought.superseded) this.#showsAgain();
        // The recording's other video took the place of the one that was asked, and no newer seek came.
        if (!again && !sought?.shown && this.#video !== video && !this.#disposed && r.tNs === at) continue;
        break;
      } catch (e) {
        if (again || !this.#reopening) throw e;
        const other = await this.#reopening;
        if (this.#disposed) break;
        if (!other) throw e;
        if (this.#ended) throw this.#ended;
      }
    }
    await afterPaint();
    return { frameTNs: sought?.shown?.tNs ?? at, superseded: this.#disposed || (sought?.superseded ?? false) };
  }

  async step(by: 1 | -1): Promise<void> {
    const turn = this.#turn;
    await this.#opened.catch(() => {});
    const video = this.#video;
    if (!video?.current || this.#ended || this.#turn !== turn) return;
    this.pause();
    const from = this.#stepped;
    // Not the frame on screen: a seek's may still be on its way.
    const playhead = this.#scrub ?? this.#recording!.tNs;
    // One key press after another: each goes on from where the last one goes, whose picture may still be on its way.
    const next = (async () => {
      const at = (await from?.catch(() => null))?.tNs ?? playhead;
      const tNs = await video.beside(at, by);
      return { tNs: tNs ?? at, moves: tNs !== null };
    })();
    this.#stepped = next;
    try {
      const { tNs, moves } = await next;
      if (moves && this.#turn === turn && !this.#disposed) await this.#seek(tNs, false);
    } catch (e) {
      // A seek's failure is told already.
      if (!(e instanceof PlayerError)) this.#videoFailed(e);
    } finally {
      if (this.#stepped === next) this.#stepped = null;
    }
  }

  #rated(rate: number) {
    if (rate !== 1) this.#sound.silence();
    this.#set({ rate });
  }

  setRate(rate: number) {
    void this.#opened.then(() => {
      const r = this.#recording;
      if (this.#disposed || !r) return;
      r.rate = rate;
      this.#rated(r.rate);
    }).catch(() => {});
  }

  on<K extends keyof PlayerEvents>(type: K, f: (e: PlayerEvents[K]) => void): () => void {
    return this.#events.on(type, f);
  }

  stats(): PlayerStats {
    const { decoded = 0, shown = 0, late = 0, missed = 0 } = this.#video ?? {};
    return { decoded, shown, late, missed, wasmBytes: this.#memory?.buffer.byteLength ?? 0, draws: this.#solid.draws, gpuBytes: this.#solid.gpuBytes };
  }

  dispose() {
    if (this.#disposed) return;
    this.#disposed = true;
    this.#resuming = null;
    this.#stop.abort(CLOSED);
    clearTimeout(this.#liveTimer);
    cancelAnimationFrame(this.#raf);
    this.#solid.dispose();
    this.#stage.dispose();
    this.#lanes.dispose();
    this.#video?.dispose();
    this.#sound.dispose();
    this.#files.dispose();
    for (const o of [this.#index, this.#timeline, this.#recording]) {
      try {
        o?.free();
      } catch {
        // A module that stopped can't free anything.
      }
    }
    this.#video = this.#index = this.#timeline = this.#recording = this.#memory = null;
    this.#subscribers.clear();
    this.#tickers.clear();
    this.#hoverers.clear();
    this.#events.clear();
  }
}
