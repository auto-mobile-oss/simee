// The timeline's two canvases: the lanes, painted from the core module's drawing when the span or the rows change, and
// over them the range, the hover line, the playhead and the selected row, painted every frame.
import { visible } from "./errors.js";
import type { CoreModule } from "./modules.js";
import type { Hover, Ns, Theme, VideoPart } from "./types.js";

/** How far a press may move and still be a click. */
const SLOP = 4;
/** Numbers a shape in a drawing. */
const STRIDE = 8;
const FONT_PX = 11;

type Recording = InstanceType<CoreModule["Recording"]>;
type Timeline = InstanceType<CoreModule["Timeline"]>;
export interface RoleInfo { role: string; track?: string; client?: number; tone?: string; metric?: string }
export interface LanePlace { name: string; label: string; y: number; height: number }
interface Hit { lane: string; tNs: Ns; text: string; row: number | null }
interface Ink { color: string; alpha: number }

export interface LanesHost {
  /** `cancel`: the browser took the pointer for something else, such as scrolling the page. */
  scrub(tNs: Ns, phase: "start" | "move" | "end" | "cancel"): void;
  pick(hit: { lane: string; tNs: Ns; row: number | null }): void;
  range(a: Ns, b: Ns): void;
  hover(h: Hover | null): void;
  /** Something changed that the next frame must draw. */
  invalidate(): void;
  /** The span on screen changed. */
  moved(): void;
  /** The timeline has its first size, which is when it is in the page. */
  shown(): void;
}

export interface SelectedPlace { lane: string; row: number }

const LANE_CHARTS: Record<string, number> = { input: 0, device: 1, app: 2, network: 0, signposts: 3, marker: 4, attachments: 1, client: 2 };

/** What each role of a drawing is painted with, by its number. `clients`: the clients' own colors, by theirs. */
export function inks(roles: RoleInfo[], metrics: string[], t: Theme, clients: (string | null)[] = []): Ink[] {
  const chart = (i: number) => t.charts[i % t.charts.length] ?? t.primary;
  const marked = ({ track, client, tone }: RoleInfo) => {
    if (tone === "plain") return clients[client ?? -1] ?? chart(LANE_CHARTS[track ?? ""] ?? 0);
    if (tone === "ok") return chart(1);
    return tone === "redirect" ? chart(3) : t.destructive;
  };
  const plain: Record<string, [string, number]> = {
    ruler: [t.border, 1],
    tick: [t.border, 0.6],
    label: [t.mutedForeground, 1],
    divider: [t.border, 0.6],
    video: [t.mutedForeground, 0.25],
    lines: [t.mutedForeground, 0.55],
    error: [t.destructive, 1],
    attachment: [chart(LANE_CHARTS.attachments), 0.35],
    "attachment-start": [chart(LANE_CHARTS.attachments), 1],
    "attachment-name": [t.foreground, 1],
    range: [t.primary, 0.14],
    pointer: [t.mutedForeground, 0.6],
    playhead: [t.primary, 1],
  };
  return roles.map((r) => {
    if (r.role === "dot") return { color: marked(r), alpha: 1 };
    if (r.role === "bar") return { color: marked(r), alpha: 0.85 };
    if (r.metric) return { color: chart(metrics.indexOf(r.metric)), alpha: r.role === "spread" ? 0.4 : 1 };
    const [color, alpha] = plain[r.role] ?? [t.mutedForeground, 1];
    return { color, alpha };
  });
}

/** `text`, shortened to its room. */
function cut(g: CanvasRenderingContext2D, text: string, room: number): string {
  if (g.measureText(text).width <= room) return text;
  const letters = [...text];
  let [fits, over] = [0, letters.length];
  while (over - fits > 1) {
    const n = (fits + over) >> 1;
    if (g.measureText(`${letters.slice(0, n).join("")}…`).width <= room) fits = n;
    else over = n;
  }
  return fits > 0 ? `${letters.slice(0, fits).join("").trimEnd()}…` : "";
}

/** Paints a drawing, on points of `scale` pixels. */
export function paint(g: CanvasRenderingContext2D, drawing: Float32Array, texts: string[], ink: Ink[], scale: number) {
  const sharp = (v: number) => Math.round(v * scale) / scale;
  let role = -1;
  for (let i = 0; i + STRIDE <= drawing.length; i += STRIDE) {
    const [kind, r, x, y, a, b, width, text] = drawing.subarray(i, i + STRIDE);
    if (r !== role) {
      role = r;
      const { color, alpha } = ink[r] ?? { color: "#888888", alpha: 1 };
      g.fillStyle = g.strokeStyle = color;
      g.globalAlpha = alpha;
    }
    if (kind === 0) g.fillRect(x, y, a, b);
    // An upright or level line on whole device pixels is sharp.
    else if (kind === 1 && x === a) g.fillRect(sharp(x - width / 2), Math.min(y, b), Math.max(width, 1 / scale), Math.abs(b - y));
    else if (kind === 1 && y === b) g.fillRect(Math.min(x, a), sharp(y - width / 2), Math.abs(a - x), Math.max(width, 1 / scale));
    else if (kind === 2 && x === a && y === b) {
      g.beginPath();
      g.arc(x, y, width / 2, 0, Math.PI * 2);
      g.fill();
    } else if (kind === 4) {
      const line = cut(g, visible(texts[text] ?? ""), a);
      if (line) g.fillText(line, x, y + b / 2 + 0.5);
    } else {
      // A path's points follow it: there `x` is how many.
      const n = kind === 3 ? x : 2;
      const from = kind === 3 ? i + STRIDE : i + 2;
      g.lineWidth = width;
      g.lineCap = kind === 2 ? "round" : "butt";
      g.beginPath();
      for (let p = 0; p < n; p++) g.lineTo(drawing[from + 2 * p], drawing[from + 2 * p + 1]);
      g.stroke();
      if (kind === 3) i += 2 * n;
    }
  }
  g.globalAlpha = 1;
}

function layer(): { canvas: HTMLCanvasElement; g: CanvasRenderingContext2D } {
  const canvas = document.createElement("canvas");
  // Properties, not a style attribute: a strict Content-Security-Policy refuses those.
  Object.assign(canvas.style, { position: "absolute", left: "0", top: "0", display: "block", pointerEvents: "none" });
  canvas.setAttribute("aria-hidden", "true");
  return { canvas, g: canvas.getContext("2d")! };
}

/** Tells a video's screens apart, where it has several: the inner one's parts are darker, and each says which it is. */
export function paintParts(g: CanvasRenderingContext2D, parts: VideoPart[], band: LanePlace, xOf: (tNs: Ns) => number, width: number, t: Theme) {
  if (new Set(parts.map((p) => p.display).filter((d) => d !== null)).size < 2) return;
  for (const { t0, t1, display } of parts) {
    const [a, b] = [Math.max(0, xOf(t0)), Math.min(width, xOf(t1))];
    if (b <= a) continue;
    g.fillStyle = t.mutedForeground;
    g.globalAlpha = 0.25;
    if (display === "inner") g.fillRect(a, band.y + 2, b - a, band.height - 4);
    g.globalAlpha = 1;
    // A line where the screen changed.
    g.fillStyle = t.background;
    if (a > 0) g.fillRect(a, band.y + 2, 1, band.height - 4);
    g.fillStyle = t.foreground;
    if (!display) continue;
    const name = cut(g, display === "inner" ? "Inner" : "Outer", b - a - 12);
    if (name.length > 1) g.fillText(name, a + 6, band.y + band.height / 2 + 0.5);
  }
}

export class Lanes {
  readonly root = document.createElement("div");
  readonly #host: LanesHost;
  readonly #under = layer();
  readonly #over = layer();
  readonly #sizes: ResizeObserver;
  readonly #stop = new AbortController();
  #model: { recording: Recording; timeline: Timeline; roles: RoleInfo[]; metrics: string[] } | null = null;
  #places: LanePlace[] = [];
  #ruler = 0;
  #height = 0;
  #width = 0;
  #theme: Theme | null = null;
  #inks: Ink[] = [];
  #clients: (string | null)[] = [];
  #parts: VideoPart[] = [];
  #stale = true;
  #pointer: { x: number; y: number } | null = null;
  #hoverStale = false;
  #hovering = false;

  constructor(host: LanesHost) {
    this.#host = host;
    const { root } = this;
    Object.assign(root.style, { position: "relative", width: "100%", overflow: "hidden", touchAction: "pan-y", userSelect: "none" });
    root.style.setProperty("-webkit-user-select", "none");
    root.style.outlineOffset = "-2px";
    // Its keys are the player's: whoever clicks a row goes on from there with them.
    root.tabIndex = 0;
    root.setAttribute("role", "group");
    root.setAttribute("aria-label", "The recording's tracks over time. The down and up arrow keys select a row and go from one to the next, lane after lane.");
    root.append(this.#under.canvas, this.#over.canvas);
    this.#sizes = new ResizeObserver(([e]) => {
      const width = Math.floor(e.contentRect.width);
      if (width === this.#width || width === 0) return;
      const first = this.#width === 0;
      this.#width = width;
      this.#model?.timeline.setWidth(width);
      this.changed();
      if (first) host.shown();
    });
    this.#sizes.observe(root);
    this.#listen();
    this.#watchScale();
  }

  /** A page that goes to another display, or is zoomed, has other pixels: the same size is painted anew. */
  #watchScale() {
    matchMedia(`(resolution: ${devicePixelRatio || 1}dppx)`).addEventListener("change", () => {
      this.changed();
      this.#watchScale();
    }, { once: true, signal: this.#stop.signal });
  }

  open(core: CoreModule, recording: Recording, timeline: Timeline) {
    this.#model = { recording, timeline, ...(JSON.parse(core.names()) as { roles: RoleInfo[]; metrics: string[] }) };
    if (this.#width > 0) timeline.setWidth(this.#width);
    if (this.#theme) this.theme(this.#theme);
  }

  /** The metrics of the lane `perf` and their colors. */
  get metrics(): { name: string; color: string }[] {
    const m = this.#model;
    return m?.metrics.map((name) => ({ name, color: this.#inks[m.roles.findIndex((r) => r.metric === name)]?.color ?? "" })) ?? [];
  }

  get ruler(): number {
    return this.#ruler;
  }

  set parts(parts: VideoPart[]) {
    this.#parts = parts;
    this.changed();
  }

  /** The clients' own colors, by their numbers; null for the theme's. Each is `#rrggbb`. */
  set clients(colors: (string | null)[]) {
    if (colors.join() === this.#clients.join()) return;
    this.#clients = colors;
    if (this.#theme) this.theme(this.#theme);
  }

  /** Takes where the lanes are now, and gives it. */
  lay(): LanePlace[] {
    const m = this.#model;
    if (!m) return [];
    this.#places = JSON.parse(m.timeline.lanes(m.recording)) as LanePlace[];
    this.#height = Math.ceil(m.timeline.height(m.recording));
    this.#ruler = Math.min(this.#height, ...this.#places.map((l) => l.y));
    this.root.style.height = `${this.#height}px`;
    this.changed();
    return this.#places;
  }

  theme(t: Theme) {
    this.#theme = t;
    if (this.#model) this.#inks = inks(this.#model.roles, this.#model.metrics, t, this.#clients);
    this.changed();
  }

  /** The span, the rows, the size or the colors changed. */
  changed() {
    this.#stale = true;
    this.#hoverStale = true;
    this.#host.invalidate();
  }

  /** Brings a time on screen. While playing the view turns a page at a time: moving on every frame would paint it all each time. */
  follow(tNs: Ns) {
    const t = this.#model?.timeline;
    if (!t || t.whole || (tNs >= t.startNs && tNs < t.endNs)) return;
    if (t.wheel(0.1 * this.#width - t.xOf(tNs), 0, 0)) this.moved();
  }

  moved() {
    this.changed();
    this.#host.moved();
  }

  /** Draws what changed; once an animation frame. */
  frame(selected: SelectedPlace | null) {
    const m = this.#model;
    if (!m || this.#width === 0 || this.#height === 0) return;
    const [w, h, s] = [this.#width, this.#height, devicePixelRatio || 1];
    const [pw, ph] = [Math.round(w * s), Math.round(h * s)];
    for (const { canvas } of [this.#under, this.#over]) {
      if (canvas.width === pw && canvas.height === ph) continue;
      canvas.width = pw;
      canvas.height = ph;
      Object.assign(canvas.style, { width: `${w}px`, height: `${h}px` });
      this.#stale = true;
    }
    const clear = (g: CanvasRenderingContext2D) => {
      g.setTransform(s, 0, 0, s, 0, 0);
      g.clearRect(0, 0, w, h);
    };
    if (this.#stale) {
      this.#stale = false;
      const { g } = this.#under;
      clear(g);
      g.font = `${FONT_PX}px ${this.#theme?.fontFamily ?? "sans-serif"}`;
      g.textBaseline = "middle";
      g.lineJoin = "round";
      const drawing = m.timeline.draw(m.recording);
      paint(g, drawing, m.timeline.texts().split("\n"), this.#inks, s);
      const band = this.#places.find((l) => l.name === "video");
      if (band && this.#theme) paintParts(g, this.#parts, band, (t) => m.timeline.xOf(t), w, this.#theme);
    }
    if (this.#hoverStale) {
      this.#hoverStale = false;
      this.#point();
    }
    const { g } = this.#over;
    clear(g);
    if (selected) this.#outline(g, w, selected);
    paint(g, m.timeline.drawOver(m.recording, this.#pointer?.x), [], this.#inks, s);
  }

  /** The selected row, in the part of its lane that it is drawn in. */
  #outline(g: CanvasRenderingContext2D, w: number, { lane, row }: SelectedPlace) {
    const m = this.#model!;
    // None in a hidden lane, and for the rows that the timeline doesn't draw.
    const place = m.timeline.placeOf(m.recording, lane, row);
    if (!place) return;
    const [x0, x1, y, height] = place;
    if (x1 < 0 || x0 > w) return;
    const [a, b] = [Math.max(-8, x0 - 5), Math.min(w + 8, x1 + 5)];
    // A packed lane's rows are close to each other: there the outline touches them.
    const inset = Math.min(2, height / 8);
    g.strokeStyle = this.#theme?.foreground ?? "#888888";
    g.lineWidth = 1.5;
    g.beginPath();
    g.roundRect(a, y + inset, b - a, height - 2 * inset, Math.min(5, height / 3));
    g.stroke();
  }

  /** What the pointer is over, asked once a frame. */
  #point() {
    const p = this.#pointer;
    const hit = p && this.#hit(p.x, p.y);
    const ruler = p && p.y < this.#ruler;
    this.root.style.cursor = ruler ? "ew-resize" : hit?.row != null ? "pointer" : "default";
    if (!hit && !this.#hovering) return;
    this.#hovering = !!hit;
    const place = this.#places.find((l) => l.name === hit?.lane);
    this.#host.hover(hit && place && p
      ? { track: hit.lane as Hover["track"], row: hit.row, tNs: hit.tNs, text: visible(hit.text), x: p.x, y: place.y, height: place.height }
      : null);
  }

  #hit(x: number, y: number): Hit | null {
    const m = this.#model;
    const json = m?.timeline.hit(m.recording, x, y);
    return json ? (JSON.parse(json) as Hit) : null;
  }

  #listen() {
    const { root } = this;
    const host = this.#host;
    const { signal } = this.#stop;
    const at = (e: MouseEvent) => {
      const r = root.getBoundingClientRect();
      return { x: e.clientX - r.x, y: e.clientY - r.y };
    };
    const point = (p: { x: number; y: number } | null) => {
      this.#pointer = p;
      this.#hoverStale = true;
      host.invalidate();
    };
    let press: { id: number; x: number; kind: "scrub" | "range" | "maybe" } | null = null;
    root.addEventListener("pointerdown", (e) => {
      const t = this.#model?.timeline;
      if (e.button !== 0 || !t || press) return;
      const { x, y } = at(e);
      root.setPointerCapture(e.pointerId);
      press = { id: e.pointerId, x, kind: e.shiftKey ? "range" : y < this.#ruler ? "scrub" : "maybe" };
      if (press.kind === "scrub") host.scrub(t.tAt(x), "start");
    }, { signal });
    root.addEventListener("pointermove", (e) => {
      const t = this.#model?.timeline;
      // Another finger than the one that drags.
      if (!t || (press && press.id !== e.pointerId)) return;
      const p = at(e);
      if (press?.kind === "maybe" && Math.abs(p.x - press.x) > SLOP) {
        press.kind = "scrub";
        host.scrub(t.tAt(p.x), "start");
      }
      point(press && press.kind !== "maybe" ? null : p);
      if (press?.kind === "scrub") host.scrub(t.tAt(p.x), "move");
      else if (press?.kind === "range") host.range(t.tAt(press.x), t.tAt(p.x));
    }, { signal });
    const up = (e: PointerEvent) => {
      const t = this.#model?.timeline;
      if (press?.id !== e.pointerId) return;
      const was = press;
      press = null;
      if (!was || !t) return;
      const p = at(e);
      // Where a cancelled pointer was isn't said.
      if (was.kind === "scrub") host.scrub(t.tAt(p.x), e.type === "pointerup" ? "end" : "cancel");
      else if (was.kind === "maybe" && e.type === "pointerup") {
        const hit = this.#hit(p.x, p.y);
        if (hit) host.pick(hit);
      }
      point(e.type === "pointerup" ? p : null);
    };
    root.addEventListener("pointerup", up, { signal });
    root.addEventListener("pointercancel", up, { signal });
    root.addEventListener("pointerleave", () => !press && point(null), { signal });
    root.addEventListener("wheel", (e) => {
      const t = this.#model?.timeline;
      if (!t) return;
      // The page keeps its plain vertical wheel. A pinch arrives as a wheel with ctrl.
      const zooms = e.ctrlKey || e.metaKey;
      const across = e.deltaX || (e.shiftKey ? e.deltaY : 0);
      if (!zooms && Math.abs(across) < Math.abs(e.deltaY)) return;
      e.preventDefault();
      const zoom = -e.deltaY * (Math.abs(e.deltaY) < 50 ? 2 : 0.6);
      if (t.wheel(zooms ? 0 : -across, zooms ? zoom : 0, at(e).x)) this.moved();
    }, { passive: false, signal });
  }

  /** Zooms about a time, or about the middle when that is off the screen. */
  zoom(factor: number, tNs: Ns) {
    const t = this.#model?.timeline;
    if (!t) return;
    const x = t.xOf(tNs);
    t.zoom(factor, x >= 0 && x <= this.#width ? x : this.#width / 2);
    this.moved();
  }

  dispose() {
    this.#stop.abort("closed"); // Not the default reason: Chrome keeps that DOMException, and with it the closed player.
    this.#sizes.disconnect();
    this.#model = null;
    // The pixels go now, not when the canvases are collected.
    for (const { canvas } of [this.#under, this.#over]) canvas.width = canvas.height = 0;
    this.root.remove();
  }
}
