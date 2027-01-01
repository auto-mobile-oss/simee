//! Tools: one per method in `sim-api`'s table, generated from it, plus the one that opens the
//! device view. A method added to the table is a tool the next build: its description, input and
//! output schemas, annotations and toolset all come from `sim-api` (`METHODS`, `input_schema`,
//! `output_schema`, `catalog`), the same text `help` and docs/api.md show.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_api::catalog::{self, Effect, Group};
use sim_api::{METHODS, input_schema, output_schema as api_output, platforms};

use crate::app;
use crate::backend::Backend;
use crate::rpc::{Ctx, Era, RpcError};

/// The tool that opens the device view (not an API method: the view's data comes from `screen`).
pub const VIEW_TOOL: &str = "device_view";

/// The tool that turns others on and off for the client that calls it (`selection.rs`): no
/// API method, and served whatever the toolsets, unless [`DISABLED_TOOLS_ENV`] removes it.
pub const SET_TOOL: &str = "set_tool_enabled";

/// Methods that can run for many seconds: a client that declares the Tasks extension gets a task
/// handle for these, and everything else a progress heartbeat while the call blocks. A method not
/// listed runs inline. (`provision` and `record` aren't API methods, so they aren't tools.)
pub const LONG_RUNNING: &[&str] = &[
    // An Instruments record is read through up to three `xctrace export`s, each allowed 120 s (#4120).
    "perf_record_query",
    "perf_record_compare",
    // Draws every frame of a clip in software and encodes them (#3605).
    "demo_render",
    // Starts host ART processes (or Gradle) over a module's tests, each allowed up to `timeout_s` (900 by default), and installs the pinned runtime on the first call (#4486).
    "host_app",
    "host_test",
    // A device test suite, class by class (#5475).
    "android_test",
    // Runs a project's own build, up to `timeout_s` (1200 by default) (#4784).
    "build_app",
    // Waits up to 15 s for the DHU's handshake, and again after one server restart (#3353).
    "car_start",
    // Creates and boots a pool's devices, erases or deletes others (#2466).
    "pool_run",
    "pool_drain",
    // Boots a device when none matching is running (#3434).
    "session_open",
    // Resets the device, and on iOS waits up to 25 s for a crash report when the session captures them (#4283).
    "session_close",
    // Installs Android Auto's splits (a large app): copying and optimizing take seconds (#3354).
    "car_prepare",
    // `await_event` waits up to 300 s for a prototype's tap or input (#3330).
    "prototype",
    // Waits up to 60 s for a crash after its cursor (#2469).
    "failures_watch",
    // Waits up to 60 s for the reports of processes that crashed, with `wait_ms` (#4283).
    "crash_reports",
    // Waits up to 60 s for a sample after its cursor (#2469).
    "perf_watch",
    // Waits up to 60 s for a notification after its cursor (#5630).
    "notifications_watch",
    // Waits up to 60 s for a log line after its cursor (#3574).
    "logs_watch",
    // Waits up to 60 s for something to happen to a session (#5461).
    "session_watch",
    // `wait` holds until the device has been quiet, up to `timeout_s` (600 at most) (#6419).
    "device_lease",
    // Reads the simulator's log, for up to 30 s (#6422).
    "device_diagnose",
    // Decodes and compares the frames of two recordings (#6418).
    "recording_motion",
    // Launches the app, then waits up to 20 s for the prototype agent to listen and 5 s for its hello (#2528).
    "prototype_launch",
    // Android presses a key every 5 ms after a console round trip: up to ~25 s at the 5,000-character cap (#1420).
    "type",
    // Dumps the app's native heap and reads it back: seconds, up to timeout_s.
    "mem_alloc_sites",
    // Samples for `seconds` (up to 600), then reads kallsyms over adb and symbolizes (#186).
    "profile_vm",
    // Each tap takes about 0.4 s (a still screen, the touch, its frame, the lift): 20 samples are ~8 s, 500 minutes (#2521).
    "touch_latency",
    // A cold `observe` starts the UI reader (up to ~35 s) and `db_query` reads run `sqlite3` in the guest (#2563).
    "gym_check",
    // Runs a whole plan: every step is a device call, with retries and waits (#3339).
    "plan_run",
    // Runs every plan in a folder, one after another (#4118).
    "plan_suite",
    // Waits for the app's answer, up to its `timeout_ms` (30 s at most) (#3338).
    "sdk_request",
    // Reads or writes every user app's binary and data (#2511).
    "device_snapshot",
    "boot",
    "boot_many",
    // `memory_pressure` waits up to 120 s for the holder to fill its memory (#2514).
    "fault",
    "manufacturer_profile",
    // The first call fetches the model (151 MB for tiny.en); then about a second of CPU per few seconds of audio, up
    // to 600 s of it (#2952).
    "audio_transcribe",
    // espeak-ng may run up to 60 s on a long text (#2950).
    "audio_synthesize",
    // Listens until the device starts or stops making sound: up to timeout_ms (10 s by default, at most 600 s) (#2951).
    "audio_wait",
    // iOS: a cold first call starts observe's helper (seconds, up to observe's ~35 s cold budget) (#2447).
    "foreground",
    // iOS: by default these read through observe's helper too, so a cold first call starts it (#2746).
    "a11y_tree",
    "a11y_element",
    "a11y_audit",
    // Wakes, dismisses and waits for the keyguard to clear: about 1 to 5 s, up to timeout_s (20) (#2450).
    "wake_and_unlock",
    // Android's `enroll` drives Settings' enroll flow: a uiautomator read (about 2 s) per step, some 20 steps, up to
    // timeout_s (180) (#2473).
    "biometric",
    // iOS: a cold first call starts observe's helper, as `foreground`'s does; a hide waits up to 2 s more (#2436).
    "keyboard",
    "ime_action",
    // Up to 100 presses, each followed by a read and `settle_ms` (#2522).
    "focus_navigate",
    // Up to 50 moves, each waited for up to 2 s; iOS: a cold first call starts observe's helper (#673).
    "screen_reader_nav",
    // An app's lifecycle (#2442): a wait of up to 60 s, Home then up to 5 s twice, a crash's report up to 180 s;
    // iOS native's app_state reads `foreground`, whose cold first call starts observe's helper (up to ~35 s).
    "app_state",
    "wait_for_app_state",
    "media_session",
    "background_app",
    "crash_app",
    // Starting CtrlProxy's runner waits for xcodebuild and the runner's /health: about 20 to 60 s, up to timeout_ms (#2458).
    "ctrlproxy",
    // A park waits up to 30 s for the device to settle; an unpark up to ready_timeout_s for it to be ready.
    "park",
    "unpark",
    // iOS `icon_drags`: the first call restarts SpringBoard, about 13 s, up to 33 s (#2814).
    "drag_and_drop",
    // Restarts backboardd and waits for SpringBoard: about 10 s, up to 33 (#1177).
    "repair_input",
    // iOS: 0.3 s for the bridge to reread, the switch, then 3 s for apps to follow: about 3.5 s, about 7 s
    // when the bridge saved its old list over simee's and the call writes and switches again (#1830).
    "keyboard_layout",
    "create",
    "clone",
    // Builds a golden when none is valid: a create, a first boot until settled (20 s to minutes) and a shutdown (#1100).
    "golden_ensure",
    "install",
    // Android: an `adb push` per file (up to 300 s for a long video), then up to 15 s for the media store to list them.
    "add_media",
    // Android: an `adb push` per file, then up to 15 s for the media store to list them, as add_media.
    "add_files",
    // A provider call per row, up to 400 records; stock starts a process in the guest for each.
    "seed",
    "settle",
    "wait_idle",
    // A long poll of up to 60 s (wait_ms); a feed's first call may start the device's UI reader (#2121).
    "watch",
    // A long poll of up to 60 s (wait_ms) on the SDK channel's event log (#3337).
    "sdk_events",
    // The first call on a device pushes the UI reader (Android) or builds it (iOS: the accessibility
    // helper, compiled for the runtime's SDK; seconds) and starts it (up to 20 s); a reader that
    // failed is started again, an iOS assert after a one-shot setter run.
    "observe",
    // Waits for the device's slot behind an in-flight cold `observe` (up to ~35 s), then stops the
    // reader: on Android a probe, a release (up to 15 s) and up to 5 s for it to exit; on iOS the
    // watch feed's end (up to 10 s), the helper's exit (up to 1 s, then a kill) and an assert's
    // restore (a setter run of up to 10 s, retried once). Typically about 1 s.
    "observe_stop",
    // The first call on a device may build and start the UI reader, as `observe`'s does (#2115).
    "act",
    "global_action",
    "hit_test",
    // Waits up to 60 s, and its first read may start the reader as observe does (#4768).
    "wait_for",
    // A path through an app, and up to an hour of pressing (#4035).
    "navigate_to",
    "explore",
    // A thousand cycles of a foldable, a few seconds each (#6421).
    "fold_stress",
    // Up to two minutes of typing and scrolling (#4776).
    "set_ui_state",
    "notification",
    // Looks through a long share sheet a swipe at a time (#4100).
    "share_sheet",
    // Up to 50 starts, each a few seconds (a cold start of a heavy app, or Back/Home and a 0.7 s settle on Android) (#166).
    "startup_time",
    "erase",
    // A Wear OS or Bluetooth pairing takes many seconds (docs/design/device-links.md).
    "link",
    "shutdown",
    "shutdown_all",
    // `on` waits up to 12 s for CarPlayApp, kickstarts it and waits 12 s again, after the attach itself.
    "carplay",
    "export",
    "import",
    // Copies and compares a device's disks, across volumes (#5613).
    "relocate",
    // Up to 512 MiB of one app's files cross adb or are hashed and compressed (#174).
    "app_export",
    "app_import",
    "mem_leaks",
    "mem_heap",
    // One `sqlite3` run may take up to 60 s, after a 5 s wait on the app's lock (and a snapshot's copies).
    "db_tables",
    "db_query",
    "db_exec",
    // A window of up to 300 s (120 s for Android's trace), plus attaching, capturing or saving.
    "ui_updates",
    // A window of up to 8 s, then the trace's transfer over adb (about 25 to 30 MB a second of it).
    "method_trace",
    // A trace lasts up to 300 s, starting `xctrace` takes tens of seconds, and saving up to 180 s (#668).
    "trace",
    "trace_start",
    "trace_stop",
    "stream_start",
    // A scripted run of the 3D scene plays its whole timeline: up to ten minutes (#254).
    "scene_play",
    // A software render of the timeline, frame by frame, and its encode: minutes for a long take.
    "scene_record",
    // It returns once the encoder's first IDR is written: up to 40 s, as `stream_start` waits for its first frame.
    "record_start",
    // Arming waits for the encoder's first IDR, as `record_start` does.
    "record_ring",
    // An iPhone Duo's turn may read SpringBoard's whole log once: about 6 s per day of uptime.
    "rotate",
    // It may fetch the SDK's repository manifests.
    "tooling_check",
    // A system image's archive is close to 2 GB; a switch can wait for a device to stop (`when: idle`).
    "tooling_install",
    // The same for what `host_app` needs, or an iOS runtime of several GB (#6466).
    "host_app_setup",
    // A boot, an install and a launch.
    "host_app_push",
    // `install` is `tooling_install` per named image.
    "tooling_images",
    "tooling_stage",
    "tooling_apply",
    "tooling_rollback",
    // A plan reads every image once when it compacts, and a run deletes gigabytes.
    "tooling_cleanup",
    // Guided Apple setup (#1357): an Xcode is gigabytes, then its runtimes.
    "tooling_setup",
    // `action: install` reads, checks and expands an Xcode of several gigabytes: minutes (#3662).
    "tooling_xcode",
    // Disk use (#1495): the listing walks every device, image and runtime for sizes (seconds per
    // hundred gigabytes); a reclaim deletes gigabytes.
    "storage",
    "reclaim",
    // A recording's export may transcode or copy a long recording (design: record-playback.md, section 6).
    "recording_export",
    // Waits up to 30 s for a file after its cursor; the first listing of a long recording may hash gigabytes (#6298).
    "recording_files",
    // A replay waits up to its timeout_s (30 s by default) for the server's answer.
    "network_replay",
    // A recording or replay of the motion sensors runs up to 60 s (#191).
    "motion_trace",
    // With `wait: true` the call lasts the whole route (#191).
    "location_route",
];

/// The environment variable that picks the toolsets: names separated by commas (`core,debug`), or
/// `all`.
pub const TOOLSETS_ENV: &str = "SIMEE_MCP_TOOLSETS";

/// The toolset a server serves when none is named: the methods of [`catalog::CORE`] and the view.
pub const CORE: &str = "core";

/// The environment variable that adds exact tools to the toolsets: names separated by commas
/// (`simee mcp --tools`; AutoMobile's `AUTOMOBILE_ENABLED_TOOLS`).
pub const TOOLS_ENV: &str = "SIMEE_MCP_TOOLS";

/// The environment variable that removes exact tools from what the server serves, toolsets and
/// [`TOOLS_ENV`] alike (`simee mcp --disable-tools`; AutoMobile's `AUTOMOBILE_DISABLED_TOOLS`).
pub const DISABLED_TOOLS_ENV: &str = "SIMEE_MCP_DISABLED_TOOLS";

/// Which tools a server serves: `core`, any of `sim-api`'s groups, or all of them, plus the exact
/// tools [`TOOLS_ENV`] adds, less those [`DISABLED_TOOLS_ENV`] removes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toolsets {
    core: bool,
    groups: Vec<Group>,
    /// Tools served beyond the toolsets, sorted.
    include: Vec<&'static str>,
    /// Tools never served, whichever toolset or `include` names them, sorted.
    exclude: Vec<&'static str>,
    /// Tools a client turned off for itself, sorted.
    hidden: Vec<&'static str>,
    /// A narrower set this one is limited to: a client's own toolsets within the server's.
    limit: Option<Box<Toolsets>>,
}

impl Default for Toolsets {
    /// `core`: what a general agent needs to drive a device.
    fn default() -> Toolsets {
        Toolsets { core: true, groups: Vec::new(), include: Vec::new(), exclude: Vec::new(), hidden: Vec::new(), limit: None }
    }
}

impl Toolsets {
    /// Every tool.
    pub fn all() -> Toolsets {
        Toolsets { groups: Group::ALL.to_vec(), ..Toolsets::default() }
    }

    /// Reads `core,debug` (names separated by commas or spaces; `all` is every one). Empty is the
    /// default. An unknown name is refused with the names there are.
    pub fn parse(text: &str) -> Result<Toolsets, String> {
        let names: Vec<&str> = text.split([',', ' ']).map(str::trim).filter(|n| !n.is_empty()).collect();
        if names.is_empty() {
            return Ok(Toolsets::default());
        }
        let mut sets = Toolsets { core: false, ..Toolsets::default() };
        let mut all = false;
        for name in names {
            match name {
                "all" => all = true,
                CORE => sets.core = true,
                _ => match Group::from_name(name) {
                    Some(g) if !sets.groups.contains(&g) => sets.groups.push(g),
                    Some(_) => {}
                    None => return Err(format!("unknown toolset `{name}` in {TOOLSETS_ENV} (choose from {})", Toolsets::names())),
                },
            }
        }
        Ok(if all { Toolsets::all() } else { sets })
    }

    /// The toolsets `SIMEE_MCP_TOOLSETS` names, with the tools `SIMEE_MCP_TOOLS` adds and
    /// `SIMEE_MCP_DISABLED_TOOLS` removes.
    pub fn from_env() -> Result<Toolsets, String> {
        let var = |name| std::env::var(name).unwrap_or_default();
        Toolsets::parse(&var(TOOLSETS_ENV))?.with_tools(&var(TOOLS_ENV), TOOLS_ENV, &var(DISABLED_TOOLS_ENV), DISABLED_TOOLS_ENV)
    }

    /// These toolsets plus the tools `add` names, less those `remove` names (names separated by
    /// commas or spaces; `add_from` and `remove_from` name the settings in errors). A name that
    /// isn't a tool is refused with the tools it is close to. A tool in both is removed.
    pub fn with_tools(mut self, add: &str, add_from: &str, remove: &str, remove_from: &str) -> Result<Toolsets, String> {
        self.include = tool_names(add, add_from)?;
        self.exclude = tool_names(remove, remove_from)?;
        Ok(self)
    }

    /// What a person starting the server should know about its tool lists: a `core` tool removed
    /// (allowed, but the agent loses something the default gives it), for stderr.
    pub fn notes(&self) -> Vec<String> {
        let core: Vec<&str> = self.exclude.iter().copied().filter(|t| in_core(t)).collect();
        if core.is_empty() {
            return Vec::new();
        }
        vec![format!("simee mcp: {DISABLED_TOOLS_ENV} removes core tools: {} (an agent can't call them on this server)", core.join(", "))]
    }

    /// Every toolset's name, for messages.
    pub fn names() -> String {
        std::iter::once(CORE).chain(Group::ALL.iter().map(|g| g.name())).chain(["all"]).collect::<Vec<_>>().join(", ")
    }

    /// Whether `tool` is served.
    pub fn contains(&self, tool: &str) -> bool {
        self.names_tool(tool)
            && !self.hidden.contains(&tool)
            && !self.disabled(tool)
            && self.limit.as_ref().is_none_or(|l| l.contains(tool))
    }

    /// Whether a toolset or [`TOOLS_ENV`] names `tool`.
    fn names_tool(&self, tool: &str) -> bool {
        tool == SET_TOOL
            || (self.core && in_core(tool))
            || group(tool).is_some_and(|g| self.groups.contains(&g))
            || self.include.contains(&tool)
    }

    /// Turns `tools` and the toolsets `sets` on or off, as a client asked for itself. A tool two
    /// toolsets have stays while one of them is on, unless it is named.
    pub fn turn(&mut self, tools: &[&'static str], sets: Option<&Toolsets>, on: bool) {
        let named = |t: &str| tools.contains(&t) || sets.is_some_and(|s| s.contains(t));
        let (core, groups) = sets.map_or((false, &[][..]), |s| (s.core, &s.groups[..]));
        if on {
            self.core |= core;
            self.groups.extend(groups.iter().filter(|g| !self.groups.contains(g)).copied().collect::<Vec<_>>());
            self.hidden.retain(|t| !named(t));
            let more: Vec<_> = tools.iter().copied().filter(|t| !self.names_tool(t)).collect();
            self.include.extend(more);
            self.include.sort_unstable();
        } else {
            self.core &= !core;
            self.groups.retain(|g| !groups.contains(g));
            self.include.retain(|t| !named(t));
            let still: Vec<_> = tools.iter().copied().filter(|t| self.names_tool(t) && !self.hidden.contains(t)).collect();
            self.hidden.extend(still);
            self.hidden.sort_unstable();
        }
    }

    /// Whether [`DISABLED_TOOLS_ENV`] removes `tool` (a client's limit can't bring it back).
    pub fn disabled(&self, tool: &str) -> bool {
        self.exclude.contains(&tool)
    }

    /// These toolsets, limited to the tools `other` serves too.
    pub fn intersect(&self, other: &Toolsets) -> Toolsets {
        let mut limited = self.clone();
        limited.limit = Some(Box::new(match limited.limit.take() {
            Some(l) => l.intersect(other),
            None => other.clone(),
        }));
        limited
    }

    /// What a client's limit is, if it has one.
    pub fn limit(&self) -> Option<&Toolsets> {
        self.limit.as_deref()
    }

    /// The names, as `SIMEE_MCP_TOOLSETS` would spell them.
    pub fn label(&self) -> String {
        if self.core && self.groups.len() == Group::ALL.len() {
            return "all".into();
        }
        let core = self.core.then_some(CORE);
        core.into_iter().chain(self.groups.iter().map(|g| g.name())).collect::<Vec<_>>().join(",")
    }
}

/// The tools `text` names (commas or spaces between them), sorted and each once, as the table
/// spells them. A name that isn't a tool is refused, naming `setting` and the tools close to it.
pub(crate) fn tool_names(text: &str, setting: &str) -> Result<Vec<&'static str>, String> {
    let mut names = Vec::new();
    for name in text.split([',', ' ']).map(str::trim).filter(|n| !n.is_empty()) {
        let Some(tool) = all_tools().find(|t| *t == name) else {
            let close = close_tools(name);
            let hint = if close.is_empty() { String::new() } else { format!(" (did you mean {}?)", close.join(", ")) };
            return Err(format!("unknown tool `{name}` in {setting}{hint}; `simee help` lists the methods, each a tool"));
        };
        names.push(tool);
    }
    names.sort_unstable();
    names.dedup();
    Ok(names)
}

/// Every tool's name: the method table's, then the two that are no method.
pub fn all_tools() -> impl Iterator<Item = &'static str> {
    METHODS.iter().map(|(method, ..)| *method).chain([SET_TOOL, VIEW_TOOL])
}

/// The tools whose names are close to `name`: one contains the other, or a few edits apart. The
/// closest first, at most five.
fn close_tools(name: &str) -> Vec<&'static str> {
    let wanted = name.to_ascii_lowercase();
    let mut close: Vec<(usize, &'static str)> = all_tools()
        .filter_map(|tool| {
            let distance = edit_distance(&wanted, tool);
            let near = distance <= (wanted.len() / 4).max(2) || (wanted.len() >= 3 && tool.contains(wanted.as_str()));
            near.then_some((distance, tool))
        })
        .collect();
    close.sort_unstable();
    close.into_iter().take(5).map(|(_, tool)| tool).collect()
}

/// The fewest single-character insertions, deletions and substitutions that turn `a` into `b`.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (above + 1).min(row[j] + 1).min(diagonal + usize::from(ca != *cb));
            diagonal = above;
        }
    }
    row[b.len()]
}

/// Whether `tool` is in the `core` toolset.
fn in_core(tool: &str) -> bool {
    matches!(tool, VIEW_TOOL | SET_TOOL) || catalog::CORE.contains(&tool)
}

/// The group a tool belongs to (the view is an observation).
fn group(tool: &str) -> Option<Group> {
    if tool == VIEW_TOOL { Some(Group::Observe) } else { catalog::group(tool) }
}

/// What a tool does (the view only reads).
fn effect(tool: &str) -> Option<Effect> {
    // `set_tool_enabled` changes what the client is listed, and no device.
    if matches!(tool, VIEW_TOOL | SET_TOOL) { Some(Effect::Read) } else { catalog::effect(tool) }
}

/// Parameters the API takes but a tool doesn't: `screenshot`'s `path` writes a file anywhere on the
/// host, which a client that auto-approves read-only tools must not be able to ask for. The image
/// comes back in the result instead.
const WITHHELD: &[(&str, &str, &str)] = &[
    (
        "screenshot",
        "path",
        "The screen as a PNG. To read it: max_size 1024 and format jpeg. \
         width and height are the full size; \
         resizing adds image_width, image_height (image coordinates times width / image_width). tap and swipe \
         take `screen`'s units (a folded foldable: the guest's layout)",
    ),
    (
        "recording_frame",
        "path",
        "The screen at a time in a recording, as an image in the result: PNG by default (max_size, scale, format jpeg and quality \
         shrink it, as for screenshot). `t_ns` is the time of the frame actually shown, the last one at or before the requested time \
         (the first for an earlier time, the last for a later one); `requested_t_ns` and `source` (segments or webm) say where it came \
         from, and `display` which screen of a foldable it shows, where the recording says it. Pass `display` for the last frame that \
         screen showed by then: an error when the recording never shows it, not yet, or doesn't say. H.264 segments decode with OpenH264 (a Linux build with the openh264 feature) or the host's ffmpeg; a WebM needs the \
         host's ffmpeg; without one the answer is `unsupported` and says what to install",
    ),
    (
        "recording_attach",
        "path",
        "Attach a perf record's capture to a recording: its artifact (`record_id`, from `perf_records`: a Perfetto trace, an xctrace bundle, \
         `ui_updates.json`, a heap dump, a memgraph, a budget breach) is linked or copied into the recording's `attachments/` under `name` and \
         listed in its manifest with `kind` (default: the record's) and its range on the recording clock, `t0_ns` and `t1_ns` (default: the \
         record's own, through the recording's clock; an end past the recording is cut to it). The same record twice is one attachment. Works on a \
         running recording; records the perf store commits during one are attached on their own. A file on the host isn't offered over MCP",
    ),
    (
        "recording_track_import",
        "path",
        "Add a whole track of your own rows to a finished recording `id`: `rows` (1000 rows and 1 MiB a call), objects as \
         `record_track_append` describes them. Every row has `t_ns`, or `t_ms` with `clock: \"unix_ms\"`, placed by the recording's clock \
         readings (with the default `clock: \"recording\"` a time is ns from the recording's start). Rows are sorted by time. A row up to a \
         second after the recording's end is written at the end with its own time in `at`, and moved counts it; a later one is left out, and \
         skipped counts it. A time that happened twice because the clock was set back is taken as the later one (ambiguous counts them); one \
         the clock jumped over is placed at the recording's next clock reading (jumped counts them). A track of that name with the same rows \
         is left as it is (unchanged); another one is refused, unless `replace` puts yours in its place: its rows are then gone for good. `track`, `label` and `color` are as \
         in `record_track_append`. A call that names a field twice in one object is refused",
    ),
    (
        "wait_idle",
        "path",
        "Wait until the screen is still: no frame has changed it for quiet_ms (200 on Android, 300 through its stock backend and on iOS), at most timeout_ms (fails if it kept changing). \
         Follows the display's frame callback and surface seed, reading no pixels while nothing is presented; where the seed \
         ticks on a still screen (iOS 26.5, 10 times a second) a content hash decides. Within 500 ms of an input simee sent \
         the device it first waits for that input's first frame (after_input=false skips it). Returns waited_ms and frames \
         (seed changes seen), first_frame_ms after an input, and with screenshot the still screen as a PNG image in the result",
    ),
    (
        "thumbnail",
        "path",
        "The device's last frame at low resolution as a PNG image in the result, kept on disk so a device that is shut down still \
         shows what it last looked like: at most max_size (16-1024, default 240) pixels on its long side, with captured_ms (unix ms), \
         age_ms and label (\"12 s ago\", or \"no frame yet\" and no image when none was kept). refresh captures it first when the \
         device is running, and never boots or wakes one: on a device that is off it answers with the kept frame and refresh_error",
    ),
    (
        "scene_render",
        "path",
        "A software render of the device's 3D scene as the desktop's 3D view frames it (scene_describe's numbers), as a PNG image in \
         the result: the device's body in its finish under the scene's camera and turn (scene_get, scene_set) in a slot of width x \
         height pixels (1280 x 800), with the device's screenshot on its screen while it runs (frame false, or a device that isn't \
         running: dark glass, and frame_error says why), on the stage's color or transparent. hinge draws a foldable's hinge at \
         that angle. source {recording: <id>, at_ms} draws a recording of the device in place of its screen, at that time (ms) of the \
         recording: a foldable's body folds as it did then, each screen with its own picture, and hinge still wins; a parked device \
         stays parked. Studio light only: none of environment's glare or weather, and not the desktop's GPU pixels",
    ),
    (
        "contrast_check",
        "path",
        "Text and controls below WCAG contrast in a screenshot, from pixels alone: finds text-like regions, estimates each one's foreground and \
         background, and reports those under 4.5:1 (normal text) or 3:1 (large text of about 18 pt, icons and controls) with their box, the \
         two colors and the ratio. The screenshot with the findings boxed comes back as an image (one per appearance with appearance both, \
         which on iOS checks the light and the dark UI, then leaves the device in `restore`; Android can't switch appearance yet). Text over \
         a photo or a busy background has no one background and isn't judged. region is {x, y, width, height} in pixels; scale is pixels per \
         point (default: the device's, else 1)",
    ),
];

fn withheld(method: &str) -> Option<&'static str> {
    WITHHELD.iter().find(|(m, ..)| *m == method).map(|(_, p, _)| *p)
}

/// The methods whose withheld parameter names a file to read, not an image to write (the rest of
/// [`WITHHELD`]), with what a client gives instead.
const INPUT_FILES: &[(&str, &str)] =
    &[("recording_attach", "name the capture with `record_id`"), ("recording_track_import", "give the `rows`")];

/// What a call with a withheld parameter is told: an output path's image comes back in the
/// result; an input file is one the host reads, which MCP doesn't offer (#4205).
fn withheld_refusal(method: &str, param: &str) -> String {
    if let Some((_, instead)) = INPUT_FILES.iter().find(|(m, _)| *m == method) {
        format!("`{param}` isn't available through MCP: `{method}` would read a file from the host; {instead} instead")
    } else {
        format!("`{param}` isn't available through MCP: `{method}` returns the image in its result")
    }
}

/// Tools whose results can be long lists, and where the list is (`None`: the result is the list).
/// They take `limit` and `cursor`; without either the result is the whole list, as the API's.
pub const PAGED: &[(&str, Option<&str>)] =
    &[("processes", None), ("logs", None), ("connections", None), ("devices_usage", Some("devices")), ("recordings", Some("recordings"))];

/// The most a page holds.
pub const MAX_LIMIT: u64 = 1000;

fn paged(tool: &str) -> Option<Option<&'static str>> {
    PAGED.iter().find(|(m, _)| *m == tool).map(|(_, field)| *field)
}

/// Whether `tool` changes nothing (the catalog's `Read`; a tool nobody classified may).
pub fn read_only(tool: &str) -> bool {
    effect(tool).is_some_and(Effect::read_only)
}

/// Whether this call to `tool` changes nothing and reveals no secret: its method is read-only
/// and its arguments don't raise it (`network_flows {reveal: true}` returns decrypted bodies and
/// credential headers: [`catalog::call_effect`]).
pub fn read_only_call(tool: &str, args: &Value) -> bool {
    if matches!(tool, VIEW_TOOL | SET_TOOL) {
        return read_only(tool);
    }
    catalog::call_effect(tool, args).is_some_and(Effect::read_only)
}

/// Whether `name` is a tool (served or not).
pub fn exists(name: &str) -> bool {
    matches!(name, VIEW_TOOL | SET_TOOL) || METHODS.iter().any(|(m, ..)| *m == name)
}

/// The annotations the MCP spec defines, from what `sim-api`'s catalog says the method does. An
/// unclassified method gets only `readOnlyHint: false`, so a client applies the specification's
/// defaults (it may destroy, and isn't idempotent). `titled`: the revision has no `title` on the tool
/// itself (2025-03-26), so its annotations carry it; later ones read the tool's own and the list
/// doesn't say it twice.
fn annotations(tool: &str, titled: bool) -> Value {
    let mut a = json!({"openWorldHint": catalog::open_world(tool)});
    if titled {
        a["title"] = if tool == VIEW_TOOL { "Device view" } else { tool }.into();
    }
    match effect(tool) {
        Some(e) if e.read_only() => a["readOnlyHint"] = true.into(),
        Some(e) => {
            a["readOnlyHint"] = false.into();
            a["destructiveHint"] = e.destructive().into();
            a["idempotentHint"] = e.idempotent().into();
        }
        None => a["readOnlyHint"] = false.into(),
    }
    a
}

/// A tool's description, for an agent: the method's own text from the table (what `help` and
/// docs/api.md say), what it does to the device, the units it takes, how slow it is, where it works
/// and its parameters.
fn describe(method: &str, params: &str, doc: &str, schema: &Value) -> String {
    let mut text = format!("{doc}{}", if doc.ends_with('.') { "" } else { "." });
    if let Some(e) = effect(method) {
        text.push(' ');
        text.push_str(e.sentence());
    }
    let pixels = schema["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .any(|(_, p)| p["description"].as_str().is_some_and(|d| d.contains("device pixels")));
    if pixels {
        text.push_str(" Coordinates: device pixels, as `screen` reports.");
    }
    if LONG_RUNNING.contains(&method) {
        text.push_str(" Long-running: runs as a task.");
    }
    if crate::safety::may_confirm(method) {
        text.push_str(&format!(" {}", crate::safety::confirm_sentence(method)));
    }
    if paged(method).is_some() {
        text.push_str(&format!(
            " A long list pages: give `limit` (at most {MAX_LIMIT}), then pass `next_cursor` back as `cursor`; \
             without either, the whole list."
        ));
    }
    // The view works wherever `screen` does.
    let on: Vec<&str> = platforms(if method == VIEW_TOOL { "screen" } else { method }).iter().map(|p| p.label()).collect();
    text.push_str(&format!("\n\nPlatforms: {}.", on.join(", ")));
    if !params.is_empty() {
        text.push_str(&format!(" Parameters: {params}."));
    }
    match group(method) {
        Some(g) if in_core(method) => text.push_str(&format!(" Toolsets: {CORE}, {}.", g.name())),
        Some(g) => text.push_str(&format!(" Toolset: {}.", g.name())),
        None => {}
    }
    text
}

/// The `confirm` field of a tool that asks for the user's confirmation.
fn confirm_property() -> Value {
    json!({"type": "boolean",
        "description": "true only once the user agreed (clients that can't ask)"})
}

/// Says in a listed tool that this client's policy makes it confirm, as the tools that always do
/// say it: the sentence, and the `confirm` field. (A tool that confirms for every client has both
/// already.)
pub fn mark_confirming(tool: &mut Value) {
    let Some(name) = tool["name"].as_str().map(str::to_owned) else { return };
    if crate::safety::may_confirm(&name) {
        return;
    }
    if let Some(description) = tool["description"].as_str() {
        // Before the platforms line, where the others put it.
        let sentence = crate::safety::confirm_sentence(&name);
        tool["description"] = match description.split_once("\n\nPlatforms:") {
            Some((head, rest)) => format!("{head} {sentence}\n\nPlatforms:{rest}"),
            None => format!("{description} {sentence}"),
        }
        .into();
    }
    if let Some(properties) = tool["inputSchema"]["properties"].as_object_mut() {
        properties.insert("confirm".into(), confirm_property());
    }
}

/// Drops a parameter's "iOS only" / "Android only" note (the whole description, or its last
/// `; `-separated part) when the tool's `Parameters:` line already lists it under that platform
/// (`iOS: set?`): the same words in the list are in every agent's context once per parameter
/// otherwise (docs/mcp.md "Size budget").
fn drop_platform_notes(method: &str, schema: &mut Value) {
    let Some((_, params, _)) = METHODS.iter().find(|(m, ..)| *m == method) else { return };
    let Some(properties) = schema["properties"].as_object_mut() else { return };
    for (platform, note) in [("iOS", "iOS only"), ("Android", "Android only")] {
        let listed: Vec<&str> = params
            .split(';')
            .filter_map(|segment| segment.trim().strip_prefix(platform)?.strip_prefix(':'))
            .flat_map(|names| names.split(','))
            .map(|name| name.trim().split(['?', '(']).next().unwrap_or(""))
            .collect();
        let tail = format!("; {note}");
        for (name, prop) in properties.iter_mut() {
            if !listed.contains(&name.as_str()) {
                continue;
            }
            let Some(prop) = prop.as_object_mut() else { continue };
            let Some(text) = prop.get("description").and_then(Value::as_str) else { continue };
            if text == note {
                prop.remove("description");
            } else if let Some(rest) = text.strip_suffix(tail.as_str()) {
                let rest = rest.to_owned();
                prop.insert("description".into(), rest.into());
            }
        }
    }
}

/// A tool's input schema: the method's, less what's withheld, plus paging.
fn input(method: &str) -> Value {
    let mut schema = input_schema(method).unwrap_or_else(|| json!({"type": "object"}));
    if let (Some(name), Some(properties)) = (withheld(method), schema["properties"].as_object_mut()) {
        properties.remove(name);
    }
    drop_platform_notes(method, &mut schema);
    if crate::safety::may_confirm(method) {
        schema["properties"]["confirm"] = confirm_property();
    }
    if paged(method).is_some() {
        schema["properties"]["limit"] = json!({"type": "integer", "minimum": 1, "maximum": MAX_LIMIT,
            "description": "At most this many items; the result is a page with `next_cursor` (null on the last page) and `total`"});
        schema["properties"]["cursor"] = json!({"type": "string",
            "description": "A previous page's `next_cursor`: the page after it, of the same list (kept 10 minutes)"});
    }
    schema
}

/// The first argument in `args` that `tool` doesn't list in its input schema (`confirm`, paging
/// and `set`, which every call may carry, and the server's own `_passive` on its reads, aside). `None` when all are listed, or the tool's schema
/// lists none to compare against.
pub fn unknown_arguments(tool: &str, args: &Value) -> Option<String> {
    let fields = args.as_object()?;
    let schema = input(tool);
    let known = schema["properties"].as_object()?;
    fields
        .keys()
        .find(|k| {
            !known.contains_key(*k)
                && !matches!(k.as_str(), "confirm" | "limit" | "cursor" | "set" | "owner" | sim_api::PASSIVE | sim_api::RECORDING_HINT)
        })
        .cloned()
}

/// Whether `tool` takes a `device` argument.
pub fn takes_device(tool: &str) -> bool {
    input(tool)["properties"].get("device").is_some()
}

/// What a tool's `structuredContent` is, before the client's revision has its say: the method's
/// result as `sim-api` describes it (nullable where the method may return nothing), with the
/// shapes the tool changes.
fn output(tool: &str) -> Value {
    let number = json!({"type": "number"});
    let size = json!({"type": "object", "properties": {"width": number, "height": number}, "required": ["width", "height"]});
    let mut schema = match tool {
        VIEW_TOOL => {
            // Over HTTP the result also has `stream.url` (`crate::viewer`), for the view only: left out
            // of the schema, which every agent reads on every turn.
            json!({"type": "object", "properties": {"device": {"type": "string"}, "screen": size}, "required": ["device", "screen"]})
        }
        SET_TOOL => {
            let names = json!({"type": "array", "items": {"type": "string"}});
            json!({"type": "object", "properties": {"added": names, "removed": names, "toolsets": {"type": "string"}, "blocked": names},
                "required": ["added", "removed", "toolsets"]})
        }
        // The image is a block; the structure is the screen's size, a shaped image's format and size,
        // and where to read the image again. `mime_type`, `bytes` and `captured_ns` come too and aren't
        // listed: this one is in every agent's context (docs/mcp.md "Size budget").
        "screenshot" => json!({"type": "object", "properties": {"width": number, "height": number, "format": {"type": "string"},
            "image_width": number, "image_height": number, "path": {"type": "string"}, "uri": {"type": "string"}},
            "required": ["width", "height"]}),
        _ => api_output(tool).unwrap_or_else(|| json!({})),
    };
    if tool == "recording_frame"
        && let Some(properties) = schema["properties"].as_object_mut()
    {
        // The frame is an image block, and `path` isn't offered.
        properties.remove("png");
        properties.remove("jpeg");
        properties.remove("path");
    }
    if tool == "contrast_check" {
        // Each PNG is an image block, which `image` (its place among them) and `image_of` name.
        if let Some(properties) = schema["properties"].as_object_mut() {
            properties.remove("png");
            properties.remove("path");
            properties.insert("image".into(), json!({"type": "number"}));
            properties.insert("image_of".into(), json!({"type": "string"}));
        }
    }
    if matches!(tool, "wait_idle" | "thumbnail" | "scene_render")
        && let Some(properties) = schema["properties"].as_object_mut()
    {
        // The still screen (the thumbnail, the scene's picture) is an image block, and `path` isn't offered.
        properties.remove("png");
        properties.remove("path");
    }
    // Where the picture can be read again (`crate::outputs`).
    let kept = match tool {
        "recording_frame" | "thumbnail" | "wait_idle" | "scene_render" => schema["properties"].as_object_mut(),
        "observe" | "watch" => schema["properties"]["screenshot"]["properties"].as_object_mut(),
        _ => None,
    };
    if let Some(properties) = kept {
        properties.remove("png");
        properties.insert("uri".into(), json!({"type": "string"}));
        properties.insert("mime_type".into(), json!({"type": "string"}));
        properties.insert("bytes".into(), number.clone());
    }
    if tool == "recording_files" {
        // Over HTTP (`crate::recording_files`).
        schema["properties"]["url"] = json!({"type": "string"});
    }
    match paged(tool) {
        Some(None) => {
            // A page's items are the list itself, not a union's other answers (`logs`' stop answer pages its `lines`).
            let items = schema.get("anyOf").and_then(|a| a.get(0)).unwrap_or(&schema);
            let page = json!({"type": "object", "properties": {"items": items, "next_cursor": {"type": ["string", "null"]},
                "total": number}, "required": ["items", "next_cursor", "total"]});
            json!({"anyOf": [schema, page]})
        }
        Some(Some(_)) => {
            schema["properties"]["next_cursor"] = json!({"type": ["string", "null"]});
            schema["properties"]["total"] = number;
            schema
        }
        None => schema,
    }
}

/// A result with nothing to report: `{}`, or `{unparked: true}` when its device was parked and
/// the call unparked it first (#653), with a `warning` when that didn't finish cleanly (#2717).
fn nothing() -> Value {
    json!({"type": "object", "properties": {"unparked": {"type": "boolean"}, "warning": {"type": "string"}},
        "additionalProperties": false})
}

/// `schema` with a `null` result written as `{}`, which is what [`structured`] makes of one.
fn without_null(mut schema: Value) -> Value {
    if schema == json!({"type": "null"}) {
        return nothing();
    }
    if let Some(types) = schema["type"].as_array().filter(|t| t.contains(&json!("null"))) {
        let rest: Vec<Value> = types.iter().filter(|t| **t != "null").cloned().collect();
        if rest == [json!("object")] {
            // `{}` has none of the keys the object requires.
            schema["type"] = "object".into();
            if let Some(o) = schema.as_object_mut() {
                o.remove("required");
            }
        }
        return schema;
    }
    if let Some(alts) = schema.get_mut("anyOf").and_then(Value::as_array_mut) {
        for alt in alts.iter_mut().filter(|a| **a == json!({"type": "null"})) {
            *alt = nothing();
        }
    }
    schema
}

/// `schema` as an object, as revisions before 2026-07-28 have `structuredContent`: anything else
/// is under `result`, as [`structured`] puts it.
fn as_object(schema: Value) -> Value {
    let wrap = |s: Value| {
        if s["type"] == "object" { s } else { json!({"type": "object", "properties": {"result": s}, "required": ["result"]}) }
    };
    match schema.get("anyOf").and_then(Value::as_array) {
        Some(alts) => json!({"type": "object", "anyOf": alts.iter().cloned().map(wrap).collect::<Vec<_>>()}),
        None => wrap(schema),
    }
}

/// A tool's output schema for a client of `era`.
pub fn output_schema(tool: &str, era: Era) -> Value {
    let schema = without_null(output(tool));
    if era == Era::Modern { schema } else { as_object(schema) }
}

/// One tool's definition for this client.
fn definition(method: &str, params: &str, doc: &str, ctx: &Ctx) -> Value {
    let schema = input(method);
    let (mut params, mut doc) = (params.to_string(), doc.to_string());
    if let Some((_, name, text)) = WITHHELD.iter().find(|(m, ..)| *m == method) {
        doc = (*text).to_owned();
        params = params
            .split(", ")
            .filter(|t| t != name && !t.starts_with(&format!("{name}?")))
            // An alternative (`record_id? | path?`) keeps the other side.
            .map(|t| t.strip_suffix(&format!(" | {name}?")).unwrap_or(t))
            .collect::<Vec<_>>()
            .join(", ");
    }
    let mut tool = json!({
        "name": method,
        "title": method,
        "description": describe(method, &params, &doc, &schema),
        "inputSchema": schema,
        "annotations": annotations(method, !ctx.output_schemas()),
    });
    if ctx.output_schemas() {
        tool["outputSchema"] = output_schema(method, ctx.era);
    }
    tool
}

/// Built tool lists, by what decides them: the toolsets, the era and whether the revision has
/// output schemas. Every input is static (`sim-api`'s table), so an entry never goes stale; the
/// keys come from the server's toolsets, its clients' policies and what they turned on, and past
/// [`LISTS_KEPT`] a list is built and not kept.
type Lists = Vec<((Toolsets, Era, bool), Arc<Vec<Value>>)>;
static LISTS: OnceLock<Mutex<Lists>> = OnceLock::new();
const LISTS_KEPT: usize = 64;

/// The tools `toolsets` serves, for this client: the method table in its order, then the two that are no method.
/// Built once per toolsets, era and output-schema flag (#3016); `build` is the same uncached.
pub fn list(toolsets: &Toolsets, ctx: &Ctx) -> Vec<Value> {
    let key = (toolsets.clone(), ctx.era, ctx.output_schemas());
    let lists = LISTS.get_or_init(Mutex::default);
    let kept = lists.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(k, _)| *k == key).map(|(_, l)| l.clone());
    let built = kept.unwrap_or_else(|| {
        let built = Arc::new(build(toolsets, ctx));
        let mut lists = lists.lock().unwrap_or_else(|e| e.into_inner());
        if lists.len() < LISTS_KEPT && !lists.iter().any(|(k, _)| *k == key) {
            lists.push((key, built.clone()));
        }
        built
    });
    built.as_ref().clone()
}

/// [`list`] without the cache.
fn build(toolsets: &Toolsets, ctx: &Ctx) -> Vec<Value> {
    let mut tools: Vec<Value> = METHODS
        .iter()
        .filter(|(method, ..)| toolsets.contains(method))
        .map(|(method, params, doc)| definition(method, params, doc, ctx))
        .collect();
    if toolsets.contains(SET_TOOL) {
        let names = json!({"type": "array", "items": {"type": "string"}});
        let mut set = json!({
            "name": SET_TOOL,
            "title": SET_TOOL,
            "description": format!("Turn tools on or off in your tools/list, by name or by toolset ({}). \
                `blocked`: what the operator doesn't allow.", Toolsets::names()),
            "inputSchema": {"type": "object", "properties": {"tools": names, "toolsets": names, "enabled": {"type": "boolean", "default": true}}},
            // Not a read to the client: it changes what the agent may call next.
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
        });
        if ctx.output_schemas() {
            set["outputSchema"] = output_schema(SET_TOOL, ctx.era);
        } else {
            set["annotations"]["title"] = SET_TOOL.into();
        }
        tools.push(set);
    }
    if toolsets.contains(VIEW_TOOL) {
        let schema = json!({"type": "object", "properties": {"device": {"type": "string",
            "description": "A device's UDID, name or `booted` (the default)"}}});
        let doc = "Open a live view of a device: its screen, refreshed about once a second, with tap, swipe, type and button \
            controls (an MCP App; without app support: the screen size)";
        let mut view = json!({
            "name": VIEW_TOOL,
            "title": "Device view",
            "description": describe(VIEW_TOOL, "", doc, &schema),
            "inputSchema": schema,
            "annotations": annotations(VIEW_TOOL, !ctx.output_schemas()),
            "_meta": {"ui": {"resourceUri": app::URI}},
        });
        if ctx.output_schemas() {
            view["outputSchema"] = output_schema(VIEW_TOOL, ctx.era);
        }
        tools.push(view);
    }
    tools
}

/// Whether `name` is a tool this server has: a method in `sim-api`'s table, or the device view.
pub fn is_tool(name: &str) -> bool {
    static NAMES: OnceLock<HashSet<&'static str>> = OnceLock::new();
    matches!(name, VIEW_TOOL | SET_TOOL) || NAMES.get_or_init(|| METHODS.iter().map(|(method, ..)| *method).collect()).contains(name)
}

/// The tool's arguments as the method's params: a missing or null `arguments` is none, anything
/// but an object is refused.
pub fn arguments(params: &Value) -> Result<Value, RpcError> {
    match params.get("arguments") {
        None | Some(Value::Null) => Ok(json!({})),
        Some(args @ Value::Object(_)) => Ok(args.clone()),
        Some(_) => Err(RpcError::invalid_params("`arguments` must be an object")),
    }
}

/// Snapshots of long lists a client is paging through: the first page's call is the list's
/// snapshot, and each cursor names one, so the pages after it are the same list (a process list or
/// a log window doesn't shift under the client). A snapshot belongs to the client that made it
/// (one HTTP server's stateless sessions share these) and its id is a random 128-bit number, so a
/// cursor works for nobody else; serving a page asks the client's backend again whether the call
/// that made the snapshot is still allowed ([`Backend::permits`]). Kept [`Pages::TTL`]; at most
/// [`Pages::KEPT`] of them and [`Pages::MAX_BYTES`] of JSON in all (the oldest go first), and none
/// for a first page that holds the whole list.
#[derive(Default)]
pub struct Pages {
    kept: Mutex<VecDeque<Snapshot>>,
}

struct Snapshot {
    id: String,
    /// The client it was made for.
    owner: String,
    tool: String,
    /// The call that made it, as the method took it (without paging).
    args: Value,
    at: Instant,
    /// The whole result.
    value: Value,
    /// Its size as JSON text.
    bytes: usize,
}

impl Pages {
    pub const TTL: Duration = Duration::from_secs(600);
    pub const KEPT: usize = 4;
    pub const MAX_BYTES: usize = 32 << 20;

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<Snapshot>> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn keep(&self, owner: &str, tool: &str, args: &Value, value: &Value) -> String {
        self.keep_within(owner, tool, args, value, Pages::KEPT, Pages::MAX_BYTES)
    }

    fn keep_within(&self, owner: &str, tool: &str, args: &Value, value: &Value, entries: usize, max_bytes: usize) -> String {
        let bytes = value.to_string().len();
        let mut kept = self.lock();
        let id = crate::tasks::new_id();
        kept.retain(|s| s.at.elapsed() < Pages::TTL);
        // Make room: the oldest go until this one fits both caps (it is kept even when alone over).
        while !kept.is_empty() && (kept.len() >= entries || kept.iter().map(|s| s.bytes).sum::<usize>() + bytes > max_bytes) {
            kept.pop_front();
        }
        kept.push_back(Snapshot {
            id: id.clone(),
            owner: owner.to_owned(),
            tool: tool.to_owned(),
            args: args.clone(),
            at: Instant::now(),
            value: value.clone(),
            bytes,
        });
        id
    }

    /// The snapshot `id` that `owner` made for `tool`: its list, and the call that made it.
    fn find(&self, owner: &str, tool: &str, id: &str) -> Option<(Value, Value)> {
        let kept = self.lock();
        let found = kept.iter().find(|s| s.id == id && s.owner == owner && s.tool == tool && s.at.elapsed() < Pages::TTL);
        found.map(|s| (s.value.clone(), s.args.clone()))
    }

    /// One page of `tool`'s list: from a new call, or from the snapshot `cursor` names.
    fn page(&self, backend: &dyn Backend, owner: &str, tool: &str, field: Option<&str>, args: &Value) -> Result<Value, String> {
        let limit = match args.get("limit") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_u64()
                    .filter(|n| (1..=MAX_LIMIT).contains(n))
                    .ok_or_else(|| format!("`limit` must be a whole number from 1 to {MAX_LIMIT}, not {v}"))?,
            ),
        };
        let expired =
            || format!("`cursor` has expired (pages are kept 10 minutes) or isn't one of this server's: call `{tool}` again without it");
        let mut made = args.clone();
        if let Some(o) = made.as_object_mut() {
            o.remove("limit");
            o.remove("cursor");
        }
        let (value, offset, limit, id) = match args.get("cursor") {
            None | Some(Value::Null) => (backend.call(tool, &made)?, 0, limit.unwrap_or(MAX_LIMIT), None),
            Some(Value::String(cursor)) => {
                let mut parts = cursor.split('.');
                let (Some(id), Some(Ok(offset)), Some(Ok(was)), None) =
                    (parts.next(), parts.next().map(str::parse::<u64>), parts.next().map(str::parse::<u64>), parts.next())
                else {
                    return Err(expired());
                };
                if !(1..=MAX_LIMIT).contains(&was) {
                    return Err(expired());
                }
                let (value, original) = self.find(owner, tool, id).ok_or_else(expired)?;
                // The list was read when the call was allowed: ask again before showing more of it.
                backend.permits(tool, &original)?;
                (value, offset, limit.unwrap_or(was), Some(id.to_owned()))
            }
            Some(other) => return Err(format!("`cursor` is a previous page's `next_cursor`, not {other}")),
        };
        let list = match field {
            Some(f) => value.get(f),
            None => Some(&value),
        };
        // `logs` after `stop_stream` is `{stream_stopped, lines}`: page its lines, keep the rest.
        let (field, list) = match (field, &value) {
            (None, Value::Object(o)) if o.get("lines").is_some_and(Value::is_array) => (Some("lines"), o.get("lines")),
            _ => (field, list),
        };
        let Some(items) = list.and_then(Value::as_array) else {
            // Not a list after all (an error the method reported as data): as it is.
            return Ok(value);
        };
        let total = items.len() as u64;
        let end = offset.saturating_add(limit).min(total);
        let page: Vec<Value> = items.iter().skip(offset as usize).take((end.saturating_sub(offset)) as usize).cloned().collect();
        let next = if end < total {
            let id = id.unwrap_or_else(|| self.keep(owner, tool, &made, &value));
            json!(format!("{id}.{end}.{limit}"))
        } else {
            Value::Null
        };
        Ok(match field {
            Some(f) => {
                let mut out = value.clone();
                out[f] = page.into();
                out["next_cursor"] = next;
                out["total"] = total.into();
                out
            }
            None => json!({"items": page, "next_cursor": next, "total": total}),
        })
    }
}

/// Runs one tool: the method's outcome (a failure is a tool error, not a protocol error).
/// `owner` is the client the call is for, whose snapshots its pages are.
pub fn run(backend: &dyn Backend, pages: &Pages, owner: &str, name: &str, args: &Value) -> Result<Value, String> {
    if let Some(param) = withheld(name).filter(|p| args.get(*p).is_some_and(|v| !v.is_null())) {
        return Err(withheld_refusal(name, param));
    }
    if name == VIEW_TOOL {
        let device = args.get("device").and_then(Value::as_str).unwrap_or("booted");
        let screen = backend.call("screen", &json!({"device": device}))?;
        return Ok(json!({"device": device, "screen": screen}));
    }
    if let Some(field) = paged(name)
        && ["limit", "cursor"].iter().any(|k| args.get(*k).is_some_and(|v| !v.is_null()))
    {
        return pages.page(backend, owner, name, field, args);
    }
    sim_api::as_client(owner, || backend.call(name, args))
}

/// A result as `structuredContent`: nothing is `{}`, an object is itself, anything else is itself
/// for the current revision and under `result` for the ones before it (which want an object).
fn structured(value: Value, era: Era) -> Value {
    match value {
        Value::Null => json!({}),
        v if v.is_object() || era == Era::Modern => v,
        v => json!({"result": v}),
    }
}

/// A method's outcome as a `CallToolResult`. A screenshot's PNG becomes an image block instead of
/// base64 in text; everything else is its JSON as text (`ok` for nothing), and as
/// `structuredContent` (what the tool's output schema describes).
pub fn result(name: &str, outcome: Result<Value, String>, era: Era) -> Value {
    result_with(name, outcome, era, short_text_enabled())
}

/// [`result`] with the short text for big results (`short_text`) decided by the caller.
pub fn result_with(name: &str, outcome: Result<Value, String>, era: Era, short_text: bool) -> Value {
    let value = match outcome {
        Ok(value) => value,
        Err(message) => {
            let detail = sim_core::error_detail::classify(&message).to_json(None);
            return json!({"content": [{"type": "text", "text": message}], "structuredContent": {"error": message, "error_detail": detail},
                "isError": true});
        }
    };
    if name == VIEW_TOOL {
        let (w, h) = (value["screen"]["width"].as_f64().unwrap_or(0.0), value["screen"]["height"].as_f64().unwrap_or(0.0));
        let text = format!(
            "Live view of {} ({w}×{h} px) opened; tap, swipe, type and press buttons in the view.",
            value["device"].as_str().unwrap_or("?")
        );
        return json!({"content": [{"type": "text", "text": text}], "structuredContent": value});
    }
    if name == "screenshot"
        && let Some((data, mime)) = screenshot_image(&value)
    {
        // The structure is everything but the bytes: the screen's size, and a shaped image's
        // format and size (#200).
        let meta: serde_json::Map<String, Value> =
            ["width", "height", "format", "image_width", "image_height", "path", "captured_ns", "others_acted"]
                .into_iter()
                .filter_map(|k| Some((k.to_owned(), value.get(k)?.clone())))
                .collect();
        let meta = Value::Object(meta);
        return json!({"content": [{"type": "image", "data": data, "mimeType": mime},
            {"type": "text", "text": meta.to_string()}], "structuredContent": meta});
    }
    if name == "recording_frame"
        && let Some((data, mime)) = screenshot_image(&value)
    {
        let meta: serde_json::Map<String, Value> =
            ["width", "height", "format", "image_width", "image_height", "t_ns", "requested_t_ns", "source", "display"]
                .into_iter()
                .filter_map(|k| Some((k.to_owned(), value.get(k)?.clone())))
                .collect();
        let meta = Value::Object(meta);
        return json!({"content": [{"type": "image", "data": data, "mimeType": mime},
            {"type": "text", "text": meta.to_string()}], "structuredContent": meta});
    }
    if name == "contrast_check" {
        return contrast_result(value);
    }
    // The picture of a frame (#5507) follows it as an image block.
    let mut value = value;
    if matches!(name, "observe" | "watch")
        && let Some(Value::String(png)) = value.get_mut("screenshot").and_then(Value::as_object_mut).and_then(|shot| shot.remove("png"))
    {
        let mut result = result_with(name, Ok(value), era, short_text);
        if let Some(content) = result["content"].as_array_mut() {
            content.push(json!({"type": "image", "data": png, "mimeType": "image/png"}));
        }
        return result;
    }
    // `wait_idle`'s still screen, when asked for, a thumbnail and `scene_render`'s picture are image
    // blocks too; the rest stays structure.
    if let (Some(png), true) = (value.get("png").and_then(Value::as_str), matches!(name, "wait_idle" | "thumbnail" | "scene_render")) {
        let mut meta = value.clone();
        meta.as_object_mut().map(|o| o.remove("png"));
        return json!({"content": [{"type": "image", "data": png, "mimeType": "image/png"},
            {"type": "text", "text": meta.to_string()}], "structuredContent": meta});
    }
    let text = if value.is_null() {
        "ok".to_owned()
    } else if let Some(summary) = (short_text && era == Era::Modern).then(|| summary_text(&value)).flatten() {
        summary
    } else {
        lifecycle_text(name, &value)
    };
    json!({"content": [{"type": "text", "text": text}], "structuredContent": structured(value, era)})
}

/// The environment variable that opts a server in to the short text for big results: `1` or `true`.
/// The MCP specification only says a server returning `structuredContent` SHOULD also return the
/// JSON as text, so a host may show the model nothing but `content`: the full text stays the default.
pub const SHORT_TEXT_ENV: &str = "SIMEE_MCP_SHORT_TEXT";

/// Whether [`SHORT_TEXT_ENV`] opts this process in (read once).
fn short_text_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var(SHORT_TEXT_ENV).is_ok_and(|v| matches!(v.trim(), "1" | "true")))
}

/// With the short text on, a result over this many bytes of JSON is sent to a current-revision client as structure only.
const SUMMARY_OVER: usize = 4096;

/// The one-line text of a result too big to send twice, for a server opted in to it. The text names
/// what `structuredContent` holds, and keeps every top-level scalar (`next_cursor`, `total`,
/// `truncated`, ids) so a page can be followed from the text alone: `ok: 1432 nodes, 3 windows;
/// full result in structuredContent`. `None` while the JSON fits in [`SUMMARY_OVER`].
fn summary_text(value: &Value) -> Option<String> {
    // Count first and serialize only past the cap's worth: a small result pays nothing here.
    if !exceeds(value, SUMMARY_OVER) {
        return None;
    }
    let mut parts = Vec::new();
    match value {
        Value::Array(items) => parts.push(format!("{} items", items.len())),
        Value::Object(fields) => {
            let nodes = count_nodes(value);
            if nodes > 0 {
                parts.push(format!("{nodes} nodes"));
            }
            for (key, v) in fields {
                if let Value::Array(items) = v
                    && !matches!(key.as_str(), "node" | "children")
                {
                    parts.push(format!("{} {key}", items.len()));
                }
            }
            for (key, v) in fields {
                if !v.is_array() && !v.is_object() {
                    parts.push(format!("{key}={v}"));
                }
            }
        }
        _ => {}
    }
    let counts = if parts.is_empty() { String::new() } else { format!(" {}", parts.join(", ")) };
    Some(format!("ok:{counts}; full result in structuredContent"))
}

/// Whether `value`'s JSON is longer than `limit` bytes, stopping as soon as it is.
pub(crate) fn exceeds(value: &Value, limit: usize) -> bool {
    struct Cap(usize);
    impl std::io::Write for Cap {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.checked_sub(buf.len()).ok_or_else(|| std::io::Error::other("over"))?;
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(Cap(limit), value).is_err()
}

/// The accessibility nodes under `value`: the objects in every `node` or `children` array, at any depth.
fn count_nodes(value: &Value) -> usize {
    match value {
        Value::Object(fields) => fields
            .iter()
            .map(|(k, v)| match (k.as_str(), v) {
                ("node" | "children", Value::Array(items)) => items.len() + items.iter().map(count_nodes).sum::<usize>(),
                _ => count_nodes(v),
            })
            .sum(),
        Value::Array(items) => items.iter().map(count_nodes).sum(),
        _ => 0,
    }
}

/// A screenshot result's inline image: its base64 and media type (`png`, or `jpeg` when asked for).
fn screenshot_image(value: &Value) -> Option<(&str, &'static str)> {
    [("png", "image/png"), ("jpeg", "image/jpeg")].into_iter().find_map(|(key, mime)| value.get(key)?.as_str().map(|d| (d, mime)))
}

/// A result's JSON as text. A lifecycle call's `admission` and `pacing` are in `structuredContent`
/// already, so the text keeps the rest and the verdict in a few words (`ok (admit)`): the same
/// numbers twice would double what every boot costs the agent's context.
fn lifecycle_text(name: &str, value: &Value) -> String {
    let verdict = value.get("admission").and_then(|a| a["verdict"].as_str());
    let (true, Some(verdict), Some(fields)) = (name != "admission_check", verdict, value.as_object()) else { return value.to_string() };
    let mut rest = fields.clone();
    rest.remove("admission");
    rest.remove("pacing");
    if rest.is_empty() { format!("ok ({verdict})") } else { format!("{} ({verdict})", Value::Object(rest)) }
}

/// `contrast_check`'s outcome: each annotated PNG (one, or one per appearance) becomes an image block
/// and the findings stay as JSON text and `structuredContent`, so a client never reads a megabyte of
/// base64 as text.
fn contrast_result(mut value: Value) -> Value {
    let mut images = Vec::new();
    let mut lift = |v: &mut Value, label: &str| {
        if let Some(png) = v.as_object_mut().and_then(|o| o.remove("png")).and_then(|p| p.as_str().map(str::to_owned)) {
            images.push(json!({"type": "image", "data": png, "mimeType": "image/png"}));
            v["image"] = json!(images.len() - 1);
            v["image_of"] = json!(label);
        }
    };
    lift(&mut value, "screen");
    if let Some(each) = value.get_mut("appearances").and_then(Value::as_object_mut) {
        for (mode, v) in each.iter_mut() {
            lift(v, mode);
        }
    }
    let mut content = vec![json!({"type": "text", "text": value.to_string()})];
    content.extend(images);
    json!({"content": content, "structuredContent": value})
}

/// The name of the toolset that has `tool` (`all` for one no set claims).
pub fn toolset_of(tool: &str) -> &'static str {
    group(tool).map_or("all", Group::name)
}

/// Whether a client served `toolsets` may turn `tool` on for itself.
pub fn may_turn_on(tool: &str, toolsets: &Toolsets) -> bool {
    toolsets.contains(SET_TOOL) && !toolsets.disabled(tool) && toolsets.limit().is_none_or(|l| l.contains(tool))
}

/// How a client turns `tool` on for itself, where it may.
pub fn turn_on_hint(tool: &str, toolsets: &Toolsets) -> String {
    if may_turn_on(tool, toolsets) { format!("Turn it on here with `{SET_TOOL}` {{\"tools\": [\"{tool}\"]}}. ") } else { String::new() }
}

/// The refusal of `tool`, which `toolsets` doesn't serve, naming the toolset that has it. A
/// resource that reads through a tool is refused the same way.
pub fn not_enabled(tool: &str, toolsets: &Toolsets) -> RpcError {
    let set = toolset_of(tool);
    // The server's own removal first: no policy can bring the tool back.
    if toolsets.disabled(tool) {
        return RpcError::invalid_params(format!(
            "Tool `{tool}` is disabled on this server: {DISABLED_TOOLS_ENV} (`simee mcp --disable-tools`) removes it. \
             Start it without `{tool}` there to serve it"
        ))
        .with_data(json!({"tool": tool, "toolset": set, "disabled": true}));
    }
    if let Some(limit) = toolsets.limit().filter(|l| !l.contains(tool)) {
        return RpcError::invalid_params(format!(
            "Tool `{tool}` isn't allowed for this client: it is in the `{set}` toolset, and this client's policy allows `{}`. \
             The operator changes it with `toolsets` in the policy file (`simee mcp --policy`, docs/mcp-safety.md)",
            limit.label()
        ))
        .with_data(json!({"tool": tool, "toolset": set, "allowed": limit.label()}));
    }
    if tool == SET_TOOL {
        return RpcError::invalid_params(format!(
            "Tool `{tool}` isn't available to a session-scoped token: `session_open` chose its toolsets (docs/mcp-safety.md)"
        ))
        .with_data(json!({"tool": tool, "scoped": true}));
    }
    RpcError::invalid_params(format!(
        "Tool `{tool}` isn't enabled on this server: it is in the `{set}` toolset, and this server serves `{}`. {}\
         Start it with {TOOLSETS_ENV}={},{set} (or all), or add just this tool with {TOOLS_ENV}={tool}",
        toolsets.label(),
        turn_on_hint(tool, toolsets),
        toolsets.label()
    ))
    .with_data(json!({"tool": tool, "toolset": set, "enabled": toolsets.label()}))
}

/// What a tool call needs from the request to decide how to run: its name and arguments, checked.
/// A tool this server doesn't serve is refused with the toolset that has it.
pub fn parse_call(params: &Value, toolsets: &Toolsets) -> Result<(String, Value), RpcError> {
    let name = params.get("name").and_then(Value::as_str).ok_or_else(|| RpcError::invalid_params("`name` is required"))?;
    if !exists(name) {
        return Err(RpcError::invalid_params(format!("Unknown tool: {name}")));
    }
    if !toolsets.contains(name) {
        return Err(not_enabled(name, toolsets));
    }
    let args = arguments(params)?;
    // `input: true` lets the viewer touch, type and press buttons: it needs the input tools served.
    if name == "stream_start" && args.get("input") == Some(&json!(true)) && !toolsets.contains("touch") {
        return Err(RpcError::invalid_params(format!(
            "`stream_start` with `input: true` lets viewers drive the device, which needs the `input` toolset, and this server serves `{}`. \
             Start it with {TOOLSETS_ENV}={},input (or all), or leave `input` off",
            toolsets.label(),
            toolsets.label()
        )));
    }
    Ok((name.to_owned(), args))
}

/// Whether this call should be a task for this client.
pub fn as_task(name: &str, ctx: &Ctx) -> bool {
    ctx.modern() && ctx.has_extension(crate::rpc::EXT_TASKS) && LONG_RUNNING.contains(&name)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_by_name;
