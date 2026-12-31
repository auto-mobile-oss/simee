// The player without a page around it: files, clock, decoder, stage and timeline behind the `Player` interface. What
// changes now and then is in `getState`, what changes every frame goes to `onTick`: a page can follow both without
// drawing itself anew for each frame.
import { type Picture, type Shown, Video } from "./decode.js";
import { asPlayerError, PlayerError, visible } from "./errors.js";
import { Events, Listeners } from "./events.js";
import { Files, folderSource } from "./files.js";
import { type LanePlace, Lanes } from "./lanes.js";
import { type CoreModule, loadCore, stops } from "./modules.js";
import { afterPaint, readTheme, watchTheme } from "./page.js";
import { Flat, openScene } from "./scene.js";
import { Stage } from "./stage.js";
import type {
  CameraMode, Display, ErrorCode, Hover, LaneInfo, Ns, Player, PlayerEvents, PlayerOptions, PlayerState, PlayerStats,
  Theme, Tick, Track, View,
} from "./types.js";

const MANIFEST = "manifest.json";
/** The clock never leaps further than this in one frame: a hidden page has none for minutes. */
const LEAP_MS = 250;
/** The time in the state changes this often while playing. */
const COARSE_MS = 250;
/** Playing waits this long before the state says so. */
const WAIT_MS = 250;
/**
 * A running recording is read again after this long, or after this many times what the last reading took: the core
 * module reads every row again on the page's thread.
 */
const LIVE_MS = 10_000;
const LIVE_SHARE = 20;

interface Info {
  label: string | null;
  device: string;
  live: boolean;
  durationNs: Ns;
  displays: { name: string; width: number; height: number }[];
  video: {
    state: string;
    pictures: { display: string | null; width: number; height: number; rect: [number, number, number, number] | null }[];
  } | null;
}

interface Names { displays: string[]; postures: string[] }

const isDisplay = (name: string | null | undefined): name is Display => name === "inner" || name === "outer";
const cameraName = (mode: CameraMode) => (typeof mode === "string" ? mode : "script");
const same = (a: Uint8Array, b: Uint8Array) => a.length === b.length && a.every((v, i) => v === b[i]);

export function createPlayer(o: PlayerOptions): Player {
  return new Engine(o);
}

class Engine implements Player {
  readonly #events = new Events();
  readonly #files: Files;
  readonly #stage: Stage;
  readonly #lanes: Lanes;
  readonly #stop = new AbortController();
  readonly #subscribers = new Listeners<void>();
  readonly #tickers = new Listeners<Tick>();
  readonly #hoverers = new Listeners<Hover | null>();
  #state: PlayerState;
  /** The page's variables are read when there is none. */
  #theme: Theme | null;
  #disposed = false;

  #core: CoreModule | null = null;
  #names: Names = { displays: [], postures: [] };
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
  /** The state's error when it is the video's. */
  #videoError: PlayerState["error"] = null;
  /** The recording is read again: a file isn't there any more, or isn't what it was. */
  #reopening: Promise<void> | null = null;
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
  /** A time dragged to, sought in the next frame. */
  #scrub: Ns | null = null;
  #resume = false;
  /** The time asked for before the recording was there. */
  #asked: Ns | null = null;

  /** The time whose frame each glass shows; "live" for the one that is on. */
  readonly #glass = new Map<Display, "live" | "none" | Ns>();
  #filling = false;
  #wanted: View;

  constructor(o: PlayerOptions) {
    this.#wanted = o.view ?? "3d";
    this.#theme = o.theme ?? null;
    this.#files = new Files(typeof o.src === "string" ? folderSource(o.src, o.fetch) : o.src);
    this.#state = {
      status: "loading", error: null, title: "", live: false, durationNs: 0, tNs: 0, playing: false, buffering: false, rate: 1,
      view: "2d", flat: null, camera: cameraName(o.camera ?? "auto"), displays: [], lanes: [], span: { t0: 0, t1: 0, whole: true },
      range: null, selected: null, muted: o.muted ?? false, volume: Math.min(1, Math.max(0, o.volume ?? 1)),
    };
    this.#stage = new Stage({ click: () => this.#toggle(), shown: () => this.#colors() });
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
    });
    if (this.#theme) this.#lanes.theme(this.#theme);
    watchTheme(() => this.#colors(), this.#stop.signal);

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
    this.#learn();
    const reading = this.#readRows();
    this.#reading = reading.catch(() => {});
    rows(reading);
    // Its failure leaves the rows and the clock.
    await this.#openVideo().catch((e: unknown) => this.#videoFailed(e));
    if (!this.#disposed && this.#wanted === "3d") void this.setView("3d");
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
      this.#glass.clear();
    }
    const displays = own.size > 0 ? [...own.keys()] : shown;
    this.#set({ title: visible(info.label ?? info.device), live: info.live, durationNs: r.durationNs, displays });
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
        const found = await this.#files.stream(path, have, (start, bytes) => attempt(() => r.feed(i, start, bytes)));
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
        files: this.#files, index, picture: (t) => this.#pictureAt(t), onFrame: (s) => this.#shown(s), onError: (e) => this.#videoFailed(e),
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
    if (this.#asked !== null) recording.seek(this.#asked);
    this.#asked = null;
    if (recording.playing) video.play();
    // Its failure is `onError`'s to tell.
    await video.seek(recording.tNs).catch(() => {});
    await this.#reach().catch(() => {});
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
    this.#set({ status: "ready" });
    this.#events.emit("ready", { durationNs: r.durationNs, displays: this.#state.displays, rows });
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
    if (this.#disposed) return;
    const stopped = stops(e);
    cancelAnimationFrame(this.#raf);
    this.#raf = 0;
    this.#set({ status: "failed", playing: false, buffering: false });
    this.#tell(stopped ? new PlayerError("format", "The recording's reader stopped. Load the page again.") : asPlayerError(e, code));
  }

  #videoFailed(e: unknown) {
    if (this.#disposed) return;
    if (stops(e)) return this.#fail(e);
    const error = asPlayerError(e, "decode");
    // Segments are gone once a recording has its WebM, and a file may have been written anew.
    if ((error.code === "missing" || error.code === "changed") && !this.#reopening) return void this.#reopen(error);
    this.pause();
    this.#tell(error);
    this.#videoError = this.#state.error;
  }

  /** A picture came: the video's failure is over. A track's stays. */
  #showsAgain() {
    if (this.#videoError && this.#state.error === this.#videoError) this.#set({ error: null });
    this.#videoError = null;
  }

  /** Reads the manifest again and goes on at the same time. When it says what it said before, `cause` is told. */
  #reopen(cause: PlayerError): Promise<void> {
    return (this.#reopening ??= (async () => {
      try {
        await this.#reading;
        this.#files.forget();
        if (!(await this.#update())) throw cause;
        await this.#readRows();
        if (!this.#disposed) await this.#openVideo();
      } catch (e) {
        if (stops(e)) this.#fail(e);
        else if (!this.#disposed) {
          this.pause();
          this.#tell(asPlayerError(e, "fetch"));
        }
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
    if (this.#disposed || !this.#state.live) return;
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
    await this.#readRows();
    if (this.#disposed) return;
    if (!this.#video || this.#info?.video?.state !== was) await this.#openVideo().catch((e: unknown) => this.#videoFailed(e));
    else {
      await this.#video.grow();
      await this.#reach();
    }
  }

  /** A running recording's manifest is behind its video, which says itself how far it goes. */
  async #reach() {
    if (!this.#state.live) return;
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
      if (this.#waiting === null) r.advance(Math.min(LEAP_MS, passed) * 1e6);
      const ticked = video?.tick(r.tNs, { rate: r.rate, now: performance.now(), gap: passed > 1.5 * this.#between });
      if (ticked === "buffering") this.#waiting ??= now;
      else this.#waiting = null;
      // At the end the last frame may still be on its way.
      if (!r.playing) this.#halt(video?.seek(r.tNs));
      this.#lanes.follow(r.tNs);
    }
    if (!r.playing) this.#waiting = null;
    const buffering = this.#waiting !== null && now - this.#waiting > WAIT_MS;
    if (buffering !== this.#state.buffering) this.#set({ buffering });
    this.#before = now;
    const { playing, tNs } = r;
    if (tNs !== this.#told.tNs || playing !== this.#told.playing) {
      const coarse = !playing || playing !== this.#told.playing || now - this.#told.at > COARSE_MS;
      this.#told = { tNs, playing, at: coarse ? now : this.#told.at };
      if (coarse) this.#set({ tNs, playing });
      if (this.#tickers.size > 0) this.#tickers.tell(this.#tick());
      this.#events.emit("timeupdate", { tNs, playing });
      // A listener may have closed the player.
      if (this.#disposed) return;
    }
    const s = this.#state.selected;
    this.#lanes.frame(s && { lane: s.track, tNs: s.tNs, endNs: s.endNs });
    if (r.playing) this.#wake();
  }

  #halt(last?: Promise<unknown>) {
    this.#video?.pause();
    last?.catch(() => {});
  }

  // ----- pictures

  /** A new frame from the decoder, open until the next one. */
  #shown(s: Shown) {
    this.#showsAgain();
    this.#stage.draw(s);
    this.#stage.light(s.display);
    for (const [display, shows] of this.#glass) {
      // The screen that was on until now keeps its last picture.
      if (display !== s.display && shows === "live") this.#glass.set(display, this.#recording?.playing ? (this.#recording.glassAt(display, s.tNs) ?? "none") : -1);
    }
    this.#glass.set(s.display, "live");
    for (const display of this.#stage.displays) if (display !== s.display) void this.#fill(display);
    this.#wake();
  }

  /** Gives the glass that is off the last picture it had, after a jump. */
  async #fill(display: Display): Promise<void> {
    if (this.#filling) return;
    this.#filling = true;
    try {
      for (;;) {
        const [video, r] = [this.#video, this.#recording];
        const live = video?.current;
        if (!video || !r || !live || live.display === display) return;
        const at = r.glassAt(display, live.tNs) ?? "none";
        if (this.#glass.get(display) === at) return;
        const still = at === "none" ? null : await video.still(at).catch(() => null);
        try {
          if (this.#disposed || this.#video?.current?.display === display) return;
          if (still?.display === display) this.#stage.draw(still);
          else this.#stage.blank(display);
        } finally {
          still?.frame.close();
        }
        // Without a picture too: the video's own errors are told by its seeks. The playhead may have gone on meanwhile.
        this.#glass.set(display, at);
      }
    } finally {
      this.#filling = false;
    }
  }

  async setView(view: View): Promise<void> {
    this.#wanted = view;
    if (view === "2d") return this.#set({ flat: null });
    await this.#opened.catch(() => {});
    try {
      await openScene();
    } catch (e) {
      if (this.#disposed || this.#wanted !== view) return;
      const { reason, message } = e instanceof Flat ? e : new Flat("gpu-error", asPlayerError(e, "gpu").message);
      this.#wanted = "2d";
      this.#set({ flat: { reason, message } });
      this.#events.emit("viewchange", { view: "2d", reason });
    }
  }

  setCamera(mode: CameraMode) {
    this.#set({ camera: cameraName(mode) });
  }

  // Kept for the sound, which the player doesn't play yet.
  setVolume(volume: number) {
    this.#set({ volume: Math.min(1, Math.max(0, volume)) });
  }

  setMuted(muted: boolean) {
    this.#set({ muted });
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
    if (theme) this.#lanes.theme(theme);
  }

  // ----- the timeline

  #lanesChanged() {
    const placed = new Map(this.#lanes.lay().map((l): [string, LanePlace] => [l.name, l]));
    const all = JSON.parse(this.#recording!.lanes()) as { name: string; label: string; count: number }[];
    const lanes = all.map(({ name, label, count }): LaneInfo => {
      const at = placed.get(name);
      return { name: name as LaneInfo["name"], label: visible(label), count, place: at ? { y: at.y, height: at.height } : null };
    });
    this.#set({ lanes });
  }

  #spanChanged() {
    const t = this.#timeline;
    if (t) this.#set({ span: { t0: t.startNs, t1: t.endNs, whole: t.whole } });
  }

  hideLanes(names: string[]) {
    void this.#ready.then(() => {
      if (this.#disposed || !this.#timeline) return;
      this.#timeline.hide(names);
      this.#lanesChanged();
    }).catch(() => {});
  }

  zoomTimeline(t0: Ns, t1: Ns) {
    void this.#opened.then(() => {
      if (this.#disposed || !this.#timeline) return;
      if (t0 <= 0 && t1 >= this.#state.durationNs) this.#timeline.fit();
      else this.#timeline.show(t0, t1);
      this.#lanes.moved();
    }).catch(() => {});
  }

  #zoomBy(factor: number) {
    if (this.#recording) this.#lanes.zoom(factor, this.#recording.tNs);
  }

  #drag(tNs: Ns, phase: "start" | "move" | "end") {
    const r = this.#recording;
    if (!r) return;
    if (phase === "start") {
      this.#resume = r.playing;
      this.pause();
    }
    if (phase === "end" && this.#resume) return void this.seek(tNs).then(() => this.play(), () => {});
    this.#scrub = tNs;
    this.#wake();
  }

  selectRange(range: { t0: Ns; t1: Ns } | null) {
    this.#recording?.selectRange(range?.t0 ?? 0, range?.t1 ?? 0);
    this.#rangeChanged();
  }

  #rangeChanged() {
    const r = this.#recording;
    const range = r?.range();
    this.#set({ range: r && range ? { t0: range[0], t1: range[1], loop: r.looping } : null });
    this.#wake();
  }

  select(row: { track: Track; row: number } | null) {
    if (!row) {
      if (!this.#state.selected) return;
      this.#set({ selected: null });
      this.#events.emit("select", null);
      return this.#wake();
    }
    void this.#ready.then(() => {
      const r = this.#recording;
      if (this.#disposed || !r) return;
      const json = r.row(row.track, row.row);
      if (json === undefined) return;
      const { tNs, endNs, summary, row: own } = JSON.parse(json) as { tNs: Ns; endNs: Ns | null; summary: string | null; row: Record<string, unknown> };
      this.pause();
      this.#set({ selected: { ...row, count: r.count(row.track), tNs, endNs, summary: visible(summary ?? ""), json: own } });
      this.#events.emit("select", { ...row, tNs });
      void this.seek(tNs);
    }).catch((e: unknown) => this.#tell(asPlayerError(e, "missing")));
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
    if (!this.#ownKey(e.key, r) && !this.#transportKey(e.key, e.shiftKey, r)) return false;
    e.preventDefault();
    e.stopPropagation();
    return true;
  }

  #ownKey(key: string, r: InstanceType<CoreModule["Recording"]>): boolean {
    const { selected, range } = this.#state;
    switch (key) {
      case "ArrowUp":
      case "ArrowDown":
        if (!selected) return false;
        this.select({ track: selected.track, row: selected.row + (key === "ArrowUp" ? -1 : 1) });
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
        this.#zoomBy(2);
        return true;
      case "-":
        this.#zoomBy(0.5);
        return true;
      case "0":
        this.zoomTimeline(0, r.durationNs);
        return true;
      case "v":
      case "V":
        void this.setView(this.#wanted === "3d" ? "2d" : "3d");
        return true;
      default:
        return false;
    }
  }

  #transportKey(key: string, shift: boolean, r: InstanceType<CoreModule["Recording"]>): boolean {
    const [was, t] = [r.playing, r.tNs];
    const did = r.press(key, shift);
    if (did === 0) return false;
    if (did > 1) {
      void this.step(did === 2 ? -1 : 1);
      return true;
    }
    if (r.playing !== was) {
      if (r.playing) this.#started();
      else this.#halt();
    }
    if (r.tNs !== t) void this.seek(r.tNs);
    if (r.rate !== this.#state.rate) this.#set({ rate: r.rate });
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

  play() {
    void this.#opened.then(() => {
      const r = this.#recording;
      if (this.#disposed || !r || r.playing || this.#state.status === "failed") return;
      const t = r.tNs;
      r.play();
      // At the end, playing starts over.
      if (r.tNs !== t) this.#video?.seek(r.tNs).catch(() => {});
      this.#started();
    }).catch(() => {});
  }

  pause() {
    // One that was asked for before the recording was there.
    void this.#opened.then(() => {
      if (this.#disposed) return;
      this.#recording?.pause();
      this.#halt();
      this.#wake();
    }).catch(() => {});
  }

  seek(tNs: Ns): Promise<{ frameTNs: Ns; superseded: boolean }> {
    const sought = this.#seek(tNs);
    // The `error` event tells a failure to who doesn't wait for this.
    sought.catch(() => {});
    return sought;
  }

  async #seek(tNs: Ns): Promise<{ frameTNs: Ns; superseded: boolean }> {
    this.#asked = tNs;
    await this.#opened;
    const r = this.#recording;
    if (this.#disposed || !r) return { frameTNs: tNs, superseded: true };
    this.#asked = this.#scrub = null;
    r.seek(tNs);
    const { tNs: at } = r;
    this.#lanes.follow(at);
    this.#wake();
    let sought = null;
    for (let again = false; ; again = true) {
      try {
        sought = (await this.#video?.seek(at)) ?? null;
        // Its frame may be the one on screen since before.
        if (sought?.shown && !sought.superseded) this.#showsAgain();
        break;
      } catch (e) {
        if (again || !this.#reopening) throw e;
        await this.#reopening;
        if (this.#disposed) break;
      }
    }
    await afterPaint();
    return { frameTNs: sought?.shown?.tNs ?? at, superseded: this.#disposed || (sought?.superseded ?? false) };
  }

  async step(by: 1 | -1): Promise<void> {
    await this.#opened.catch(() => {});
    const [video, now] = [this.#video, this.#video?.current];
    if (!video || !now) return;
    this.pause();
    try {
      const to = by < 0 ? now.tNs - 1 : await video.after();
      if (to !== null && to >= 0 && !this.#disposed) await this.seek(to);
    } catch (e) {
      // A seek's failure is told already.
      if (!(e instanceof PlayerError)) this.#videoFailed(e);
    }
  }

  setRate(rate: number) {
    void this.#opened.then(() => {
      const r = this.#recording;
      if (this.#disposed || !r) return;
      r.rate = rate;
      this.#set({ rate: r.rate });
    }).catch(() => {});
  }

  on<K extends keyof PlayerEvents>(type: K, f: (e: PlayerEvents[K]) => void): () => void {
    return this.#events.on(type, f);
  }

  stats(): PlayerStats {
    const { decoded = 0, shown = 0, late = 0, missed = 0 } = this.#video ?? {};
    return { decoded, shown, late, missed, wasmBytes: this.#memory?.buffer.byteLength ?? 0 };
  }

  dispose() {
    if (this.#disposed) return;
    this.#disposed = true;
    this.#stop.abort();
    clearTimeout(this.#liveTimer);
    cancelAnimationFrame(this.#raf);
    this.#stage.dispose();
    this.#lanes.dispose();
    this.#video?.dispose();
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
