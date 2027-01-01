// Stands in for the 3D module in Node: it keeps what the player asks of it, and fails where a test says so. The real one is
// tested in Chrome (browser/scene.test.mjs, ../scene-web/tests).
export const stage = {
  scenes: [],
  gpus: [],
  /** Handles to a device that are open. */
  handles: 0,
  /** What `Gpu.open`, `Scene.open` and `Scene.draw` do first; each may throw. */
  before: {},
  displays: ["outer", "inner"],
};

const failure = (reason, message) => Object.assign(new Error(message), { reason });
export { failure };

export default async function init() {}

export class Gpu {
  constructor(device) {
    this.device = device;
    stage.handles++;
  }
  static async open() {
    await stage.before.gpu?.();
    const device = { lost: false, scenes: new Set() };
    stage.gpus.push(device);
    return new Gpu(device);
  }
  get failed() {
    return this.device.lost ? failure("device-lost", "lost") : undefined;
  }
  share() {
    return new Gpu(this.device);
  }
  free() {
    if (this.freed) throw new Error("freed twice");
    this.freed = true;
    stage.handles--;
  }
}

/** The device goes away under its scenes. */
export function lose(device) {
  device.lost = true;
  for (const scene of [...device.scenes]) scene.onFlat(failure("device-lost", "The graphics card is gone."));
}

export class Scene {
  calls = [];
  pictures = new Map();
  /** Every picture it got: `[display, tNs]`. */
  given = [];
  background = null;
  reduced = null;
  mode = "auto";
  at = { yaw: 0, pitch: 0, zoom: 1, panX: 0, panY: 0 };
  drawn = [];
  holds = true;
  freed = false;
  changed = false;

  static async open(canvas, info, onFlat, gpu) {
    try {
      await stage.before.scene?.();
    } catch (e) {
      // It took the handle.
      gpu.free();
      throw e;
    }
    const scene = Object.assign(new Scene(), { canvas, info: JSON.parse(info), onFlat });
    scene.#take(gpu);
    stage.scenes.push(scene);
    return scene;
  }
  #take(gpu) {
    this.gpu?.free();
    this.gpu = gpu;
    gpu.device.scenes.add(this);
    this.holds = this.changed = true;
  }
  #check() {
    if (this.freed) throw new Error("a freed scene was used");
    if (!this.holds) throw new Error("a scene without its textures was used");
  }
  useGpu(gpu) {
    this.#take(gpu);
  }
  rest() {
    this.holds = false;
    this.gpu.device.scenes.delete(this);
    this.pictures.clear();
  }
  free() {
    if (this.freed) throw new Error("freed twice");
    this.freed = true;
    this.gpu.device.scenes.delete(this);
    this.gpu.free();
  }
  get displays() {
    return stage.displays;
  }
  setPicture(display, frame, tNs) {
    this.#check();
    if (frame.closed) throw new Error("a closed frame was drawn");
    this.pictures.set(display, tNs);
    this.given.push([display, tNs]);
    this.changed = true;
  }
  darken(display) {
    this.#check();
    this.pictures.delete(display);
    this.changed = true;
  }
  setBackground(...rgb) {
    this.background = rgb;
    this.changed = true;
  }
  setReducedMotion(on) {
    this.reduced = on;
  }
  draw(at) {
    this.#check();
    this.asked = at;
    stage.before.draw?.(this);
    if (!this.changed && this.drawn.at(-1)?.tNs === at.tNs) return "same";
    this.changed = false;
    this.drawn.push({ ...at, pictures: Object.fromEntries(this.pictures) });
    return "drawn";
  }
  moving() {
    return false;
  }
  setCamera(mode, _now, hingeAt) {
    this.calls.push(["setCamera", mode]);
    if (typeof mode === "object") {
      if (!Array.isArray(mode.steps)) throw new Error("steps: missing");
      this.hinge = hingeAt?.(0);
      this.mode = "script";
      return mode.steps.flatMap((s, i) => (s.finish ? [`step ${i}: finish`] : []));
    }
    this.mode = mode;
    return [];
  }
  look(view) {
    this.calls.push(["look", view]);
    this.mode = "free";
    this.changed = true;
  }
  place(fields) {
    // Its own names and limits.
    if ("panX" in fields) throw new Error("the camera: no `panX`");
    for (const [name, most] of [["zoom", 2], ["lens_mm", 400]]) if (fields[name] > most) throw new Error(`the camera: \`${name}\` is too much`);
    this.#move("place", [fields], { yaw: fields.yaw ?? this.at.yaw });
  }
  #move(name, args, by) {
    this.calls.push([name, ...args]);
    this.mode = "free";
    this.at = { ...this.at, ...by };
    this.changed = true;
  }
  orbit(dx, dy) {
    this.#move("orbit", [dx, dy], { yaw: this.at.yaw + dx });
  }
  pan(dx, dy) {
    this.#move("pan", [dx, dy], { panX: this.at.panX + dx });
  }
  zoom(stops) {
    this.#move("zoom", [stops], { zoom: this.at.zoom + stops });
  }
  get camera() {
    return this.at;
  }
  places(display, uvs) {
    this.touched = display;
    return uvs.map((v) => v * 100);
  }
  stats() {
    return { draws: this.drawn.length, gpuBytes: this.holds ? 1000 : 0 };
  }
}
