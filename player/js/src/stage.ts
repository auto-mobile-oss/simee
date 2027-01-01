// The flat picture: each of the device's screens that the recording shows, side by side as unfolded. The one that is off
// keeps the last picture it had, dimmed.
import type { Shown } from "./decode.js";
import type { Display } from "./types.js";

const GAP = 16;
const PAD = 16;
/** How the glass that is off looks. */
const OFF = "0.45";

export interface Size { width: number; height: number }

/** The scale at which `sizes` fit into `room`, and whether they stand in a column. */
export function fit(sizes: Size[], room: Size): { scale: number; column: boolean } {
  const [w, h] = [room.width - 2 * PAD, room.height - 2 * PAD];
  const gaps = GAP * (sizes.length - 1);
  const sum = (f: (s: Size) => number) => sizes.reduce((n, s) => n + f(s), 0);
  const most = (f: (s: Size) => number) => Math.max(...sizes.map(f));
  const row = Math.min((w - gaps) / sum((s) => s.width), h / most((s) => s.height));
  const column = Math.min(w / most((s) => s.width), (h - gaps) / sum((s) => s.height));
  return { scale: Math.max(0, row, column), column: column > row };
}

interface Glass {
  canvas: HTMLCanvasElement;
  g: CanvasRenderingContext2D;
  /** The display's own size; null when the recording doesn't say. */
  own: Size | null;
}

export class Stage {
  readonly root = document.createElement("div");
  readonly #glasses = new Map<Display, Glass>();
  readonly #sizes: ResizeObserver;
  readonly #stop = new AbortController();
  #room: Size = { width: 0, height: 0 };
  #lit: Display | null = null;

  /** `shown` is called when the stage gets its first size, which is when it is in the page. */
  constructor(host: { click(): void; shown(): void }) {
    const { root } = this;
    Object.assign(root.style, {
      position: "relative", width: "100%", height: "100%", overflow: "hidden", outlineOffset: "-2px",
      display: "flex", alignItems: "center", justifyContent: "center", gap: `${GAP}px`,
    });
    root.tabIndex = 0;
    root.setAttribute("role", "group");
    root.setAttribute("aria-label", "The recorded screen. Space plays and pauses, the arrow keys go from frame to frame, V changes between 3D and flat. In 3D W, A, S and D turn the device, with Shift they move it, plus and minus zoom, 1 to 5 are views, and C follows the device.");
    this.#sizes = new ResizeObserver(([e]) => {
      const before = this.#room;
      const { width, height } = e.contentRect;
      this.#room = { width, height };
      this.#fit();
      if (before.width === 0 && width > 0) host.shown();
    });
    this.#sizes.observe(root);
    root.addEventListener("click", () => host.click(), { signal: this.#stop.signal });
  }

  /** The screens to show, in the order they stand. */
  open(displays: { name: Display; own: Size | null }[]) {
    for (const [name, { canvas }] of this.#glasses) {
      if (displays.some((d) => d.name === name)) continue;
      canvas.remove();
      canvas.width = canvas.height = 0;
      this.#glasses.delete(name);
    }
    for (const { name, own } of displays) {
      const have = this.#glasses.get(name);
      if (have) have.own = own;
      else {
        const canvas = document.createElement("canvas");
        Object.assign(canvas.style, { display: "block", flex: "none", borderRadius: "8px", background: "#000000" });
        canvas.setAttribute("role", "img");
        canvas.setAttribute("aria-label", `${displays.length > 1 ? `The ${name} screen` : "The recorded screen"}: no picture yet`);
        if (own) [canvas.width, canvas.height] = [own.width, own.height].map((n) => Math.max(1, Math.round((n * 100) / Math.max(own.width, own.height))));
        this.#glasses.set(name, { canvas, g: canvas.getContext("2d")!, own });
      }
    }
    // Moves those that are there already.
    this.root.append(...displays.map((d) => this.#glasses.get(d.name)!.canvas));
    const lit = this.#lit;
    this.#lit = null;
    if (lit && this.#glasses.has(lit)) this.light(lit);
    this.#fit();
  }

  get displays(): Display[] {
    return [...this.#glasses.keys()];
  }

  /** Draws the picture's part of the frame in its own pixels; the browser scales it. */
  draw({ frame, display, rect }: Shown) {
    const glass = this.#glasses.get(display);
    if (!glass) return;
    const { canvas, g } = glass;
    const { x, y, width, height } = rect;
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width;
      canvas.height = height;
      this.#fit();
    }
    g.drawImage(frame, x, y, width, height, 0, 0, width, height);
  }

  /** The glass of a screen that hasn't shown anything yet. */
  blank(display: Display) {
    const glass = this.#glasses.get(display);
    glass?.g.clearRect(0, 0, glass.canvas.width, glass.canvas.height);
  }

  /** Which screen is on. */
  light(display: Display) {
    if (this.#lit === display) return;
    this.#lit = display;
    const many = this.#glasses.size > 1;
    for (const [name, { canvas }] of this.#glasses) {
      const on = name === display;
      canvas.style.opacity = on ? "1" : OFF;
      const screen = many ? `The ${name} screen` : "The recorded screen";
      canvas.setAttribute("aria-label", on ? screen : `${screen}, off: the last picture it had`);
    }
  }

  #fit() {
    const all = [...this.#glasses.values()];
    if (all.length === 0 || this.#room.width === 0) return;
    // The picture's shape, at the display's size: a turned device has a turned picture.
    const sizes = all.map(({ canvas: { width, height }, own }) => {
      const k = own ? Math.max(own.width, own.height) / Math.max(width, height) : 1;
      return { width: width * k, height: height * k };
    });
    const { scale, column } = fit(sizes, this.#room);
    this.root.style.flexDirection = column ? "column" : "row";
    all.forEach(({ canvas }, i) => {
      Object.assign(canvas.style, { width: `${Math.round(sizes[i].width * scale)}px`, height: `${Math.round(sizes[i].height * scale)}px` });
    });
  }

  dispose() {
    this.#stop.abort("closed"); // Not the default reason: Chrome keeps that DOMException, and with it the closed player.
    this.#sizes.disconnect();
    this.open([]);
    this.root.remove();
  }
}
