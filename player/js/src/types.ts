// The player's public types. The copied shadcn parts are written against them, so a change here is a breaking one.

/** Nanoseconds from the recording's start. A number is exact for the first 104 days. */
export type Ns = number;
/** A foldable's screens; a device with one screen has `inner`. */
export type Display = "inner" | "outer";
export type View = "2d" | "3d";
/** What to show: `auto` is 3D where the browser draws it with a graphics card, and flat where it would do so in software. */
export type ViewSetting = View | "auto";
export type Track =
  | "input" | "device" | "app" | "marker" | "network" | "signposts" | "logs" | "perf" | "attachments" | "state"
  | `client:${string}`;

/** Degrees; `zoom` in stops. */
export interface Camera { yaw: number; pitch: number; zoom: number; panX: number; panY: number }
/** Sides to look at the device from. */
export type CameraView = "front" | "three_quarter" | "side" | "back" | "face";
/**
 * A place for the camera: degrees, `zoom` in stops, the pans in heights of the picture, the lens in millimeters. What it
 * leaves out stays. The `camera` that `camerachange` tells is one, too.
 */
export interface CameraPlace {
  view?: CameraView;
  yaw?: number;
  pitch?: number;
  zoom?: number;
  panX?: number;
  panY?: number;
  lensMm?: number;
  focus?: "screen" | "device";
  focusMm?: number;
  fNumber?: number;
  /** How long it takes to get there; 600 without it. */
  durationMs?: number;
}
/** A step of `scene_record`'s script: what it changes, and when. What it leaves out stays. */
export interface CameraStep {
  /** Milliseconds from the recording's start. Without it the step begins when the one before it ends. */
  at_ms?: number;
  /** It begins with the one before it. */
  with_previous?: boolean;
  /** How long the change takes; 1000 without it. */
  duration_ms?: number;
  ease?: "linear" | "in_out_cubic" | "out_cubic" | "in_cubic";
  /** A pause, for a step that changes nothing. */
  wait_ms?: number;
  /** Back to where the script began. */
  reset?: boolean;
  view?: CameraView;
  /** Degrees; `zoom` in stops; the pans in heights of the picture. */
  yaw?: number;
  pitch?: number;
  zoom?: number;
  pan_x?: number;
  pan_y?: number;
  one_to_one?: number;
  lens_mm?: number;
  focus?: "screen" | "device";
  focus_mm?: number;
  f_number?: number;
  flip?: boolean;
  /** Quarter turns. */
  spin?: number;
  /** Holds the hinge at an angle, whatever the recording has. */
  hinge?: number;
  studio?: { key?: number; fill?: number; rim?: number; key_yaw?: number; key_pitch?: number };
  /** The device that `flip`, `spin` and `hinge` are for, by its id or name. */
  device?: string;
  /** The player draws neither: `PlayerState.cameraScript.skipped` says so. */
  environment?: unknown;
  finish?: unknown;
}
/** `scene_record`'s script. Its time 0 is the recording's start. */
export interface CameraScript { name?: string; device?: string; steps: CameraStep[] }
/** `auto` follows the hinge, `free` is moved by hand, `script` is the script given last; a view or a place turns there and is `free` then. */
export type CameraMode = "auto" | "free" | "script" | CameraView | CameraPlace | { script: CameraScript };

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
  /**
   * The address of the recording's folder, an object that reads its files, or a bundle that a person picked or dropped.
   * In React an object, a `File` too, must stay the same one between renders: another one is another recording.
   */
  src: string | Blob | RecordingSource;
  /** `src` is the address of a bundle: the tar that `recording_export {format: "bundle"}` writes. */
  bundle?: boolean;
  /** For an address: the page's own `fetch`, with its sign-in. Without it no cookie goes to another origin. */
  fetch?: typeof fetch;
  /** Default `auto`. Where 3D can't be shown the picture is flat, and `viewchange` says why. */
  view?: ViewSetting;
  /** Default `auto`, and `script` with a `cameraScript`. */
  camera?: CameraMode;
  /** The script that the camera mode `script` plays, on the recording's clock. */
  cameraScript?: CameraScript;
  /** Default: the page's shadcn variables (`--background`, …), read again when they change. */
  theme?: Theme;
  /** Default false: sound begins with `play()`, as far as the browser lets it (`PlayerState.sound`). */
  muted?: boolean;
  /** 0 to 1. */
  volume?: number;
}

/** Why the picture is flat although 3D was asked for. `software`: only for `auto`, and `3d` would show it, slowly. */
export type FlatReason = "no-webgpu" | "software" | "device-lost" | "no-body" | "gpu-error";
/** `version`: a newer simee made the recording, or the page's wasm module is another version's than its JavaScript. */
export type ErrorCode = "fetch" | "missing" | "format" | "version" | "decode" | "limit" | "gpu";

export interface PlayerEvents {
  /** The flat picture and the rows are there. 3D begins to load only then: `viewchange` says when it shows. */
  ready: { durationNs: Ns; displays: Display[]; rows: number };
  /** At most once an animation frame. */
  timeupdate: { tNs: Ns; playing: boolean };
  /**
   * The row that was chosen, by a click, a key or `select()`, and again when it has another number in a recording that was
   * read again; null when it no longer is chosen, or is gone.
   */
  select: SelectedRow | null;
  viewchange: { view: View; reason?: FlatReason };
  /** The 3D view was drawn from another place than before: at most once an animation frame. */
  camerachange: { mode: "auto" | "free" | "script"; camera: Camera };
  error: { code: ErrorCode; message: string };
}

/** A lane of the timeline, or a list of rows it doesn't draw (`state`). `video` is there when the recording has one. */
export interface LaneInfo {
  name: Track | "video";
  label: string;
  /** `#rrggbb`, when the client that wrote the lane chose one. Null: the theme's. */
  color: string | null;
  /** Its rows; for `video` how many parts it has. */
  count: number;
  /** Where it is drawn, in CSS pixels from the timeline's top; null when it isn't. */
  place: { y: number; height: number } | null;
}

/** A stretch of the video in which one screen was recorded; `display` is null where the recording doesn't say which. */
export interface VideoPart { t0: Ns; t1: Ns; display: Display | null; width: number; height: number }

/**
 * A row that a client wrote (`record_track_append`), with what its `end` said, and the secrets in it masked. Its texts are
 * the client's: show them as text, through `visible`.
 */
export interface ClientRow {
  /** When it was written; `SelectedRow.tNs` is when it was. */
  t: Ns;
  /** `text`, `log`, `point`, `span`, `call`, or one of a newer simee. */
  kind: string;
  id?: string;
  /** The `id` of the span or call that it is in. */
  parent?: string;
  /** How long it took, which may go past the recording's end. */
  d?: Ns;
  /** It has no end yet, or never got one. */
  open?: boolean;
  title?: string;
  role?: string;
  level?: string;
  source?: string;
  body?: string;
  /** False: it failed. */
  ok?: boolean;
  args?: unknown;
  result?: unknown;
  error?: string;
  data?: unknown;
  /** When the client says it was, where `t` had to be another time. */
  at?: Ns;
  /** JSON pointers to the values that the client marked secret, which were never written. */
  redacted?: string[];
  [other: string]: unknown;
}

export interface SelectedRow {
  track: Track;
  row: number;
  /** Rows in its track. */
  count: number;
  tNs: Ns;
  endNs: Ns | null;
  summary: string;
  /** What the row says it is: a client's `text` or `call`, an event's type; null when it doesn't. */
  kind: string | null;
  /** The row as its file has it. It is the recorded app's text: show it as text, through `visible`. */
  json: Record<string, unknown>;
  /** The same row, when a client wrote it. */
  client: ClientRow | null;
}

/**
 * `none`: the recording has no sound. `blocked`: the browser plays none until the viewer clicks or presses a key in the page.
 * `unsupported`: this browser can't. `failed`: it is damaged or can't be fetched; playing again tries again. None of them
 * stops the picture. `ready` says nothing about being heard: that takes playing at 1x, and `muted` off.
 */
export interface SoundState { status: "none" | "ready" | "blocked" | "unsupported" | "failed"; message: string | null }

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
  /** What `setView` or the page asked for. */
  asked: ViewSetting;
  /** What shows: `2d` too while 3D is loading. A player that is out of sight gives its 3D back and keeps saying `3d`. */
  view: View;
  /** Why the picture is flat although 3D was asked for. `setView` tries again. */
  flat: { reason: FlatReason; message: string } | null;
  /** What moves the 3D camera. A drag makes it `free`. */
  camera: "auto" | "free" | "script";
  /** The side that was asked for, until something else moves the camera. */
  cameraView: CameraView | null;
  /** The place that was asked for, likewise. */
  cameraPlace: CameraPlace | null;
  /** The script that `camera` can be set to, and what of it isn't drawn (`step 3: …`), known once 3D shows. */
  cameraScript: { name: string | null; skipped: string[] } | null;
  displays: Display[];
  lanes: LaneInfo[];
  /** The height of the timeline's ruler and the room between two lanes, in CSS pixels. */
  ruler: number;
  laneGap: number;
  /** The video in the order of its time. A foldable's has a part for each time that it was opened or closed. */
  video: VideoPart[];
  /** What the lane `perf` draws, from its top, and the color of each: another theme has others. */
  metrics: { name: string; color: string }[];
  /** The part of the recording that the timeline shows. */
  span: { t0: Ns; t1: Ns; whole: boolean };
  range: { t0: Ns; t1: Ns; loop: boolean } | null;
  /** The chosen row. While the recording grows it may get an end or another number, or be gone. */
  selected: SelectedRow | null;
  sound: SoundState;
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
  /** Drawings of the 3D view, and what its textures and buffers take on the graphics card; 0 while it is flat or out of sight. */
  draws: number;
  gpuBytes: number;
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
  /** To the start of the frame after or before the one shown. Steps made one after another add up. */
  step(by: 1 | -1): Promise<void>;
  /** 0.25 to 4. */
  setRate(rate: number): void;
  /** Resolves once that view shows, or `state.flat` says why it doesn't; at once for a player that is out of sight. */
  setView(view: ViewSetting): Promise<void>;
  /**
   * For the 3D view. Its viewer turns the device with a drag or W, A, S and D, moves it with Shift, and zooms with a pinch,
   * Ctrl and the wheel, or + and - on the picture. 1 to 5 are `three_quarter`, `front`,
   * `face`, `side` and `back`, C follows the device again.
   * One that is wrong changes nothing, and the `error` event says what is wrong with it.
   */
  setCamera(mode: CameraMode): void;
  /** 0 to 1. */
  setVolume(volume: number): void;
  setMuted(muted: boolean): void;
  /** `null` goes back to the page's own variables. */
  setTheme(theme: Theme | null): void;
  /** Shows this part of the recording, and no more. */
  zoomTimeline(t0: Ns, t1: Ns): void;
  /** Over 1 shows less of the recording: about the playhead, or about the middle when that isn't on screen. */
  zoomBy(factor: number): void;
  /** The range that `L` plays over and over; null clears it. */
  selectRange(range: { t0: Ns; t1: Ns } | null): void;
  /** Plays the range over and over, as `L` does; without one the range becomes the whole recording. `state.range.loop` says it. */
  setLoop(loop: boolean): void;
  /** The lanes not to draw. */
  hideLanes(names: string[]): void;
  /** Chooses a row by its number, from 0 on; a number that no row has changes nothing. */
  select(row: { track: Track; row: number } | null): void;
  /** A track's last row at or before a time; null before its first, and for a track that the recording doesn't have. */
  rowAt(track: Track, tNs: Ns): number | null;
  getState(): PlayerState;
  /** Calls `f` after each change of `getState()`. */
  subscribe(f: () => void): () => void;
  /** Calls `f` in every frame in which the time or the device moved or rows were read, and once at once. */
  onTick(f: (t: Tick) => void): () => void;
  onHover(f: (h: Hover | null) => void): () => void;
  /** Gives the player a key pressed in the page's own controls; whether it used it. */
  key(e: KeyboardEvent): boolean;
  on<K extends keyof PlayerEvents>(type: K, f: (e: PlayerEvents[K]) => void): () => void;
  stats(): PlayerStats;
  /** Frees everything. Safe to call twice. */
  dispose(): void;
}
