// The player as a page without parts of its own shows it: the picture, the timeline with its lanes' names, and the
// browser's own controls. All colors are the page's shadcn variables. No style element and no style attribute, so a
// strict Content-Security-Policy takes it.
import { visible } from "./errors.js";
import { createPlayer } from "./engine.js";
import type { LaneInfo, Player, PlayerOptions, PlayerState, Tick } from "./types.js";

const RATES = [0.25, 0.5, 1, 1.5, 2, 4];

type Style = Partial<Record<keyof CSSStyleDeclaration & string, string>>;

function make<K extends keyof HTMLElementTagNameMap>(tag: K, style: Style, attributes: Record<string, string> = {}): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  Object.assign(el.style, style);
  for (const [name, value] of Object.entries(attributes)) el.setAttribute(name, value);
  return el;
}

/** What a screen reader hears, and sighted people read under the picture; the running time isn't part of it. */
function said(s: PlayerState): string {
  if (s.error) return s.error.message;
  if (s.status === "loading") return "Loading the recording…";
  if (s.buffering) return "Waiting for the video…";
  // Choosing a row stops playing; what is wrong with the sound matters again once it goes on.
  if (s.selected && !s.playing) {
    const { track, row, count, summary } = s.selected;
    const label = s.lanes.find((l) => l.name === track)?.label ?? track;
    return summary ? `${label}: ${summary}` : `${label}: ${row + 1} of ${count}`;
  }
  const flat = s.flat ? `Flat view. ${s.flat.message}` : "";
  return s.sound.message && !s.muted ? `${flat} No sound: ${s.sound.message}`.trim() : flat;
}

/** Puts a player into `host`, which gives it its width and, when it has one, its height. */
export function mountPlayer(host: HTMLElement, o: PlayerOptions): Player {
  const player = createPlayer(o);
  const root = make("div", {
    display: "flex", flexDirection: "column", gap: "8px", width: "100%", height: "100%", minHeight: "0", boxSizing: "border-box",
    color: "var(--foreground, inherit)", fontSize: "13px",
  }, { role: "region", "aria-label": "Recording" });
  const picture = make("div", { flex: "1 1 320px", minHeight: "160px" });
  picture.append(player.stage);

  const bar = make("div", { display: "flex", flexWrap: "wrap", alignItems: "center", gap: "8px" }, { role: "group", "aria-label": "Playback" });
  const button = make("button", { font: "inherit", minWidth: "4.5em" }, { type: "button" });
  const time = make("span", { fontVariantNumeric: "tabular-nums", whiteSpace: "nowrap" });
  const slider = make("input", { flex: "1 1 120px", minWidth: "0", accentColor: "var(--primary, auto)" }, { type: "range", min: "0", max: "0", step: "any", "aria-label": "Time" });
  const rate = make("select", { font: "inherit" }, { "aria-label": "Speed" });
  for (const r of RATES) rate.append(new Option(`${r}×`, String(r), r === 1, r === 1));
  const mute = make("button", { font: "inherit", minWidth: "4.5em" }, { type: "button" });
  bar.append(button, time, slider, rate, mute);

  const tracks = make("div", { display: "flex", alignItems: "flex-start", gap: "8px", overflowY: "auto", flex: "0 1 auto" });
  const names = make("div", { position: "relative", flex: "none", width: "84px", fontSize: "11px", color: "var(--muted-foreground, inherit)" }, { "aria-hidden": "true" });
  const lanes = make("div", { flex: "1 1 0", minWidth: "0" });
  lanes.append(player.timeline);
  tracks.append(names, lanes);
  const status = make("div", { minHeight: "1.4em", color: "var(--muted-foreground, inherit)" }, { role: "status" });
  root.append(picture, bar, tracks, status);

  let drawn: LaneInfo[] | null = null;
  const name = (all: LaneInfo[]) => {
    if (all === drawn) return;
    drawn = all;
    names.replaceChildren(...all.flatMap(({ label, place }) => {
      if (!place) return [];
      const el = make("div", {
        position: "absolute", left: "0", right: "0", top: `${place.y}px`, height: `${place.height}px`, lineHeight: `${place.height}px`,
        overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap",
      });
      el.textContent = label;
      return [el];
    }));
  };
  const text = (el: HTMLElement, t: string) => {
    if (el.textContent !== t) el.textContent = t;
  };
  const show = () => {
    const s = player.getState();
    root.setAttribute("aria-label", s.title ? `Recording: ${s.title}` : "Recording");
    root.setAttribute("aria-busy", String(s.status === "loading"));
    text(button, s.playing ? "Pause" : "Play");
    button.disabled = slider.disabled = rate.disabled = s.status !== "ready";
    slider.max = String(s.durationNs);
    slider.setAttribute("aria-valuetext", `${(s.tNs / 1e9).toFixed(1)} of ${(s.durationNs / 1e9).toFixed(1)} seconds`);
    if (![...rate.options].some((r) => Number(r.value) === s.rate)) rate.append(new Option(`${s.rate}×`, String(s.rate)));
    rate.value = String(s.rate);
    text(mute, s.muted ? "Unmute" : "Mute");
    mute.style.display = s.sound.status === "none" ? "none" : "";
    name(s.lanes);
    text(status, said(s));
  };
  const off = [
    player.subscribe(show),
    player.onTick(({ tNs, time: t }: Tick) => {
      time.textContent = t;
      slider.value = String(tNs);
    }),
    player.onHover((h) => text(status, h ? visible(h.text) : said(player.getState()))),
  ];
  // They go with the elements, which nothing else holds.
  button.addEventListener("click", () => (player.getState().playing ? player.pause() : player.play()));
  slider.addEventListener("input", () => void player.seek(slider.valueAsNumber));
  mute.addEventListener("click", () => player.setMuted(!player.getState().muted));
  rate.addEventListener("change", () => player.setRate(Number(rate.value)));
  root.addEventListener("keydown", (e) => player.key(e));
  show();
  host.append(root);

  const dispose = player.dispose.bind(player);
  player.dispose = () => {
    for (const f of off) f();
    dispose();
    root.remove();
  };
  return player;
}
