// What the player asks of the page around it: its theme, and when something was painted.
import type { Theme } from "./types.js";

/** Resolves once what was drawn before the call is on screen; at once in a hidden page, which paints nothing. */
export function afterPaint(): Promise<void> {
  if (document.hidden) return Promise.resolve();
  return new Promise((done) => {
    const hidden = () => {
      document.removeEventListener("visibilitychange", hidden);
      done();
    };
    document.addEventListener("visibilitychange", hidden);
    // An animation frame runs just before the paint; a message sent in it arrives after.
    requestAnimationFrame(() => {
      const c = new MessageChannel();
      c.port1.onmessage = () => {
        c.port1.close();
        hidden();
      };
      c.port2.postMessage(0);
    });
  });
}

/** For a page without shadcn's variables: its default theme's, light and dark. */
const LIGHT = ["#ffffff", "#0a0a0a", "#f5f5f5", "#737373", "#e5e5e5", "#171717", "#e7000b"];
const DARK = ["#0a0a0a", "#fafafa", "#262626", "#a1a1a1", "#2e2e2e", "#e5e5e5", "#ff6467"];
const CHARTS = ["#2a78d6", "#1a9a6c", "#7a5af0", "#b7791f", "#c2417f"];

/** The page's theme as `el` has it: shadcn's variables may be set on any element around it. */
export function readTheme(el: Element): Theme {
  const css = getComputedStyle(el);
  const canvas = document.createElement("canvas");
  canvas.width = canvas.height = 1;
  const g = canvas.getContext("2d", { willReadFrequently: true })!;
  /** What a color looks like over `under`: the dark theme's border is white at 10%. */
  const seen = (color: string, under: string): [number, number, number] => {
    for (const c of [under, color]) {
      // What isn't a color leaves the one before.
      g.fillStyle = c;
      g.fillRect(0, 0, 1, 1);
    }
    const [r, green, b] = g.getImageData(0, 0, 1, 1).data;
    return [r, green, b];
  };
  const hex = (rgb: number[]) => `#${rgb.map((v) => v.toString(16).padStart(2, "0")).join("")}`;
  const own = css.getPropertyValue("--background").trim();
  const scheme = matchMedia("(prefers-color-scheme: dark)").matches ? DARK : LIGHT;
  const back = seen(own || scheme[0], scheme[0]);
  const dark = 0.2126 * back[0] + 0.7152 * back[1] + 0.0722 * back[2] < 128;
  const [, foreground, muted, mutedForeground, border, primary, destructive] = dark ? DARK : LIGHT;
  const background = hex(back);
  const color = (name: string, other: string) => hex(seen(css.getPropertyValue(name).trim() || other, background));
  return {
    dark,
    background,
    foreground: color("--foreground", foreground),
    muted: color("--muted", muted),
    mutedForeground: color("--muted-foreground", mutedForeground),
    border: color("--border", border),
    primary: color("--primary", primary),
    destructive: color("--destructive", destructive),
    charts: CHARTS.map((c, i) => color(`--chart-${i + 1}`, c)),
    fontFamily: css.fontFamily,
  };
}

/** What a color of a theme is, red, green and blue; black for one that isn't a color. */
export function channels(color: string): [number, number, number] {
  const canvas = document.createElement("canvas");
  canvas.width = canvas.height = 1;
  const g = canvas.getContext("2d", { willReadFrequently: true })!;
  g.fillStyle = color;
  g.fillRect(0, 0, 1, 1);
  const [r, green, b] = g.getImageData(0, 0, 1, 1).data;
  return [r, green, b];
}

/** Calls `changed` when the page's theme may have changed, until `signal` is aborted. */
export function watchTheme(changed: () => void, signal: AbortSignal) {
  const watch = new MutationObserver(changed);
  for (const el of [document.documentElement, document.body]) watch.observe(el, { attributeFilter: ["class", "style", "data-theme"] });
  signal.addEventListener("abort", () => watch.disconnect());
  matchMedia("(prefers-color-scheme: dark)").addEventListener("change", changed, { signal });
}
