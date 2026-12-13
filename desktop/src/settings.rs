//! The window's settings: a small versioned JSON file in the platform's app-support directory
//! (`~/Library/Application Support/simee/desktop.json` on macOS, `$XDG_CONFIG_HOME/simee/` on
//! Linux, `%APPDATA%\simee\` on Windows; `SIMEE_DESKTOP_SETTINGS` names another file).
//!
//! It holds the panes' widths and visibility, the device list's organization (collapsed groups,
//! hidden devices and tools, order, favorites), the last selected device, the window's frame,
//! each popped-out device window's frame ([`crate::popout`]), the sidebar's pane in the main window
//! and in each pop-out ([`crate::sidebar`]), the Tools pane's section order, collapsed and hidden
//! sections and pinned tools ([`crate::registry`]), the layout and the tabs layout's groups ([`crate::tabs`]), the rebound shortcuts ([`crate::shortcuts`]) and the screenshot folder. The Settings
//! window ([`crate::settings_window`], ⌘,) edits what is set once rather than used while working.
//! It is read once at start; changes are written a
//! moment after they stop ([`DEBOUNCE`]), and once more as the window closes. Every write goes
//! to a temporary file beside it that is then renamed over it, so a crash never leaves half a
//! file.
//!
//! A file that can't be read, isn't JSON of this shape, or comes from a newer version falls back
//! to the defaults with one warning. It is copied aside first (`desktop.json.<why>-<secs>.bak`)
//! and never deleted; when even the copy fails, nothing is written this session, so the file is
//! still there for the version that wrote it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sim_core::window_place::{Rect, Saved, State};

/// The settings format this build writes. A file with no `version` is version 0: hand-written,
/// or older than the field.
pub const VERSION: u32 = 1;

/// Seconds of quiet after the last change before it is written: a pane drag writes once.
pub const DEBOUNCE: f64 = 0.5;

/// The file's name in its directory.
pub const FILE: &str = "desktop.json";

/// One side pane: its width in points (0 is the default width) and whether it shows.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pane {
    pub width: f32,
    pub visible: bool,
}

impl Default for Pane {
    fn default() -> Self {
        Pane { width: 0.0, visible: true }
    }
}

/// Where the window was: its frame's top-left in desktop pixels (`WindowOptions::position`'s
/// space) and its content size in points. Since #288's follow-up it also says which display it
/// was on (that display's bounds and scale) and whether it was maximized or snapped, which a file
/// from before leaves out: those read as a plain frame on no known display.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowFrame {
    pub x: i32,
    pub y: i32,
    pub width: f32,
    pub height: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<Rect>,
    #[serde(default, skip_serializing_if = "is_normal")]
    pub state: State,
}

fn is_normal(state: &State) -> bool {
    *state == State::Normal
}

impl WindowFrame {
    /// A frame that knows nothing of its display or state.
    pub fn at(x: i32, y: i32, width: f32, height: f32) -> Self {
        WindowFrame { x, y, width, height, scale: None, display: None, state: State::Normal }
    }

    /// The frame as `sim_core::window_place` restores it.
    pub fn saved(&self) -> Saved {
        Saved { position: (self.x, self.y), size: (self.width, self.height), scale: self.scale, monitor: self.display, state: self.state }
    }

    pub fn from_saved(s: Saved) -> Self {
        WindowFrame {
            x: s.position.0,
            y: s.position.1,
            width: s.size.0,
            height: s.size.1,
            scale: s.scale,
            display: s.monitor,
            state: s.state,
        }
    }
}

/// Everything the window keeps between runs. Fields missing from a file take their defaults;
/// fields this build doesn't know are ignored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub version: u32,
    /// The device list on the left.
    pub sidebar: Pane,
    /// The platform panel on the right (iOS: debug tabs; Android: the guest log).
    pub inspector: Pane,
    /// Device-list groups shown collapsed, by group id (`booted`, `not-running`, `platform:ios`,
    /// `runtime:<runtime id>`; [`crate::list`]).
    pub collapsed_groups: Vec<String>,
    /// Devices left out of the list, by UDID or AVD name: they are under "Hidden".
    pub hidden_devices: Vec<String>,
    /// Platform and runtime groups ([`Settings::collapsed_groups`]'s ids) left out of the list
    /// with every device in them, those scanned later included.
    pub hidden_groups: Vec<String>,
    /// Whether the list's "Hidden" section shows its devices; it starts closed.
    pub hidden_open: bool,
    /// The device list's sort, by [`crate::list::SortKey::id`] (`recent`, `name`, `os`,
    /// `platform`); empty is the default, most recently focused. An id this build doesn't offer
    /// (a resource key saved while resource mode was on) sorts as the default and is kept.
    pub device_sort: String,
    /// When each device was last focused (selected), as a count that only grows: the larger,
    /// the more recent ([`crate::list::note_focus`]). By UDID or AVD name.
    pub device_focus: BTreeMap<String, u64>,
    /// Toolbar controls left out, by key (`rotate-button`).
    pub hidden_tools: Vec<String>,
    /// The device list's order, by UDID; devices not named follow in scan order.
    pub device_order: Vec<String>,
    /// Devices pinned to the top of the list.
    pub favorites: Vec<String>,
    pub last_device: Option<String>,
    /// The debug panel's section from before the sidebar's panes (#662): read once to choose
    /// [`Settings::pane`] ([`crate::sidebar::migrate`]) and left as it is, so an older build finds
    /// its own.
    pub last_tab: Option<String>,
    pub window: Option<WindowFrame>,
    /// Where each device's pop-out window was last ([`crate::popout`]), by UDID or AVD name:
    /// popping it out again, in this run or the next, opens it there.
    pub popouts: BTreeMap<String, WindowFrame>,
    /// Where ⌘S saves; the Desktop when unset.
    pub screenshot_dir: Option<PathBuf>,
    /// The console ports the window's Android boots pick from, `5700-5798` (#658); stock's
    /// 5554-5682 when unset. `SIMEE_EMU_PORTS` wins over it.
    pub emu_ports: Option<String>,
    /// Whether the window's Android boots start emu with `-gpu metal` (macOS, #1642): its frames
    /// then come as IOSurfaces the window shows zero-copy. Off (emu's default renderer, frames
    /// read back into pixels) unless set; an emulator running already keeps its renderer.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub android_gpu_metal: bool,
    /// Whether the device list is in resource mode ([`crate::resources`]); Resources is not a pane
    /// (#701), and migration leaves it as it was.
    pub resources: crate::resources::Prefs,
    /// The main window's sidebar pane (#662, [`crate::sidebar`]); none in a file from before the
    /// panes, which [`crate::sidebar::migrate`] chooses one for.
    #[serde(deserialize_with = "crate::sidebar::lenient_pane")]
    pub pane: Option<crate::sidebar::PaneId>,
    /// Each pop-out's sidebar, by the device's UDID or AVD name.
    pub popout_panes: BTreeMap<String, crate::sidebar::Popout>,
    /// The main window's stage split from #603's and #652's builds: read to choose
    /// [`Settings::pane`], never written.
    #[serde(rename = "split", skip_serializing)]
    pub legacy_split: crate::sidebar::LegacySplit,
    /// Each pop-out's split from those builds, the same way.
    #[serde(rename = "popout_splits", skip_serializing)]
    pub legacy_popout_splits: BTreeMap<String, crate::sidebar::LegacySplit>,
    /// The main window's framerate HUD (#667) is on ([`crate::hud`]).
    pub frame_rate: bool,
    /// Each pop-out's framerate HUD, by the device's UDID or AVD name (absent: off).
    pub popout_frame_rate: BTreeMap<String, bool>,
    /// Devices that keep their last 60 s in a ring while booted ([`crate::record`], #1053), by
    /// UDID or AVD name. Absent: off.
    pub keep_ring: BTreeMap<String, bool>,
    /// The main window's Logs pane: wrap, the find options and the highlight rules (#1468).
    pub logs: crate::logs::LogPrefs,
    /// Each pop-out's, by the device's UDID or AVD name.
    pub popout_logs: BTreeMap<String, crate::logs::LogPrefs>,
    /// The Tools pane's organization, the same on iOS and Android (#279): the order of its
    /// sections, which are collapsed or hidden, and the pinned tools ([`crate::registry::Prefs`]).
    pub tool_layout: crate::registry::Prefs,
    /// Each window's stage split into panes (#1457, [`crate::split_view`]), by window ([`crate::windows`]:
    /// `main`, and each pop-out's `popout-1`, `popout-2`, … #1459). Absent for the main window: one
    /// pane, the stage as it always was.
    pub stage_splits: BTreeMap<String, crate::split::Tree>,
    /// The pop-out windows open when the app last quit (#1459), by window key, with where each was:
    /// they reopen at launch with their trees from [`Settings::stage_splits`]. A pop-out its user
    /// closes leaves this and its tree.
    pub popout_windows: BTreeMap<String, Option<WindowFrame>>,
    /// The budget the Performance pane holds the device to (#670, [`crate::perf_pane`]): a `.toml`
    /// or `.json` file in `perf_check`'s budget format. Unset: [`crate::perf_pane::DEFAULT_BUDGET`].
    pub perf_budget: Option<PathBuf>,
    /// The window's layout (#1352, [`crate::layouts::Layout::saved`]): `tabs`, else the rail.
    /// Chosen in the View menu and the Settings window ([`crate::settings_window`], #1370);
    /// `SIMEE_LAYOUT` wins over it for a run.
    pub layout: String,
    /// The tabs layout's own groups (a farm, a project, a test run) and their devices, by UDID
    /// or AVD name ([`sim_core::device_groups`], [`crate::tabs`]).
    pub device_groups: Vec<sim_core::device_groups::Group>,
    /// The tabs layout's Booted filter: each tab shows only its devices that are up.
    pub tabs_booted: bool,
    /// The tabs layout's open tab, by id (`group:1`, `runtime:<runtime id>`).
    pub open_tab: Option<String>,
    /// The Settings window's page as it was last left, by [`crate::settings_window::Page::id`]:
    /// it opens there again. Empty is the first page.
    pub settings_page: String,
    /// The shortcuts the user rebound ([`crate::shortcuts`]): an action's id to its chord in
    /// Rune's spelling ("record": "mod+alt+shift+r"). Empty: every default.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub keymap: BTreeMap<String, String>,
    /// The Health page opened itself once as the first-run checklist, because the host check found
    /// a warning or a failure ([`crate::health::first_run`], #2382): never again by itself.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub health_first_run_done: bool,
    /// The DevTools host's dock side, size and selected panel ([`crate::devtools`], #3862). Kept
    /// whether or not this build has the host, so a debug build's choices survive a release run.
    #[serde(skip_serializing_if = "DevtoolsPrefs::is_default")]
    pub devtools: DevtoolsPrefs,
}

/// Where the DevTools host docks, how big it is and which panel shows. A size of 0 is the
/// default for the dock side; an empty panel is the first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DevtoolsPrefs {
    pub dock: sim_core::devtools::Dock,
    pub size: f32,
    pub panel: String,
}

impl DevtoolsPrefs {
    fn is_default(&self) -> bool {
        *self == DevtoolsPrefs::default()
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            version: VERSION,
            sidebar: Pane::default(),
            inspector: Pane::default(),
            collapsed_groups: Vec::new(),
            hidden_devices: Vec::new(),
            hidden_groups: Vec::new(),
            hidden_open: false,
            device_sort: String::new(),
            device_focus: BTreeMap::new(),
            hidden_tools: Vec::new(),
            device_order: Vec::new(),
            favorites: Vec::new(),
            last_device: None,
            last_tab: None,
            window: None,
            popouts: BTreeMap::new(),
            screenshot_dir: None,
            emu_ports: None,
            android_gpu_metal: false,
            resources: crate::resources::Prefs::default(),
            pane: None,
            popout_panes: BTreeMap::new(),
            legacy_split: crate::sidebar::LegacySplit::default(),
            legacy_popout_splits: BTreeMap::new(),
            frame_rate: false,
            popout_frame_rate: BTreeMap::new(),
            keep_ring: BTreeMap::new(),
            logs: crate::logs::LogPrefs::default(),
            popout_logs: BTreeMap::new(),
            tool_layout: crate::registry::Prefs::default(),
            stage_splits: BTreeMap::new(),
            popout_windows: BTreeMap::new(),
            perf_budget: None,
            layout: String::new(),
            device_groups: Vec::new(),
            tabs_booted: false,
            open_tab: None,
            settings_page: String::new(),
            keymap: BTreeMap::new(),
            health_first_run_done: false,
            devtools: DevtoolsPrefs::default(),
        }
    }
}

impl Settings {
    /// Makes the `emu_ports` setting the process's console-port range (`sim_android::set_ports_override`).
    /// A setting that isn't a range is reported and ignored, so boots keep the default range.
    pub fn apply_emu_ports(&self) -> Result<(), String> {
        let Some(text) = &self.emu_ports else { return Ok(()) };
        let range = sim_android::parse_ports(text).map_err(|e| format!("the emu_ports setting is ignored: {e}"))?;
        sim_android::set_ports_override(range);
        Ok(())
    }

    /// Forgets the pop-out frames and sidebars, and the group memberships, of devices `exists`
    /// says are gone.
    pub fn prune_popouts(&mut self, exists: impl Fn(&str) -> bool) {
        sim_core::device_groups::prune(&mut self.device_groups, &exists);
        self.popouts.retain(|u, _| exists(u));
        self.popout_panes.retain(|u, _| exists(u));
        self.popout_frame_rate.retain(|u, _| exists(u));
        self.keep_ring.retain(|u, _| exists(u));
        self.popout_logs.retain(|u, _| exists(u));
    }
}

/// Why a file fell back to the defaults.
#[derive(Clone, Debug, PartialEq)]
pub enum Fallback {
    /// It exists but couldn't be read.
    Unreadable(String),
    /// Not JSON, or not this shape.
    Corrupt(String),
    /// Written by a newer build.
    Future(u32),
}

impl Fallback {
    fn tag(&self) -> &'static str {
        match self {
            Fallback::Unreadable(_) => "unreadable",
            Fallback::Corrupt(_) => "corrupt",
            Fallback::Future(_) => "future",
        }
    }

    fn describe(&self) -> String {
        match self {
            Fallback::Unreadable(e) => format!("can't be read ({e})"),
            Fallback::Corrupt(e) => format!("isn't valid ({e})"),
            Fallback::Future(v) => format!("is version {v}, newer than this build's {VERSION}"),
        }
    }
}

/// Parses a settings file's text: migrates an older version, refuses a newer one.
pub fn parse(text: &str) -> Result<Settings, Fallback> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| Fallback::Corrupt(e.to_string()))?;
    if !value.is_object() {
        return Err(Fallback::Corrupt("not a JSON object".into()));
    }
    let version = match value.get("version") {
        None => 0,
        Some(v) => v.as_u64().and_then(|v| u32::try_from(v).ok()).ok_or_else(|| Fallback::Corrupt(format!("version {v}")))?,
    };
    if version > VERSION {
        return Err(Fallback::Future(version));
    }
    migrate(value, version)
}

/// Brings a version-`from` file up to [`VERSION`]. Version 0 has the same fields as 1 (it is a
/// file with no `version`); a later format change adds its step here.
fn migrate(value: serde_json::Value, from: u32) -> Result<Settings, Fallback> {
    let mut settings: Settings = match from {
        0 | 1 => serde_json::from_value(value).map_err(|e| Fallback::Corrupt(e.to_string()))?,
        _ => unreachable!("newer versions are refused before migrating"),
    };
    settings.version = VERSION;
    Ok(settings)
}

/// The settings file for this platform, from the environment `var` reads:
/// `SIMEE_DESKTOP_SETTINGS`, else `$SIMEE_STATE_DIR/desktop.json` (a run with its own state
/// directory keeps its settings in it, #2109), else the app-support (macOS), roaming app-data (Windows) or XDG
/// config (elsewhere) directory's `simee/desktop.json`. `None` without a home directory.
pub fn default_path(os: &str, var: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let var = |k: &str| var(k).filter(|v| !v.is_empty());
    if let Some(p) = var("SIMEE_DESKTOP_SETTINGS") {
        return Some(PathBuf::from(p));
    }
    if let Some(dir) = var("SIMEE_STATE_DIR") {
        return Some(PathBuf::from(dir).join(FILE));
    }
    let dir = match os {
        "macos" => PathBuf::from(var("HOME")?).join("Library/Application Support"),
        "windows" => PathBuf::from(var("APPDATA")?),
        _ => var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| var("HOME").map(|h| PathBuf::from(h).join(".config")))?,
    };
    Some(dir.join("simee").join(FILE))
}

/// A free name beside `path` for a copy of it: `desktop.json.<tag>-<secs>.bak`, then `-2`, `-3`….
fn backup_path(path: &Path, tag: &str) -> PathBuf {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let name = path.file_name().map_or_else(|| FILE.into(), |n| n.to_string_lossy().into_owned());
    let at = |n: u32| {
        let suffix = if n == 1 { String::new() } else { format!("-{n}") };
        path.with_file_name(format!("{name}.{tag}-{secs}{suffix}.bak"))
    };
    (1..).map(at).find(|p| !p.exists()).expect("a free name")
}

/// Writes `settings` to `path` atomically: a temporary file in the same directory, flushed, then
/// renamed over `path`. Creates the directory.
pub fn write(path: &Path, settings: &Settings) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().map_or_else(|| FILE.into(), |n| n.to_string_lossy().into_owned());
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    let json = serde_json::to_string_pretty(settings).map_err(std::io::Error::other)?;
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        // Only our own temporary file; the settings file is untouched.
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// The settings in use, and where and when they're written.
#[derive(Debug)]
pub struct Store {
    /// The file; `None` never touches the disk (headless scenes, tests, a file kept for a newer
    /// build that couldn't be copied aside).
    path: Option<PathBuf>,
    /// What the window uses now; change it freely, [`Store::tick`] writes it.
    pub current: Settings,
    /// What the file holds.
    saved: Settings,
    /// `current` as the last tick saw it, to tell a new change from one still waiting.
    seen: Settings,
    /// When the waiting change is written.
    due: Option<f64>,
    /// One line for the status bar: a fallback at load, a failed write.
    warning: Option<String>,
}

impl Default for Store {
    fn default() -> Self {
        Store::memory(Settings::default())
    }
}

impl Store {
    /// Settings that are never read from or written to disk.
    pub fn memory(settings: Settings) -> Store {
        Store { path: None, saved: settings.clone(), seen: settings.clone(), current: settings, due: None, warning: None }
    }

    /// The platform's settings file ([`default_path`]).
    pub fn open_default() -> Store {
        match default_path(std::env::consts::OS, |k| std::env::var(k).ok()) {
            Some(path) => Store::open(path),
            None => Store { warning: Some("settings: no home directory; using defaults and not saving".into()), ..Store::default() },
        }
    }

    /// Reads `path`. A missing file is the defaults; one that fails ([`Fallback`]) is copied aside
    /// and the defaults are used with a warning; when the copy fails too, nothing is written.
    pub fn open(path: PathBuf) -> Store {
        let read = match std::fs::read_to_string(&path) {
            Ok(text) => parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(Fallback::Unreadable(e.to_string())),
        };
        let fallback = match read {
            Ok(settings) => {
                let mut store = Store::memory(settings);
                store.path = Some(path);
                return store;
            }
            Err(f) => f,
        };
        let mut store = Store::default();
        let backup = backup_path(&path, fallback.tag());
        let what = format!("settings {} {}", path.display(), fallback.describe());
        store.warning = Some(match std::fs::copy(&path, &backup) {
            Ok(_) => {
                store.path = Some(path);
                format!("{what}: using defaults; the old file is at {}", backup.display())
            }
            Err(e) => format!("{what}: using defaults and not saving this session (can't copy it aside: {e})"),
        });
        store
    }

    /// The file changes are written to, if any.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Whether changes reach a file.
    pub fn persistent(&self) -> bool {
        self.path.is_some()
    }

    /// The warning waiting for the status bar, once.
    pub fn take_warning(&mut self) -> Option<String> {
        self.warning.take()
    }

    /// Call every poll at time `now` (seconds): a change starts (or restarts) the [`DEBOUNCE`]
    /// wait, and a wait that has run out writes. Returns the seconds until the next write is
    /// due, for the window's wake.
    pub fn tick(&mut self, now: f64) -> Option<f64> {
        if self.path.is_none() {
            // Nothing to write: no wake for it.
            if self.current != self.saved {
                self.saved = self.current.clone();
                self.seen = self.current.clone();
            }
            return None;
        }
        if self.current != self.seen {
            self.seen = self.current.clone();
            self.due = (self.current != self.saved).then_some(now + DEBOUNCE);
        }
        let due = self.due?;
        if now >= due {
            self.flush();
            return None;
        }
        Some(due - now)
    }

    /// Writes a waiting change now (the window is closing). A failed write warns once and isn't
    /// retried until the next change.
    pub fn flush(&mut self) {
        self.due = None;
        if self.current == self.saved {
            return;
        }
        self.saved = self.current.clone();
        self.seen = self.current.clone();
        let Some(path) = &self.path else { return };
        if let Err(e) = write(path, &self.current) {
            self.warning = Some(format!("settings: can't save {}: {e}", path.display()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A fresh directory under the system temp dir, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!("simee-settings-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("simee").join(FILE)
        }

        fn entries(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.0.join("simee"))
                .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
                .unwrap_or_default();
            names.sort();
            names
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sample() -> Settings {
        Settings {
            sidebar: Pane { width: 300.0, visible: false },
            inspector: Pane { width: 420.0, visible: true },
            collapsed_groups: vec!["android".into()],
            hidden_devices: vec!["ABC".into()],
            hidden_tools: vec!["rotate-button".into()],
            device_order: vec!["B".into(), "A".into()],
            favorites: vec!["A".into()],
            last_device: Some("A".into()),
            last_tab: Some("network".into()),
            window: Some(WindowFrame::at(-1200, 40, 1300.0, 900.0)),
            popouts: BTreeMap::from([("A".into(), WindowFrame::at(1600, 80, 430.0, 900.0))]),
            screenshot_dir: Some(PathBuf::from("/tmp/shots")),
            emu_ports: Some("5700-5798".into()),
            pane: Some(crate::sidebar::PaneId::Network),
            popout_panes: BTreeMap::from([("A".into(), crate::sidebar::Popout { open: true, pane: crate::sidebar::PaneId::Logs })]),
            frame_rate: true,
            popout_frame_rate: BTreeMap::from([("A".into(), true), ("B".into(), false)]),
            tool_layout: crate::registry::Prefs {
                order: vec!["audio".into(), "state".into()],
                collapsed: vec!["files".into()],
                hidden: vec!["location".into()],
                favorites: vec!["screenshot".into(), "location:tokyo".into()],
                timeline_hidden: vec!["perf".into()],
            },
            ..Settings::default()
        }
    }

    /// #1642: the Metal renderer for the window's Android boots is kept when set, and off in a
    /// file from before it (which holds no key, as a default file doesn't).
    #[test]
    fn the_android_metal_renderer_is_kept_and_off_in_an_older_file() {
        let dir = TempDir::new();
        write(&dir.file(), &Settings::default()).unwrap();
        assert!(!std::fs::read_to_string(dir.file()).unwrap().contains("android_gpu_metal"), "off: no key");
        write(&dir.file(), &Settings { android_gpu_metal: true, ..sample() }).unwrap();
        assert!(Store::open(dir.file()).current.android_gpu_metal);
        std::fs::write(dir.file(), r#"{"version": 1, "last_device": "A"}"#).unwrap();
        assert!(!Store::open(dir.file()).current.android_gpu_metal);
    }

    #[test]
    fn the_framerate_hud_is_kept_per_window_and_off_in_an_older_file() {
        let dir = TempDir::new();
        write(&dir.file(), &sample()).unwrap();
        let store = Store::open(dir.file());
        assert!(store.current.frame_rate);
        assert_eq!(store.current.popout_frame_rate.get("A"), Some(&true));
        assert_eq!(store.current.popout_frame_rate.get("B"), Some(&false));
        // A file from before the HUD has it off everywhere.
        std::fs::write(dir.file(), r#"{"version": 1, "last_device": "A"}"#).unwrap();
        let old = Store::open(dir.file()).current;
        assert!(!old.frame_rate && old.popout_frame_rate.is_empty());
        // A gone device's pop-out setting goes with its frame.
        let mut s = sample();
        s.prune_popouts(|u| u == "B");
        assert_eq!(s.popout_frame_rate.keys().collect::<Vec<_>>(), ["B"]);
    }

    /// #2382: the Health page's first run is remembered across launches; a file from before it,
    /// and one that never showed it, hold no key, so the first run is still to come.
    #[test]
    fn the_health_first_run_is_kept_and_absent_until_it_happened() {
        let dir = TempDir::new();
        write(&dir.file(), &Settings::default()).unwrap();
        assert!(!std::fs::read_to_string(dir.file()).unwrap().contains("health_first_run_done"));
        assert!(!Store::open(dir.file()).current.health_first_run_done);
        write(&dir.file(), &Settings { health_first_run_done: true, ..Settings::default() }).unwrap();
        assert!(Store::open(dir.file()).current.health_first_run_done);
        std::fs::write(dir.file(), r#"{"version": 1, "last_device": "A"}"#).unwrap();
        assert!(!Store::open(dir.file()).current.health_first_run_done);
    }

    /// #1352: the layout, the groups, the filter and the open tab are kept; a file from before
    /// them has the rail and no groups; a gone device leaves its group, and the group stays.
    #[test]
    fn the_tabs_layout_and_its_groups_are_kept() {
        let dir = TempDir::new();
        let s = Settings {
            layout: "tabs".into(),
            device_groups: vec![sim_core::device_groups::Group {
                id: "group:1".into(),
                name: "Farm".into(),
                devices: vec!["A".into(), "B".into()],
            }],
            tabs_booted: true,
            open_tab: Some("group:1".into()),
            ..sample()
        };
        write(&dir.file(), &s).unwrap();
        assert_eq!(Store::open(dir.file()).current, s);
        let old = parse(r#"{"version": 1, "last_device": "A"}"#).unwrap();
        assert!(old.layout.is_empty() && old.device_groups.is_empty() && !old.tabs_booted && old.open_tab.is_none());
        let mut gone = s.clone();
        gone.prune_popouts(|u| u == "B");
        assert_eq!(gone.device_groups[0].devices, ["B"]);
        gone.prune_popouts(|_| false);
        assert_eq!(gone.device_groups.len(), 1);
    }

    #[test]
    fn the_emu_ports_setting_is_a_range_or_is_refused_with_a_message() {
        let with = |t: &str| Settings { emu_ports: Some(t.into()), ..Settings::default() };
        assert_eq!(Settings::default().apply_emu_ports(), Ok(()), "unset is the default range");
        for bad in ["5701-5798", "lane", "5798-5700"] {
            let e = with(bad).apply_emu_ports().expect_err(bad);
            assert!(e.starts_with("the emu_ports setting is ignored") && e.contains("5700-5798"), "{bad}: {e}");
        }
    }

    #[test]
    fn settings_round_trip_through_the_file() {
        let dir = TempDir::new();
        write(&dir.file(), &sample()).unwrap();
        let store = Store::open(dir.file());
        assert_eq!(store.current, sample());
        assert!(store.persistent());
        assert_eq!(dir.entries(), [FILE], "no temporary file is left behind");
        let text = std::fs::read_to_string(dir.file()).unwrap();
        assert!(text.contains("\"version\": 1"), "{text}");
    }

    #[test]
    fn a_missing_file_is_the_defaults_without_a_warning() {
        let dir = TempDir::new();
        let mut store = Store::open(dir.file());
        assert_eq!(store.current, Settings::default());
        assert!(store.persistent());
        assert_eq!(store.take_warning(), None);
    }

    #[test]
    fn a_corrupt_file_falls_back_once_and_is_copied_aside() {
        let dir = TempDir::new();
        std::fs::create_dir_all(dir.file().parent().unwrap()).unwrap();
        std::fs::write(dir.file(), "{\"sidebar\": {\"width\": 3").unwrap();
        let mut store = Store::open(dir.file());
        assert_eq!(store.current, Settings::default());
        let warning = store.take_warning().expect("a warning");
        assert!(warning.contains("isn't valid") && warning.contains(".bak"), "{warning}");
        assert_eq!(store.take_warning(), None, "warned once");
        let names = dir.entries();
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(names[1].starts_with("desktop.json.corrupt-") && names[1].ends_with(".bak"), "{names:?}");
        let backup = dir.0.join("simee").join(&names[1]);
        assert_eq!(std::fs::read_to_string(backup).unwrap(), "{\"sidebar\": {\"width\": 3", "the copy is the file as it was");
        // The next save replaces it; the copy stays.
        store.current.sidebar.visible = false;
        store.flush();
        assert!(!Store::open(dir.file()).current.sidebar.visible);
        assert_eq!(dir.entries().len(), 2);
    }

    #[test]
    fn wrong_shapes_are_corrupt() {
        for text in ["[]", "null", "{\"version\": \"one\"}", "{\"favorites\": 5}", "{\"version\": -1}", ""] {
            assert!(matches!(parse(text), Err(Fallback::Corrupt(_))), "{text:?}: {:?}", parse(text));
        }
    }

    #[test]
    fn an_old_file_migrates_and_keeps_what_it_had() {
        // Version 0: no version field, and only some of the fields.
        let old = parse("{\"sidebar\": {\"width\": 280}, \"favorites\": [\"X\"], \"someday\": true}").unwrap();
        assert_eq!(old.version, VERSION);
        assert_eq!(old.sidebar, Pane { width: 280.0, visible: true });
        assert_eq!(old.favorites, ["X"]);
        assert_eq!(old.inspector, Pane::default());
        assert_eq!(parse("{}").unwrap(), Settings::default());
    }

    /// A frame keeps the display it was on and its maximized or snapped state through a save, and
    /// a plain one writes neither.
    #[test]
    fn a_frame_keeps_its_display_and_state() {
        use sim_core::window_place::Zone;
        let mut f = WindowFrame::at(10, 20, 430.0, 900.0);
        assert!(!serde_json::to_string(&f).unwrap().contains("display"), "a plain frame stays as #288 wrote it");
        f.scale = Some(2.0);
        f.display = Some(Rect { x: 3024, y: 0, width: 3840, height: 2160 });
        f.state = State::Snapped { zone: Zone { x: 0.5, y: 0.0, width: 0.5, height: 1.0 } };
        let back: WindowFrame = serde_json::from_str(&serde_json::to_string(&f).unwrap()).unwrap();
        assert_eq!(back, f);
        assert_eq!(WindowFrame::from_saved(f.saved()), f);
    }

    /// Pop-out frames are kept by device: a file written before them (#280's) has none, and one
    /// that names them keeps every device's through a save.
    #[test]
    fn pop_out_frames_are_kept_by_device() {
        let before = parse("{\"version\": 1, \"window\": {\"x\": 1, \"y\": 2, \"width\": 1240, \"height\": 870}}").unwrap();
        assert!(before.popouts.is_empty());
        let text = "{\"version\": 1, \"popouts\": {\"A1\": {\"x\": 10, \"y\": 20, \"width\": 430, \"height\": 900}, \
                    \"pixel_9\": {\"x\": -800, \"y\": 0, \"width\": 400, \"height\": 860}}}";
        let s = parse(text).unwrap();
        assert_eq!(s.popouts.len(), 2);
        assert_eq!(s.popouts["pixel_9"], WindowFrame::at(-800, 0, 400.0, 860.0));
        let dir = TempDir::new();
        write(&dir.file(), &s).unwrap();
        assert_eq!(Store::open(dir.file()).current.popouts, s.popouts);
    }

    #[test]
    fn a_newer_file_is_kept_for_its_build() {
        let dir = TempDir::new();
        std::fs::create_dir_all(dir.file().parent().unwrap()).unwrap();
        let newer = "{\"version\": 7, \"sidebar\": {\"width\": 250}}";
        std::fs::write(dir.file(), newer).unwrap();
        let mut store = Store::open(dir.file());
        assert_eq!(store.current, Settings::default());
        let warning = store.take_warning().unwrap();
        assert!(warning.contains("version 7"), "{warning}");
        let names = dir.entries();
        assert!(names.iter().any(|n| n.starts_with("desktop.json.future-")), "{names:?}");
        assert_eq!(parse(newer), Err(Fallback::Future(7)));
    }

    #[test]
    fn an_unreadable_file_is_never_overwritten() {
        let dir = TempDir::new();
        // A directory where the file should be: it can't be read, nor copied aside.
        std::fs::create_dir_all(dir.file()).unwrap();
        let mut store = Store::open(dir.file());
        assert!(!store.persistent(), "nothing is written this session");
        let warning = store.take_warning().unwrap();
        assert!(warning.contains("can't be read") && warning.contains("not saving"), "{warning}");
        store.current.sidebar.visible = false;
        assert_eq!(store.tick(0.0), None, "no write to wake for");
        store.flush();
        assert!(dir.file().is_dir(), "left as it was");
    }

    #[test]
    fn changes_are_written_once_they_stop() {
        let dir = TempDir::new();
        let mut store = Store::open(dir.file());
        assert_eq!(store.tick(0.0), None, "nothing changed: no wake");
        store.current.sidebar.width = 250.0;
        assert_eq!(store.tick(1.0), Some(DEBOUNCE));
        // A drag keeps changing it: each change restarts the wait.
        store.current.sidebar.width = 260.0;
        assert_eq!(store.tick(1.3), Some(DEBOUNCE));
        assert!(store.tick(1.6).is_some_and(|d| (d - 0.2).abs() < 1e-9));
        assert!(!dir.file().exists(), "not written while it's still changing");
        assert_eq!(store.tick(1.8), None);
        assert_eq!(Store::open(dir.file()).current.sidebar.width, 260.0, "written once it stopped");
        // A change undone before its write is nothing to write.
        store.current.sidebar.width = 270.0;
        store.tick(2.0);
        store.current.sidebar.width = 260.0;
        assert_eq!(store.tick(2.1), None);
        // Closing writes what's waiting at once.
        store.current.favorites.push("A".into());
        assert!(store.tick(3.0).is_some());
        store.flush();
        assert_eq!(Store::open(dir.file()).current.favorites, ["A"]);
        assert_eq!(store.tick(3.1), None);
    }

    #[test]
    fn memory_settings_never_touch_the_disk() {
        let mut store = Store::default();
        store.current.sidebar.visible = false;
        store.tick(0.0);
        store.tick(1.0);
        store.flush();
        assert!(!store.persistent());
        assert_eq!(store.take_warning(), None);
    }

    #[test]
    fn a_state_dir_holds_the_settings_file_and_the_default_path_is_unchanged_without_one() {
        fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
            move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| (*v).to_owned())
        }
        let home = &[("HOME", "/Users/me")];
        let default = default_path("macos", env(home));
        assert_eq!(default, Some(PathBuf::from("/Users/me/Library/Application Support/simee/desktop.json")));
        let with = [("HOME", "/Users/me"), ("SIMEE_STATE_DIR", "/run/state")];
        assert_eq!(default_path("macos", env(&with)), Some(PathBuf::from("/run/state/desktop.json")));
        let empty = [("HOME", "/Users/me"), ("SIMEE_STATE_DIR", "")];
        assert_eq!(default_path("macos", env(&empty)), default, "an empty one is unset");
        let both = [("SIMEE_STATE_DIR", "/run/state"), ("SIMEE_DESKTOP_SETTINGS", "/x.json")];
        assert_eq!(default_path("macos", env(&both)), Some(PathBuf::from("/x.json")), "the settings override wins");
    }

    #[test]
    fn the_file_lives_in_the_platforms_settings_directory() {
        let env =
            |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        let home: &'static [(&str, &str)] = &[("HOME", "/Users/me")];
        assert_eq!(
            default_path("macos", env(home)),
            Some(PathBuf::from("/Users/me").join("Library/Application Support").join("simee").join(FILE))
        );
        assert_eq!(default_path("linux", env(home)), Some(PathBuf::from("/Users/me").join(".config").join("simee").join(FILE)));
        // `/cfg` is absolute only on unix (Windows wants a drive), so the XDG cases run there.
        #[cfg(unix)]
        assert_eq!(
            default_path("linux", env(&[("HOME", "/h"), ("XDG_CONFIG_HOME", "/cfg")])),
            Some(PathBuf::from("/cfg/simee/desktop.json"))
        );
        // A relative XDG directory is ignored, as the spec says.
        assert_eq!(
            default_path("linux", env(&[("HOME", "/h"), ("XDG_CONFIG_HOME", "cfg")])),
            Some(PathBuf::from("/h").join(".config").join("simee").join(FILE))
        );
        assert_eq!(default_path("windows", env(&[("APPDATA", "C:\\A")])), Some(PathBuf::from("C:\\A").join("simee").join(FILE)));
        assert_eq!(default_path("macos", env(&[("SIMEE_DESKTOP_SETTINGS", "/x.json"), ("HOME", "/h")])), Some(PathBuf::from("/x.json")));
        assert_eq!(default_path("macos", env(&[])), None);
    }
}
