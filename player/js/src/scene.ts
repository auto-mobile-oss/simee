// The 3D view: simee's scene over the flat picture, on the page's one WebGPU device. It is fetched when it is first shown,
// and while it can't be shown, or not any more, the flat picture under it stays and the state says why.
//
// The scene draws when something changed: a new picture at once, a turning hinge or a scripted camera about 30 times a
// second, a camera moved by hand in every frame, and nothing at rest. A player that is out of sight gives its GPU memory
// back and keeps the camera.
import type { Gpu, Scene, SceneError, SceneScript } from "../wasm/scene/scene_web.js";
import type { Shown } from "./decode.js";
import { CLOSED } from "./errors.js";
import { loadScene, type SceneModule } from "./modules.js";
import type { Camera, CameraMode, CameraPlace, CameraScript, CameraView, Display, FlatReason, Ns, PlayerState, View, ViewSetting } from "./types.js";

/** Why there is no scene. */
class Flat extends Error {
  readonly reason: FlatReason;

  constructor(reason: FlatReason, message: string) {
    super(message);
    this.reason = reason;
  }
}

/** The recording at its playhead. */
export interface Moment {
  tNs: Ns;
  playing: boolean;
  /** The display whose picture is live. */
  live: Display;
  /** Degrees; NaN where the recording doesn't say. */
  hinge: number;
  /** Whether its screen is on. */
  on: boolean;
}

export interface SceneHost {
  /** The stage, which the scene covers and whose pointer it takes. */
  readonly root: HTMLElement;
  /** The recording's device, as the core module writes it. */
  info(): string;
  /** The displays that the video shows. */
  displays(): Display[];
  now(): Moment | null;
  hingeAt(tNs: Ns): number;
  /** The core module's touches. */
  touches(tNs: Ns): Float64Array | undefined;
  background(): [number, number, number];
  set(change: Partial<Pick<PlayerState, "asked" | "view" | "flat" | "camera" | "cameraView" | "cameraPlace" | "cameraScript">>): void;
  viewed(view: View, reason?: FlatReason): void;
  moved(mode: PlayerState["camera"], camera: Camera): void;
  /** Gives every glass its picture again, through `picture` and `dark`. */
  redraw(): Promise<void>;
  /** Asks for an animation frame, in which `frame` is called. */
  wake(): void;
  /** The page's script is wrong. */
  wrong(message: string): void;
}

const STOPPED = "The 3D view stopped. Load the page again.";
/** By their keys, 1 to 5: those of the desktop app's ⌘1, ⌘2, ⌘4 and ⌘5, and face-on at 3. */
const VIEWS: readonly CameraView[] = ["three_quarter", "front", "face", "side", "back"];
/** What moves the camera, without a script: that is kept beside it. */
type Mode = Exclude<CameraMode, { script: CameraScript }>;
/** What a place has, by the scene's names for it. */
const PLACE: Record<keyof CameraPlace, string> = {
  view: "view", yaw: "yaw", pitch: "pitch", zoom: "zoom", panX: "pan_x", panY: "pan_y", lensMm: "lens_mm", focus: "focus", focusMm: "focus_mm",
  fNumber: "f_number", durationMs: "duration_ms",
};
const isView = (mode: unknown): mode is CameraView => VIEWS.includes(mode as CameraView);
/** More pixels than these to a CSS pixel cost much and show little. */
const MOST_RATIO = 2;
/** Out of sight for this long, a player gives its GPU memory back: a page that is scrolled by a little keeps it. */
const AWAY_MS = 2000;
/** A press that moves less is a click. */
const SLOP = 4;
/** So far a finger goes before it says which way: a little less than what Chrome waits for before it scrolls (15). */
const SCROLL_SLOP = 12;
/** What a key turns, as pixels of a drag, and zooms, in stops. */
const KEY_PX = 12;
const KEY_STOPS = 0.25;
/** The touches are painted no more often than this while playing, as the scene is. */
const TOUCH_MS = 30;
const RING_POINTS = 32;
const MOST_TRAIL = 32;

/** Throws for what is no camera; answers a place as the scene takes it. */
function check(mode: CameraMode): Record<string, unknown> {
  if (typeof mode === "string" && (isView(mode) || ["auto", "free", "script"].includes(mode))) return {};
  if (typeof mode !== "object" || !mode) throw new Error(`\`${mode}\` is no camera`);
  if ("script" in mode) return {};
  return Object.fromEntries(Object.entries(mode).map(([name, value]) => {
    if (!Object.hasOwn(PLACE, name)) throw new Error(`the camera: it has no \`${name}\`; it has ${Object.keys(PLACE).join(", ")}`);
    if (typeof value === "number" && !Number.isFinite(value)) throw new Error(`the camera: \`${name}\` must be a number, not ${value}`);
    return [PLACE[name as keyof CameraPlace], value];
  }));
}

// ----- the page's device: open while a player has a scene

let device: Promise<Gpu> | null = null;
let scenes = 0;

/** A handle to it for one scene, which takes it over. One that failed gives way to a new one. */
async function handle(m: SceneModule): Promise<Gpu> {
  for (;;) {
    const mine = (device ??= m.Gpu.open());
    let gpu: Gpu;
    try {
      gpu = await mine;
    } catch (e) {
      if (device === mine) device = null;
      throw e;
    }
    // Another scene saw to it meanwhile.
    if (device !== mine) continue;
    if (!gpu.failed) return gpu.share();
    device = null;
    gpu.free();
  }
}

function leave() {
  if (--scenes > 0) return;
  const last = device;
  device = null;
  last?.then((gpu) => gpu.free()).catch(() => {});
}

export class Solid {
  readonly #host: SceneHost;
  readonly #stop = new AbortController();
  readonly #still = matchMedia("(prefers-reduced-motion: reduce)");
  readonly #canvas = document.createElement("canvas");
  /** The touches, over the scene. */
  readonly #over = document.createElement("canvas");
  readonly #g = this.#over.getContext("2d")!;
  #watching: (IntersectionObserver | ResizeObserver)[] = [];
  #room = { width: 0, height: 0 };

  #asked: ViewSetting;
  #view: View = "2d";
  /** Not before the recording is there. */
  #started = false;
  /** The player draws nothing more. */
  #ended = false;
  /** Null until the browser says. */
  #inView: boolean | null = null;
  #away: ReturnType<typeof setTimeout> | undefined;
  /** Why 3D isn't tried again until someone asks. */
  #failed = false;
  /** Goes up when what is being opened isn't wanted any more. */
  #turn = 0;
  #opening = false;
  /** One opening after another. */
  #work: Promise<void> = Promise.resolve();

  #scene: Scene | null = null;
  /** Counted among the page's scenes. */
  #counted = false;
  /** What the scene's body was chosen by. */
  #body: string | null = null;
  /** The scene has its GPU memory and takes pictures. */
  #holds = false;
  /** It has them all. */
  #filled = false;
  /** It covers the flat picture. */
  #shows = false;
  /** Its module stopped: nothing of it may be called. */
  #broken = false;
  #waiting: (() => void)[] = [];

  #mode: Mode;
  #script: CameraScript | null;
  #camera: Camera | null = null;
  #touched = { at: 0, tNs: -1, any: false };
  /** The last press moved the camera, so its click plays nothing. */
  #dragged = false;

  constructor(host: SceneHost, o: { view: ViewSetting; camera?: CameraMode; script?: CameraScript }) {
    this.#host = host;
    this.#asked = o.view;
    this.#script = o.script ?? null;
    this.#mode = this.#take(o.camera ?? (o.script ? "script" : "auto"));
    for (const canvas of [this.#canvas, this.#over]) {
      Object.assign(canvas.style, { position: "absolute", left: "0", top: "0", width: "100%", height: "100%", display: "block", zIndex: "1" });
    }
    this.#over.style.pointerEvents = "none";
    this.#over.setAttribute("aria-hidden", "true");
    this.#canvas.setAttribute("role", "img");
    this.#canvas.setAttribute("aria-label", "The device in 3D");
    this.#listen();
  }

  /** What the state says of it from the start. */
  get state(): Pick<PlayerState, "asked" | "view" | "flat" | "camera" | "cameraView" | "cameraPlace" | "cameraScript"> {
    return { asked: this.#asked, view: "2d", flat: null, ...this.#cameraState(), cameraScript: this.#said([]) };
  }

  get draws(): number {
    return this.#holds ? this.#ask(() => this.#scene!.stats().draws) ?? 0 : 0;
  }

  get gpuBytes(): number {
    return this.#holds ? this.#ask(() => this.#scene!.stats().gpuBytes) ?? 0 : 0;
  }

  // ----- whether it shows

  /** The recording and its rows are there. */
  start() {
    if (this.#stop.signal.aborted) return;
    this.#started = true;
    this.#settle();
  }

  /** Whether the stage is in sight, and how large it is: from the first time that 3D is wanted. */
  #watch() {
    if (this.#watching.length > 0) return;
    const { root } = this.#host;
    const seen = new IntersectionObserver((all) => {
      this.#inView = all.at(-1)!.isIntersecting;
      this.#settle();
    });
    const sizes = new ResizeObserver(([e]) => {
      this.#room = { width: e.contentRect.width, height: e.contentRect.height };
      this.#host.wake();
    });
    seen.observe(root);
    sizes.observe(root);
    this.#watching = [seen, sizes];
    document.addEventListener("visibilitychange", this.#hid);
  }

  readonly #hid = () => this.#settle();

  /** The player failed: what shows stays on screen, and nobody waits for what doesn't yet. */
  end() {
    if (this.#stop.signal.aborted || this.#ended) return;
    this.#ended = true;
    clearTimeout(this.#away);
    if (this.#shows) this.#done();
    else this.#close("2d");
  }

  /** Asks for a view, again too after it couldn't be shown. */
  ask(view: ViewSetting) {
    this.#asked = view;
    this.#failed = false;
    this.#host.set({ asked: view, flat: null });
    this.#settle();
  }

  /** Resolves once what was asked for shows, or can't. */
  settled(): Promise<void> {
    if (this.#shows || this.#ended || !this.#started || !this.wanted || !(this.#opening || this.#inView === null)) return Promise.resolve();
    return new Promise((done) => this.#waiting.push(done));
  }

  /** What of the recording names its body. */
  #device(): string {
    const { deviceId, device, platform, formFactor, subPlatform, screen, displays } = JSON.parse(this.#host.info() || "{}");
    return JSON.stringify([deviceId, device, platform, formFactor, subPlatform, screen, displays, this.#host.displays()]);
  }

  /** The recording was read anew and may be another one. Another device gets a scene of its own, and the flat picture shows until then. */
  renew() {
    // Before a scene was asked for there is nothing of the old recording.
    if (this.#stop.signal.aborted || this.#ended || this.#body === null) return;
    if (this.#body === this.#device()) {
      // A script's hinge steps set off from the recording's angles.
      if (this.#scene && !this.#broken && this.#mode === "script") this.#direct(["script", this.#script]);
      return;
    }
    this.#body = null;
    // The old device may have had no body.
    const again = this.#failed && !this.#scene;
    this.#close("2d");
    this.#ask(() => this.#scene?.free());
    this.#scene = null;
    if (again) this.ask(this.#asked);
    else this.#settle();
    // After what is being opened now, which goes on with the page's device.
    void this.#work.then(() => this.#scene || this.#uncount());
  }

  get wanted(): boolean {
    return this.#asked !== "2d" && !this.#failed;
  }

  #settle() {
    if (this.#stop.signal.aborted) return;
    clearTimeout(this.#away);
    const want = this.#started && this.wanted;
    if (this.#ended) return want ? undefined : this.#close("2d");
    if (want) this.#watch();
    const seen = this.#inView && !document.hidden;
    if (want && seen) {
      if (!this.#holds && !this.#opening) this.#open();
    } else if (!want) this.#close("2d");
    else if (this.#holds || this.#opening) this.#away = setTimeout(() => this.#close(this.#view), AWAY_MS);
    else this.#done();
  }

  #open() {
    const turn = ++this.#turn;
    this.#opening = true;
    this.#work = this.#work.then(() => this.#make(() => turn !== this.#turn));
  }

  /** `late`: it isn't wanted any more. */
  async #make(late: () => boolean) {
    if (late()) return;
    try {
      if (this.#broken) throw new Flat("gpu-error", STOPPED);
      await this.#adapter();
      const m = await loadScene().catch((e: Error) => {
        throw new Flat("gpu-error", `The 3D view couldn't be loaded: ${e.message}`);
      });
      if (late()) return;
      if (!this.#counted) scenes++;
      this.#counted = true;
      const gpu = await handle(m);
      if (late()) return gpu.free();
      if (this.#scene) this.#scene.useGpu(gpu);
      else {
        this.#body = this.#device();
        const scene = await m.Scene.open(this.#canvas, this.#host.info(), (e) => this.#lose(e), gpu);
        if (late()) return scene.free();
        const has = scene.displays;
        if (!this.#host.displays().every((d) => has.includes(d))) {
          scene.free();
          throw new Flat("no-body", "simee has no 3D model with this device's screens.");
        }
        this.#scene = scene;
        this.#direct();
        // Who heard of a wrong script may have asked for the flat picture, or closed the player.
        if (late()) return void this.#ask(() => this.#scene?.rest());
      }
      this.#holds = true;
      this.#canvas.setAttribute("aria-label", "The device in 3D");
      // Something of it may be drawn before it covers the flat picture.
      this.#canvas.style.visibility = "hidden";
      this.#host.root.append(this.#canvas, this.#over);
      this.#scene!.setReducedMotion(this.#still.matches);
      this.#scene!.setBackground(...this.#host.background());
      await this.#host.redraw();
      if (late()) return;
      this.#filled = true;
      // The first drawing covers the flat picture: until then the canvas is clear.
      this.#host.wake();
    } catch (e) {
      if (!late()) this.#lose(e);
    } finally {
      if (!this.#scene) this.#uncount();
    }
  }

  /** Throws a `Flat` for a browser that can't draw it, before anything is fetched. */
  async #adapter() {
    const { gpu } = navigator as { gpu?: { requestAdapter?(o: object): Promise<{ info?: { isFallbackAdapter?: boolean }; isFallbackAdapter?: boolean } | null> } };
    const found = await gpu?.requestAdapter?.({ powerPreference: "high-performance" }).catch(() => null);
    if (!found) throw new Flat("no-webgpu", gpu ? "This browser has no graphics card to draw 3D with." : "This browser has no WebGPU, which the 3D view needs.");
    if (this.#asked === "auto" && (found.info?.isFallbackAdapter ?? found.isFallbackAdapter)) {
      throw new Flat("software", "This browser would draw 3D without a graphics card, which is slow.");
    }
  }

  #uncount() {
    if (this.#counted) leave();
    this.#counted = false;
  }

  /** The flat picture takes over, with the reason. Playing goes on. */
  #lose(e: unknown) {
    if (this.#stop.signal.aborted || this.#failed || !(this.#holds || this.#opening)) return;
    let { reason = "gpu-error", message } = e as Partial<SceneError> & Error;
    if (e instanceof WebAssembly.RuntimeError) {
      this.#broken = true;
      message = STOPPED;
    }
    this.#failed = true;
    this.#close("2d", { reason, message });
  }

  /** Gives the GPU memory back and shows the flat picture; `view` is what the state says then. */
  #close(view: View, flat?: { reason: FlatReason; message: string }) {
    this.#turn++;
    this.#opening = false;
    clearTimeout(this.#away);
    const held = this.#holds;
    this.#holds = this.#filled = this.#shows = false;
    if (held) {
      this.#ask(() => this.#scene?.rest());
      for (const canvas of [this.#canvas, this.#over]) canvas.remove();
      this.#over.width = this.#over.height = 0;
      this.#touched.any = false;
      this.#host.root.style.touchAction = "";
      void this.#host.redraw();
    }
    // Who hears of it may ask for 3D again, and then waits for that.
    const waiting = this.#waiting.splice(0);
    this.#tell(view, flat);
    for (const done of waiting) done();
  }

  #tell(view: View, flat?: { reason: FlatReason; message: string }) {
    const changed = view !== this.#view;
    this.#view = view;
    if (changed || flat) this.#host.set({ view, ...(flat && { flat }) });
    if (changed || flat) this.#host.viewed(view, flat?.reason);
  }

  #done() {
    for (const done of this.#waiting.splice(0)) done();
  }

  /** Calls the scene outside of a drawing: a module that stopped stops the view, and any other failure says nothing. */
  #ask<T>(f: () => T): T | undefined {
    if (this.#broken) return undefined;
    try {
      return f();
    } catch (e) {
      if (e instanceof WebAssembly.RuntimeError) this.#broken = true;
      return undefined;
    }
  }

  // ----- pictures

  /** Puts a frame on its glass; whether it is seen there, so that nobody need draw it flat. */
  picture({ display, frame, tNs, rect }: Shown): boolean {
    return this.#give((scene) => scene.setPicture(display, frame, tNs, rect));
  }

  /** The glass of a screen that hasn't shown anything yet. */
  dark(display: Display) {
    this.#give((scene) => scene.darken(display));
  }

  #give(f: (scene: Scene) => void): boolean {
    if (!this.#holds) return false;
    try {
      f(this.#scene!);
    } catch (e) {
      this.#lose(e);
    }
    return this.#shows;
  }

  background(color: [number, number, number]) {
    this.#ask(() => this.#scene?.setBackground(...color));
    this.#host.wake();
  }

  /** Draws what changed; once an animation frame. Whether the next one is wanted too. */
  frame(): boolean {
    const [scene, at] = [this.#scene, this.#host.now()];
    if (!this.#filled || !scene || !at || this.#room.width === 0) return false;
    const now = performance.now();
    const ratio = Math.min(MOST_RATIO, devicePixelRatio || 1);
    const [width, height] = [this.#room.width, this.#room.height].map((v) => Math.max(1, Math.round(v * ratio)));
    try {
      const drew = scene.draw({ ...at, nowMs: now, width, height });
      if (drew === "drawn") this.#look(scene);
      // Who heard of the camera may have closed it.
      if (!this.#holds) return false;
      this.#paint(scene, at, now, drew === "drawn", ratio);
      if (!this.#holds) return false;
      if (drew === "drawn" && !this.#shows) this.#show();
      // Whoever was told may have closed it.
      return this.#holds && (drew === "wait" || scene.moving(now));
    } catch (e) {
      this.#lose(e);
      return false;
    }
  }

  #show() {
    this.#shows = true;
    this.#opening = false;
    this.#canvas.style.visibility = "";
    // Up and down still scroll the page. Sideways drags and two fingers are the camera's.
    this.#host.root.style.touchAction = "pan-y";
    this.#tell("3d");
    this.#done();
  }

  /** Says where the camera is when it moved. */
  #look(scene: Scene) {
    const [was, camera] = [this.#camera, scene.camera ?? null];
    if (!camera || (was && (Object.keys(camera) as (keyof Camera)[]).every((k) => camera[k] === was[k]))) return;
    this.#camera = camera;
    this.#host.moved(scene.mode, camera);
  }

  /** The recording's touches on the glass that is on, as the scene was last drawn. */
  #paint(scene: Scene, at: Moment, now: number, drew: boolean, ratio: number) {
    const last = this.#touched;
    if (!drew && (at.tNs === last.tNs || (at.playing && now - last.at < TOUCH_MS))) return;
    const marks = at.on ? this.#host.touches(at.tNs) : undefined;
    if (!marks && !last.any) return;
    this.#touched = { at: now, tNs: at.tNs, any: !!marks };
    const [over, g] = [this.#over, this.#g];
    const [width, height] = [this.#room.width, this.#room.height].map((v) => Math.max(1, Math.round(v * ratio)));
    if (over.width !== width || over.height !== height) [over.width, over.height] = [width, height];
    else g.clearRect(0, 0, width, height);
    if (!marks) return;
    const [uvs, lines]: [number[], { points: number; alpha: number; ring: boolean }[]] = [[], []];
    for (let i = 0; i + 6 <= marks.length; ) {
      const [u, v, ru, rv, alpha, n] = marks.subarray(i, (i += 6));
      // A long drag has a point for each of its samples.
      const by = Math.ceil(n / MOST_TRAIL);
      const from = uvs.length;
      for (let k = 0; k < n; k += by) uvs.push(marks[i + 2 * k], marks[i + 2 * k + 1]);
      if (n > 0) uvs.push(u, v);
      lines.push({ points: (uvs.length - from) / 2, alpha: 0.6 * alpha, ring: false });
      i += 2 * n;
      for (let k = 0; k <= RING_POINTS; k++) {
        const a = (k / RING_POINTS) * 2 * Math.PI;
        uvs.push(u + ru * Math.cos(a), v + rv * Math.sin(a));
      }
      lines.push({ points: RING_POINTS + 1, alpha, ring: true });
    }
    const places = scene.places(at.live, new Float32Array(uvs));
    g.lineCap = g.lineJoin = "round";
    let i = 0;
    for (const { points, alpha, ring } of lines) {
      g.beginPath();
      let on = false;
      for (const end = i + 2 * points; i < end; i += 2) {
        const [x, y] = [places[i], places[i + 1]];
        // What another part hides, and what lies past the glass's edge, leaves a gap.
        if (Number.isNaN(x)) on = false;
        else if (on) g.lineTo(x, y);
        else {
          g.moveTo(x, y);
          on = true;
        }
      }
      // The dark line under the white one shows on a white screen.
      for (const [color, wide] of [["#000000", 2], ["#ffffff", 0]] as const) {
        g.globalAlpha = Math.max(0, Math.min(1, color === "#ffffff" ? alpha : 0.35 * alpha));
        g.strokeStyle = color;
        g.lineWidth = ((ring ? 2 : 4) + wide) * ratio;
        g.stroke();
      }
    }
    g.globalAlpha = 1;
  }

  // ----- the camera

  camera(mode: CameraMode) {
    const was = [this.#mode, this.#script] as const;
    try {
      check(mode);
    } catch (e) {
      return this.#host.wrong((e as Error).message);
    }
    this.#mode = this.#take(mode);
    if (this.#scene) this.#direct(was);
    else this.#host.set({ ...this.#cameraState(), ...(this.#script !== was[1] && { cameraScript: this.#said([]) }) });
    this.#host.wake();
  }

  /** Keeps a mode's script, and answers the mode. */
  #take(mode: CameraMode): Mode {
    if (typeof mode === "object" && "script" in mode) [this.#script, mode] = [mode.script, "script"];
    return mode === "script" && !this.#script ? "auto" : mode;
  }

  /** Gives the scene the camera that was asked for. One that is wrong leaves the scene as it is, with the one that `was`. */
  #direct(was: readonly [Mode, CameraScript | null] = ["auto", null]) {
    const [scene, mode, now] = [this.#scene!, this.#mode, performance.now()];
    let skipped: string[] | null = null;
    try {
      if (isView(mode)) scene.look(mode, now);
      else if (typeof mode === "object") scene.place(check(mode), now);
      else if (mode === "script") skipped = scene.setCamera(this.#script as SceneScript, now, (tNs) => this.#host.hingeAt(tNs));
      else scene.setCamera(mode as "auto" | "free", now);
    } catch (e) {
      if (e instanceof WebAssembly.RuntimeError) return this.#lose(e);
      const { message } = e as Error;
      // A page that hears of it may set another one.
      if (mode === "script") this.#script = was[1];
      this.#mode = was[0];
      this.#host.set(this.#cameraState());
      if (mode === "script" && !this.#script) this.#host.set({ cameraScript: null });
      return this.#host.wrong(mode === "script" ? `the camera's script: ${message}` : message.replace(/`(\w+)`/g, (all, name) => {
        const own = Object.entries(PLACE).find(([, n]) => n === name);
        return own ? `\`${own[0]}\`` : all;
      }));
    }
    this.#host.set({ ...this.#cameraState(), ...(skipped && { cameraScript: this.#said(skipped) }) });
  }

  #cameraState(): Pick<PlayerState, "camera" | "cameraView" | "cameraPlace"> {
    const mode = this.#mode;
    const [cameraView, cameraPlace] = [isView(mode) ? mode : null, typeof mode === "object" ? mode : null];
    return { camera: cameraView || cameraPlace ? "free" : mode as PlayerState["camera"], cameraView, cameraPlace };
  }

  #said(skipped: string[]): PlayerState["cameraScript"] {
    return this.#script && { name: this.#script.name ?? null, skipped };
  }

  /** The viewer moves the camera. */
  #move(f: (scene: Scene, now: number) => void) {
    if (!this.#shows) return;
    this.#ask(() => f(this.#scene!, performance.now()));
    if (this.#mode !== "free") {
      this.#mode = "free";
      this.#host.set(this.#cameraState());
    }
    this.#host.wake();
  }

  /** A key of the player's; `here` says that the picture has the focus. Whether it was the camera's. */
  key(key: string, shift: boolean, here: boolean): boolean {
    if (!this.#shows) return false;
    const view = VIEWS[Number(key) - 1];
    const way = { w: [0, -1], a: [-1, 0], s: [0, 1], d: [1, 0] }[key.toLowerCase()];
    if (view) this.camera(view);
    else if (key.toLowerCase() === "c") this.camera(this.#script ? "script" : "auto");
    else if (way) {
      const [dx, dy] = way.map((v) => v * KEY_PX);
      this.#move((scene, now) => (shift ? scene.pan(dx, dy, this.#room.width, this.#room.height, now) : scene.orbit(dx, dy, now)));
    } else if (here && /^[-+=]$/.test(key)) this.#move((scene, now) => scene.zoom(key === "-" ? -KEY_STOPS : KEY_STOPS, now));
    else return false;
    return true;
  }

  #listen() {
    const { root } = this.#host;
    const { signal } = this.#stop;
    // Over the dimmed glass of the screen that is off, and not over anything of the page.
    root.style.isolation = "isolate";
    this.#still.addEventListener("change", () => {
      this.#ask(() => this.#scene?.setReducedMotion(this.#still.matches));
      this.#host.wake();
    }, { signal });
    const down = new Map<number, { x: number; y: number }>();
    let moves = false;
    root.addEventListener("pointerdown", (e) => {
      if (down.size === 0) this.#dragged = moves = false;
      if (!this.#shows || e.button !== 0 || down.size === 2) return;
      down.set(e.pointerId, { x: e.clientX, y: e.clientY });
      if (down.size === 2) moves = true;
    }, { signal });
    root.addEventListener("pointermove", (e) => {
      const was = down.get(e.pointerId);
      if (!was) return;
      // It was released outside the stage.
      if (e.buttons === 0) return void down.delete(e.pointerId);
      const to = { x: e.clientX, y: e.clientY };
      const [dx, dy] = [to.x - was.x, to.y - was.y];
      const scrolls = e.pointerType !== "mouse";
      if (!moves && Math.hypot(dx, dy) < (scrolls ? SCROLL_SLOP : SLOP)) return;
      // A finger or a pen that goes up or down scrolls the page, which the browser says only a few moves later.
      if (!moves && scrolls && Math.abs(dy) >= Math.abs(dx)) return void down.delete(e.pointerId);
      moves = this.#dragged = true;
      root.setPointerCapture(e.pointerId);
      const other = [...down].find(([id]) => id !== e.pointerId)?.[1];
      down.set(e.pointerId, to);
      const { width, height } = this.#room;
      this.#move((scene, now) => {
        if (other) {
          const apart = (p: { x: number; y: number }) => Math.max(1, Math.hypot(p.x - other.x, p.y - other.y));
          scene.zoom(Math.log2(apart(to) / apart(was)), now);
          // The middle of the two fingers goes half as far.
          scene.pan(dx / 2, dy / 2, width, height, now);
        } else if (e.shiftKey) scene.pan(dx, dy, width, height, now);
        else scene.orbit(dx, dy, now);
      });
    }, { signal });
    for (const type of ["pointerup", "pointercancel"] as const) root.addEventListener(type, (e) => void down.delete(e.pointerId), { signal });
    // Before the stage's own, which plays and pauses.
    root.addEventListener("click", (e) => {
      if (this.#dragged) e.stopImmediatePropagation();
      this.#dragged = false;
    }, { capture: true, signal });
    root.addEventListener("wheel", (e) => {
      // The page keeps its wheel. A pinch on a trackpad arrives as a wheel with ctrl.
      if (!this.#shows || !(e.ctrlKey || e.metaKey)) return;
      e.preventDefault();
      const pixels = e.deltaY * (e.deltaMode === 1 ? 16 : 1);
      this.#move((scene, now) => scene.zoom(-pixels * (Math.abs(pixels) < 50 ? 0.01 : 0.003), now));
    }, { passive: false, signal });
  }

  dispose() {
    if (this.#stop.signal.aborted) return;
    this.#stop.abort(CLOSED);
    this.#turn++;
    this.#opening = this.#holds = this.#filled = this.#shows = false;
    clearTimeout(this.#away);
    for (const w of this.#watching) w.disconnect();
    document.removeEventListener("visibilitychange", this.#hid);
    for (const canvas of [this.#canvas, this.#over]) canvas.remove();
    this.#over.width = this.#over.height = 0;
    this.#ask(() => this.#scene?.free());
    this.#scene = null;
    // What is being opened may wait for the page's device still.
    void this.#work.then(() => this.#uncount());
    this.#done();
  }
}
