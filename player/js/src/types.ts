// The player's public types. The copied shadcn parts are written against them, so a change here is a breaking one.

/** Nanoseconds from the recording's start. A number is exact for the first 104 days. */
export type Ns = number;
/** A foldable's screens; a device with one screen has `inner`. */
export type Display = "inner" | "outer";
export type View = "2d" | "3d";
export type Track =
  | "input" | "device" | "app" | "marker" | "network" | "signposts" | "logs" | "perf" | "attachments" | "state"
  | `client:${string}`;

/** Degrees; `zoom` in stops. */
export interface Camera { yaw: number; pitch: number; zoom: number; panX: number; panY: number }
export interface CameraStep extends Partial<Camera> { atNs: Ns; seconds: number; ease?: string }
export type CameraMode = "auto" | "free" | { script: CameraStep[] };

/** Colors as CSS writes them, for the canvases: they can't read the page's variables themselves. */
export interface Theme {
  dark: boolean;
  background: string;
  foreground: string;
  muted: string;
  mutedForeground: string;
  border: string;
  primary: string;
  destructive: string;
  /** Five colors for the lanes and the metrics. */
  charts: string[];
  fontFamily: string;
}

/** Where a recording's files come from. */
export interface RecordingSource {
  /**
   * A file of the recording, by its path in it, or the bytes of `range` (`end` is exclusive and may be past the file's).
   * Answer as a web server does: 206 with `Content-Range` for a range, or 200 with the whole file; 404 for none.
   */
  read(path: string, range: { start: number; end: number } | null, signal: AbortSignal): Promise<Response>;
}

export interface PlayerOptions {
  /** The address of the recording's folder, or an object that reads its files. */
  src: string | RecordingSource;
  /** For an address: the page's own `fetch`, with its sign-in. Without it no cookie goes to another origin. */
  fetch?: typeof fetch;
  /** Default `3d`; where that can't be shown the picture is flat, and `viewchange` says why. */
  view?: View;
  /** Default `auto`. */
  camera?: CameraMode;
  /** Default: the page's shadcn variables (`--background`, …), read again when they change. */
  theme?: Theme;
  muted?: boolean;
  /** 0 to 1. */
  volume?: number;
}

/** Why the picture is flat although 3D was asked for. */
export type FlatReason = "no-webgpu" | "device-lost" | "no-body" | "gpu-error";
export type ErrorCode = "fetch" | "missing" | "format" | "version" | "decode" | "limit" | "gpu";

export interface PlayerEvents {
  /** The picture and the rows are there. */
  ready: { durationNs: Ns; displays: Display[]; rows: number };
  /** At most once an animation frame. */
  timeupdate: { tNs: Ns; playing: boolean };
  select: { track: Track; row: number; tNs: Ns } | null;
  viewchange: { view: View; reason?: FlatReason };
  camerachange: { mode: "auto" | "free" | "script"; camera: Camera };
  error: { code: ErrorCode; message: string };
}

/** A lane of the timeline, or a list of rows it doesn't draw (`state`, a client's). */
export interface LaneInfo {
  name: Track | "video";
  label: string;
  count: number;
  /** Where it is drawn, in CSS pixels from the timeline's top; null when it isn't. */
  place: { y: number; height: number } | null;
}

export interface SelectedRow {
  track: Track;
  row: number;
  /** Rows in its track. */
  count: number;
  tNs: Ns;
  endNs: Ns | null;
  summary: string;
  /** The row as its file has it. It is the recorded app's text: show it as text, through `visible`. */
  json: Record<string, unknown>;
}

/** What changes now and then. Each change is a new object. */
export interface PlayerState {
  /** `failed`: nothing can be shown. A recording whose video alone can't be shown is `ready` and has an `error`. */
  status: "loading" | "ready" | "failed";
  error: { code: ErrorCode; message: string } | null;
  /** The recording's label or its device's name. */
  title: string;
  /** It is still being recorded. */
  live: boolean;
  durationNs: Ns;
  /** The playhead when it last stopped or jumped, and four times a second while playing. */
  tNs: Ns;
  playing: boolean;
  /** Playing waits for the network. */
  buffering: boolean;
  rate: number;
  view: View;
  flat: { reason: FlatReason; message: string } | null;
  camera: "auto" | "free" | "script";
  displays: Display[];
  lanes: LaneInfo[];
  /** The part of the recording that the timeline shows. */
  span: { t0: Ns; t1: Ns; whole: boolean };
  range: { t0: Ns; t1: Ns; loop: boolean } | null;
  selected: SelectedRow | null;
  muted: boolean;
  volume: number;
}

/** What changes every frame. */
export interface Tick {
  tNs: Ns;
  /** `m:ss.cc`. */
  time: string;
  /** How far the playhead is, 0 to 1. */
  share: number;
  /** How the device was held; null when the recording doesn't say. */
  device: {
    /** The hinge in degrees. */
    angle: number | null;
    moving: boolean;
    display: Display | "both" | null;
    posture: string | null;
  } | null;
}

/** What the pointer is over in the timeline. */
export interface Hover { track: Track | "video"; row: number | null; tNs: Ns; text: string; x: number; y: number; height: number }

export interface PlayerStats {
  decoded: number;
  /** Frames shown while playing. */
  shown: number;
  /** Frames that weren't shown because they were decoded too late. */
  late: number;
  /** Frames that were ready in time, for which the browser gave no animation frame. */
  missed: number;
  wasmBytes: number;
}

export interface Player {
  /** The picture and the timeline, for a page that lays them out itself. The timeline has a height of its own. */
  readonly stage: HTMLElement;
  readonly timeline: HTMLElement;
  play(): void;
  pause(): void;
  /**
   * Resolves once the frame of that time is on screen. A newer seek may take its place: then `superseded` is true, and
   * the frame is the newer one's. Rejects when the frame can't be shown; the `error` event says so too.
   */
  seek(tNs: Ns): Promise<{ frameTNs: Ns; superseded: boolean }>;
  /** The frame after or before the one shown. */
  step(by: 1 | -1): Promise<void>;
  /** 0.25 to 4. */
  setRate(rate: number): void;
  setView(view: View): Promise<void>;
  setCamera(mode: CameraMode): void;
  setVolume(volume: number): void;
  setMuted(muted: boolean): void;
  /** `null` goes back to the page's own variables. */
  setTheme(theme: Theme | null): void;
  zoomTimeline(t0: Ns, t1: Ns): void;
  /** The range that `L` plays over and over; null clears it. */
  selectRange(range: { t0: Ns; t1: Ns } | null): void;
  /** The lanes not to draw. */
  hideLanes(names: string[]): void;
  select(row: { track: Track; row: number } | null): void;
  getState(): PlayerState;
  /** Calls `f` after each change of `getState()`. */
  subscribe(f: () => void): () => void;
  /** Calls `f` in every frame in which the time or the device moved, and once at once. */
  onTick(f: (t: Tick) => void): () => void;
  onHover(f: (h: Hover | null) => void): () => void;
  /** Gives the player a key pressed in the page's own controls; whether it used it. */
  key(e: KeyboardEvent): boolean;
  on<K extends keyof PlayerEvents>(type: K, f: (e: PlayerEvents[K]) => void): () => void;
  stats(): PlayerStats;
  /** Frees everything. Safe to call twice. */
  dispose(): void;
}
