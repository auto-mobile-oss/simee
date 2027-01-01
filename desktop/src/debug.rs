//! The data behind the right sidebar's device panes (#662, [`crate::sidebar`]): iOS's controls
//! and switches, the log, the network (shaping, traffic, sockets, and the proxied connections the
//! Network pane's requests stream ([`crate::requests`]) is built from), storage, processes,
//! preferences and the memory tools ([`crate::data`]). Only the pane on screen loads
//! ([`Debug::pane`]): another pane, a closed sidebar or a hidden window asks for nothing. Every
//! operation goes through the same API methods the unix socket serves, run on a worker thread so
//! the UI never waits on the device or host tools.

use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, El, Icon, col, el, icon, row, text};
use serde_json::{Value, json};
use sim_api::{Session, call_method};
use sim_core::debug::CONTENT_SIZES;
use sim_core::platform::Platform;
use sim_debug::net::{Connection, Traffic};
use sim_debug::process::Process;
use sim_debug::storage::App;

use crate::icons;
use crate::sidebar::PaneId;
use crate::tools::Does;
use crate::{Action, State};

/// The lines of an Android device's guest log a window asks for: what it keeps on screen.
const TAIL_LINES: usize = 200;

/// How far back each follow read of an iOS device's log reaches when it has no cursor (a server
/// without `logs_watch` for iOS): the lines since the last read (an interval ago), with margin for a
/// slow read; [`crate::data::follow_log`] drops the shared ones.
const IOS_LOG_FOLLOW: &str = "15s";

/// Seconds between an iOS device's process list reads while its pane shows.
const PROC_POLL: f64 = 2.5;

/// How often the safe-area overlay asks an Android guest for its insets again while it shows,
/// seconds: a bar that grows (the status bar taking a cutout's height) shows within this.
pub const SAFE_AREA_REFRESH: f64 = 10.0;

/// What a finished job updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    CaState,
    /// `audio_state`: Android's mute is read from the device.
    Audio,
    Processes,
    /// The process list read again every few seconds while a pane shows it (iOS): not counted as
    /// busy, and a failure marks the list stale instead of reaching the status line.
    ProcPoll,
    Connections,
    Traffic,
    Containers,
    Logs,
    /// An Android device's guest log, read again every few seconds while a pane shows it: not
    /// counted as busy, and its failures aren't reported (the next read tries again).
    Tail,
    /// `safe_area` for the dev overlays' safe area (#190), on the slow lane (an adb `dumpsys`):
    /// not counted as busy, failures not reported (the overlay keeps the model).
    SafeArea,
    NetState,
    Flows,
    /// One proxied request's bodies (`network_flows {seq}`), for the row selected.
    Bodies(u64),
    /// `apps`, for the Preferences pane's picker.
    Apps,
    /// `prefs_read` of the chosen app.
    Prefs,
    /// `prefs_watch`'s changes since the cursor.
    PrefsWatch,
    /// `prefs_watch {stop: true}`: a feed the pane is done with, released; its answer is ignored.
    PrefsStop,
    /// `prefs_stores` of the chosen app.
    PrefsStores,
    /// `prefs_write` (false) or `prefs_delete` (true): its answer says what the app sees.
    PrefsChange(bool),
    /// A memory tool's answer.
    Mem,
    /// `mem_artifacts`: the dumps and reports kept for the device.
    MemArtifacts,
    /// `certs`: the device's trusted CAs.
    Certs,
    /// `failures_watch`: the crashes and ANRs since the device's cursor, for the Failures pane.
    Failures,
    /// A follow read of the Failures page (`failures_watch` from the cursor, or iOS's
    /// `crash_reports` again): quiet like the log tail, never in `busy`. Applied as
    /// [`Tag::Failures`].
    FailuresPoll,
    /// `watch`: the device's accessibility tree and its feed, for the Accessibility pane (#671,
    /// #4019).
    Observe,
    /// `watch` from the feed's cursor: a follow poll of the Accessibility pane, quiet like the
    /// log tail (never in `busy`, so the header doesn't blink at every poll). Applied as
    /// [`Tag::Observe`].
    ObservePoll,
    /// `watch {stop: true}`: a feed the pane is done with, released; its answer is ignored.
    ObserveStop,
    /// `accessibility`: whether the platform's screen reader is on, read or set (#673).
    Reader,
    /// `screen_reader_nav`: a move of its focus.
    ReaderMove,
    /// `cert_install` or `cert_remove`: the Certificates pane reports it.
    CertChange,
    RecordStarted,
    /// `camera_sources`: the catalog and the host camera permission.
    CameraSources,
    /// `camera_links` for the device.
    CameraLinks,
    /// `camera_links` with no device: every device's, for the Camera sources page.
    CameraAllLinks,
    /// `camera_link` or `camera_unlink`: the answer carries the device's links.
    CameraDone,
    /// `network_har`: the file written, for the status line.
    Har,
    /// `network_replay` of one proxied request (its seq), for the detail's Replay Result.
    Replay(u64),
    /// `network_mocks`: the mock rules for the Network pane's editor.
    Mocks,
    /// `network_mock`: the rules the editor set.
    MockSet,
    /// `network_paused`: what the device's breakpoints hold, for the Network pane (#709).
    Paused,
    /// `network_release`: a held request or response let go.
    Release,
    /// `network_breakpoints`: the rules the breakpoint editor set (#1866).
    BreakpointSet,
    /// `recordings`: the Recordings pane's list. Host-wide, so it names no device.
    Recordings,
    /// `recording {id, reveal}`: the name of the recording to rename, as it was recorded.
    RecordingName,
    /// A `db_*` call of the Database pane ([`crate::database`]): the pane keeps which one is newest.
    Db(crate::database::Kind),
    /// A command; the label goes to the status line.
    Done(&'static str),
}

/// A panel interaction, queued by handlers and performed in `poll`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DebugAction {
    /// The sidebar's pane on screen, or none (closed, hidden): its data loads.
    Showing(Option<PaneId>),
    Reload,
    /// Calls an API method for the selected device, then reloads `then` if given.
    Api {
        label: &'static str,
        method: &'static str,
        params: Value,
        then: Option<Tag>,
    },
    ToggleOverlay(u32),
    ToggleContrast,
    ToggleHardwareKeyboard,
    ToggleIsland,
    ToggleMute,
    ToggleRecording,
    TextSize(i32),
    Logs(&'static str),
    Reveal(String),
    /// The Preferences pane's app.
    PrefsApp(String),
    /// Pins an app for the Preferences, Database and Memory panes (the picker's row).
    PickApp(String),
    /// Back to following the app in front.
    Follow,
    /// Opens or closes the app picker.
    TogglePicker,
    /// Writes one key, then reads the app's stores again.
    PrefsWrite {
        store: String,
        key: String,
        ty: String,
        value: Value,
    },
    /// Writes the key (or the leaf in its tree) being edited, from its field.
    PrefsCommit,
    /// Removes one key (once the confirmation sheet said yes), then reads the stores again.
    PrefsDelete {
        store: String,
        key: String,
    },
    /// Writes the add form's new key.
    PrefsAdd,
    /// Runs a memory tool on a process (iOS).
    Mem(crate::data::Tool, i32),
    /// The Camera pane's controls ([`crate::camera_tool::Op`]).
    Camera(crate::camera_tool::Op),
    /// Writes the device's proxied requests to a HAR file on the Desktop (`network_har`, #710).
    ExportHar,
    /// Installs the certificate in the file the Certificates pane names.
    CertInstall,
    /// Stops trusting the CA with this SHA-256 (its Remove pressed twice).
    CertRemove(String),
    /// Sends a Network requests row's captured request again (`network_replay`, #648), once the
    /// person said yes to a method that isn't safe to repeat.
    Replay(u64),
    /// Sets the device's mock rules (`network_mock`, #708) once the person said yes: it changes what
    /// the device's apps are answered.
    MockSet(Vec<Value>, Vec<Value>),
    /// Sets the device's breakpoints (`network_breakpoints`, #1866) once the person said yes: it
    /// lets go of what is held and closes the device's open connections.
    BreakpointSet(Vec<Value>),
    /// A change from the Recordings pane ([`crate::recordings::Op`]); host-wide, so it needs no device.
    Recordings(crate::recordings::Op),
    /// A press in the Database pane ([`crate::database::Op`]).
    Db(crate::database::Op),
    /// A press in the Accessibility pane's screen reader controls ([`crate::reader_controls::Op`]).
    Reader(crate::reader_controls::Op),
}

/// Everything the device panes show.
#[derive(Default)]
pub struct Debug {
    /// The sidebar's pane on screen, whose data loads; none while the sidebar is closed.
    pub pane: Option<PaneId>,
    /// The host page in the stage's place (#1348, #1372), whose data loads too, whatever device
    /// is selected or none ([`Debug::set_page`]).
    pub page: Option<PaneId>,
    /// The Network pane's request rows ([`crate::requests`]).
    pub requests: crate::requests::Stream,
    /// When the Network pane next lists, in the window's clock.
    next_stream: f64,
    /// When an iOS device's Logs pane next follows its log, and when its Processes or Memory pane
    /// next reads the process list (the window's clock); `None` until the pane's first check.
    ios_log_next: Option<f64>,
    proc_next: Option<f64>,
    /// Where the iOS log's follow stands: `logs_watch`'s cursor, taken before the pane's first read
    /// so that no line falls between the two. `None` follows by a window instead.
    ios_cursor: Option<String>,
    /// The window's clock at the latest [`Debug::due`], and when the process list was last read
    /// (in it), for the "read N s ago" the list shows when it can't be live.
    clock: f64,
    proc_read: Option<f64>,
    /// The clock when the process read out now was asked for.
    proc_sent: f64,
    /// Process reads submitted and not yet back: no more are asked for meanwhile.
    proc_pending: usize,
    /// The last timed process read failed: the list shown is older than it looks.
    pub proc_stale: bool,
    /// A pane's read found an Android device adb doesn't have online yet (it is booting or
    /// restarting, #821): the pane on screen reloads at the time this holds, set by the next
    /// [`Debug::due`], with nothing on the status line meanwhile.
    retry: Option<Option<f64>>,
    /// How many times in a row [`Debug::retry_due`] has reloaded for a device not online yet;
    /// at [`MAX_RETRIES`] the next such error is shown, so an adb that stays offline isn't
    /// retried forever. A reload by hand or a new device starts again at 0.
    retries: u32,
    /// Each device's choice of app for the Preferences, Database and Memory panes
    /// ([`crate::app_follow`]): the app in front, or the one the person pinned.
    pub follows: std::collections::HashMap<String, crate::app_follow::Follow>,
    /// The panes' app picker: the search box while it is open.
    pub app_search: rune::TextEdit,
    pub app_picker: bool,
    /// The Preferences pane ([`crate::prefs_pane`]).
    pub prefs: crate::prefs_pane::Prefs,
    /// The Database pane ([`crate::database`]).
    pub db: crate::database::Db,
    /// The Memory pane's last tool run.
    pub mem: crate::data::Memory,
    /// The Camera pane: catalog, links and previews ([`crate::camera_tool`]).
    pub camera: crate::camera_tool::Model,
    /// The Certificates pane ([`crate::data`]).
    pub certs: crate::data::Certs,
    /// The Failures pane ([`crate::failures_pane`]): every watched device's failures, grouped.
    pub failures: crate::failures_pane::FailuresPane,
    /// The Accessibility pane ([`crate::a11y_pane`]): the stage device's tree, search and Pick.
    pub a11y: crate::a11y_pane::Inspector,
    /// Its screen reader controls ([`crate::reader_controls`]).
    pub reader: crate::reader_controls::ReaderControls,
    /// The Navigation page ([`crate::nav_pane`]): the app's screens and transitions.
    pub nav: crate::nav_pane::NavPane,
    /// The Failures page's feed: the device it follows and its cursor ([`crate::failures_pane::Follow`]).
    failures_follow: crate::failures_pane::Follow,
    /// The Recordings pane ([`crate::recordings`]).
    pub recordings: crate::recordings::Model,
    /// `connections` listings submitted and not yet back: the stream asks for no more meanwhile.
    sockets_pending: usize,
    /// The safe area an Android guest's window manager last reported, for the dev overlays (#190):
    /// the device and the `safe_area` answer ([`Debug::want_safe_area`]).
    pub safe_area: Option<(String, sim_core::safe_area::SafeArea)>,
    /// What `safe_area` was last asked for (device, the screen's turn, when) and whether it is
    /// still out: one at a time, again when the device or turn changes or it is
    /// [`SAFE_AREA_REFRESH`] seconds old.
    safe_area_asked: Option<(String, sim_core::rotation::Rotation, f64)>,
    safe_area_pending: bool,
    /// The device the listings are for, and whether it's an Android device: Android has no
    /// overlays, its `logs` are the guest's console and logcat (a stream, read every
    /// [`crate::requests::INTERVAL`] seconds while a pane shows it), and its shaping and storage
    /// rows have no proxy, push or Finder.
    pub for_udid: Option<String>,
    pub android: bool,
    pub overlays: Vec<(u32, bool)>,
    pub contrast: bool,
    pub hardware_keyboard: bool,
    pub island_hidden: bool,
    pub muted: bool,
    /// The running recording's capture id and file.
    pub recording: Option<(String, String)>,
    pub text_size: i32,
    pub processes: Vec<Process>,
    pub connections: Vec<Connection>,
    pub traffic: Vec<Traffic>,
    pub containers: Vec<App>,
    /// The Logs pane: its lines, find box, wrap and highlight rules ([`crate::logs`]).
    pub log_view: crate::logs::LogView,
    /// `network_state`: profile, proxy port, injection.
    pub net_state: Value,
    /// What turning HTTPS inspection on was refused with when the image has no root shell (#873):
    /// shown beside a chip that retries with `trust: "manual"`. Kept with the device id it came
    /// from; cleared when inspection turns on or off from here or the device changes.
    pub inspect_refusal: Option<(String, String)>,
    pub flows: Vec<sim_netshape::proxy::Flow>,
    pub busy: usize,
    /// Each device's contrast, keyboard and mute switches as last set from here, for the devices
    /// the panel has moved away from (the window holds one device's at a time in the fields).
    toggles: Vec<(String, [bool; 3])>,
    pub data_path: Option<String>,
    worker: Option<Worker>,
    /// The number the next submitted job gets; results are applied in this order per tag.
    seq: u64,
    /// Per tag, the number of the newest result applied: an older one finishing later (a slow
    /// listing that started before a command's quick reload) is dropped, never shown.
    applied: Vec<(Tag, u64)>,
}

/// A finished job: its tag, the number it was submitted under, its device, its app (`bundle_id`,
/// if it named one) and its answer.
type Finished = (Tag, u64, String, Option<String>, Result<Value, String>);

/// Finished jobs waiting for `poll`.
type Results = Arc<Mutex<Vec<Finished>>>;

type Jobs = mpsc::Sender<(Tag, u64, &'static str, Value)>;

/// How many times in a row a pane reads again for a device adb doesn't have online yet (every
/// [`crate::requests::INTERVAL`], so 30 s) before the error is shown.
const MAX_RETRIES: u32 = 15;

/// Three lanes, each a thread with its own API session, so a slow listing (container sizes,
/// `nettop`, a log query) never holds up a toggle, and a long tool run never holds up a listing:
/// commands and the reloads that must follow them go on `quick`, the panes' listings on `slow`,
/// and the memory tools (`mem_leaks` and `mem_heap` can run for up to 2 minutes) on `tools`.
/// Each lane keeps its own order.
struct Worker {
    quick: Jobs,
    slow: Jobs,
    tools: Jobs,
    results: Results,
}

/// Whether `error` is adb saying the device isn't online yet: offline, not listed or still
/// connecting, as it is while an emulator boots or restarts (#821). An unauthorized device or
/// any other failure is a real error.
fn adb_not_ready(error: &str) -> bool {
    let e = error.to_ascii_lowercase();
    e.contains("device offline")
        || e.contains("no devices/emulators found")
        || e.contains("device still connecting")
        || (e.contains("device '") && e.contains("' not found"))
}

/// Which lane a job goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    Quick,
    Slow,
    /// Long tool runs, pressed by hand and never polled.
    Tools,
}

impl Tag {
    /// What a failed result is called on the status line: a command's label, or the pane whose
    /// read failed, in the words the window shows (never the variant's name, #821).
    fn label(self) -> &'static str {
        match self {
            Tag::Done(label) => label,
            Tag::CaState | Tag::Audio => "Tools",
            Tag::Processes | Tag::ProcPoll => "Processes",
            Tag::Connections | Tag::Traffic | Tag::NetState | Tag::Flows | Tag::Bodies(_) => "Network",
            Tag::Har => "HAR export",
            Tag::Containers => "Storage",
            Tag::Logs | Tag::Tail => "Logs",
            Tag::SafeArea => "Safe area",
            Tag::Apps | Tag::Prefs | Tag::PrefsWatch | Tag::PrefsStop | Tag::PrefsStores | Tag::PrefsChange(_) => "Preferences",
            Tag::Mem | Tag::MemArtifacts => "Memory",
            Tag::Certs | Tag::CertChange => "Certificates",
            Tag::Failures | Tag::FailuresPoll => "Failures",
            Tag::Observe | Tag::ObservePoll | Tag::ObserveStop => "Accessibility",
            Tag::Reader | Tag::ReaderMove => "Screen reader",
            Tag::CameraSources | Tag::CameraLinks | Tag::CameraDone => "Camera",
            Tag::CameraAllLinks => "Camera sources",
            Tag::RecordStarted => "recording",
            Tag::Replay(_) => "Replay",
            Tag::Mocks | Tag::MockSet => "Network mocks",
            Tag::Paused | Tag::Release => "Paused requests",
            Tag::BreakpointSet => "Breakpoints",
            Tag::Recordings | Tag::RecordingName => "Recordings",
            Tag::Db(_) => "Database",
        }
    }

    /// Commands (and the cheap overlay state) are quick; listings are slow; memory tools have a
    /// lane of their own.
    fn lane(self) -> Lane {
        match self {
            Tag::CaState
            | Tag::Audio
            | Tag::RecordStarted
            | Tag::Har
            | Tag::Mocks
            | Tag::MockSet
            | Tag::Paused
            | Tag::Release
            | Tag::BreakpointSet
            | Tag::Recordings
            | Tag::RecordingName
            | Tag::Done(_)
            | Tag::PrefsWatch
            | Tag::PrefsStop
            | Tag::ObserveStop
            | Tag::PrefsChange(_)
            | Tag::Bodies(_)
            | Tag::CameraLinks
            | Tag::CameraAllLinks
            | Tag::CameraDone
            | Tag::MemArtifacts
            | Tag::CertChange => Lane::Quick,
            // A replay waits on a server (up to 30 s): never in front of the quick commands.
            // Nor a screen reader's move, waited for up to 2 s after a read that may start the reader.
            Tag::Mem | Tag::Replay(_) | Tag::ReaderMove => Lane::Tools,
            Tag::Processes
            | Tag::ProcPoll
            | Tag::Connections
            | Tag::Traffic
            | Tag::Containers
            | Tag::Logs
            | Tag::Tail
            // An adb `dumpsys` each (up to adb's query deadline): never in front of commands.
            | Tag::SafeArea
            | Tag::NetState
            | Tag::Flows
            | Tag::Apps
            | Tag::Prefs
            | Tag::PrefsStores
            | Tag::CameraSources
            | Tag::Certs
            | Tag::Failures
            | Tag::FailuresPoll
            // An Android read is a UiAutomation round trip; iOS's first read loads a framework.
            | Tag::Observe
            | Tag::ObservePoll
            | Tag::Reader
            // Every `db_*` call, a write included: Android's are adb round trips, and one lane
            // keeps a write ahead of the reads that follow it.
            | Tag::Db(_) => Lane::Slow,
        }
    }
}

/// [`call_method`], with an iOS `crash_reports` answer's files read here, on the worker.
fn call_reading(session: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
    let answer = call_method(session, method, params)?;
    Ok(if method == "crash_reports" { crate::failures_pane::read_reports(answer) } else { answer })
}

pub(crate) type Call = fn(&mut Session, &str, &Value) -> Result<Value, String>;

fn spawn_lane(name: &str, call: Call, results: Results, waker: rune::Waker) -> Option<Jobs> {
    let (tx, rx) = mpsc::channel::<(Tag, u64, &'static str, Value)>();
    let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
        let mut session = Session::default();
        for (tag, seq, method, params) in rx {
            let device = params["device"].as_str().unwrap_or_default().to_owned();
            let app = params["bundle_id"].as_str().map(str::to_owned);
            let result = crate::recordings::call(&mut |p| call(&mut session, method, p), method, &params);
            if let Ok(mut r) = results.lock() {
                r.push((tag, seq, device, app, result));
            }
            waker();
        }
    });
    spawned.ok().map(|_| tx)
}

impl Debug {
    /// Starts the worker threads (not in headless scenes).
    pub fn start(&mut self, waker: rune::Waker) {
        self.start_with(waker, call_reading);
    }

    pub(crate) fn start_with(&mut self, waker: rune::Waker, call: Call) {
        self.requests.connect_images(waker.clone());
        let results: Results = Arc::default();
        let quick = spawn_lane("simee-debug", call, results.clone(), waker.clone());
        let slow = spawn_lane("simee-debug-lists", call, results.clone(), waker.clone());
        let camera_waker = waker.clone();
        let tools = spawn_lane("simee-debug-tools", call, results.clone(), waker);
        if let (Some(quick), Some(slow), Some(tools)) = (quick, slow, tools) {
            self.worker = Some(Worker { quick, slow, tools, results });
            self.text_size = 3;
            self.camera.start(camera_waker);
            self.requests.utc_offset = crate::requests::host_utc_offset();
        }
    }

    /// Asks an Android guest for its safe area while the overlay shows it on screen turned by
    /// `turn` (`now` in the window's clock): once per device and turn, again every
    /// [`SAFE_AREA_REFRESH`] seconds, never two at a time.
    pub fn want_safe_area(&mut self, udid: &str, turn: sim_core::rotation::Rotation, now: f64) {
        if self.worker.is_none() || !self.safe_area_due(udid, turn, now) {
            return;
        }
        self.safe_area_asked = Some((udid.to_owned(), turn, now));
        self.submit(udid, Tag::SafeArea, "safe_area", json!({}));
    }

    /// Whether [`Debug::want_safe_area`] asks now: none out, and the last ask was for another
    /// device or turn, or is [`SAFE_AREA_REFRESH`] seconds old.
    pub(crate) fn safe_area_due(&self, udid: &str, turn: sim_core::rotation::Rotation, now: f64) -> bool {
        let fresh = self.safe_area_asked.as_ref().is_some_and(|(u, r, at)| u == udid && *r == turn && now - at < SAFE_AREA_REFRESH);
        !self.safe_area_pending && !fresh
    }

    #[cfg(test)]
    pub(crate) fn asked_safe_area(&mut self, udid: &str, turn: sim_core::rotation::Rotation, now: f64, pending: bool) {
        self.safe_area_asked = Some((udid.to_owned(), turn, now));
        self.safe_area_pending = pending;
    }

    fn submit(&mut self, udid: &str, tag: Tag, method: &'static str, params: Value) {
        self.try_submit(udid, tag, method, params);
    }

    /// Queues a job for the device on its tag's lane; whether it went on the lane.
    fn try_submit(&mut self, udid: &str, tag: Tag, method: &'static str, mut params: Value) -> bool {
        params["device"] = json!(udid);
        self.try_enqueue(tag.lane(), tag, method, params)
    }

    fn submit_on(&mut self, lane: Lane, udid: &str, tag: Tag, method: &'static str, mut params: Value) {
        params["device"] = json!(udid);
        self.enqueue(lane, tag, method, params);
    }

    /// A job that is the host's, not a device's (the recordings): no `device` goes with it, and its
    /// answer is applied whichever device the panes show.
    fn submit_host(&mut self, tag: Tag, method: &'static str, params: Value) {
        self.enqueue(tag.lane(), tag, method, params);
    }

    fn enqueue(&mut self, lane: Lane, tag: Tag, method: &'static str, params: Value) {
        self.try_enqueue(lane, tag, method, params);
    }

    /// Queues a job; whether it went on the lane (no worker, or a worker gone: it didn't).
    fn try_enqueue(&mut self, lane: Lane, tag: Tag, method: &'static str, params: Value) -> bool {
        let Some(w) = &self.worker else { return false };
        let jobs = match lane {
            Lane::Quick => &w.quick,
            Lane::Slow => &w.slow,
            Lane::Tools => &w.tools,
        };
        self.seq += 1;
        if jobs.send((tag, self.seq, method, params)).is_ok() {
            if tag == Tag::Tail {
                self.log_view.tail_pending += 1;
            } else if tag == Tag::ProcPoll {
                self.proc_pending += 1;
            } else if tag == Tag::ObservePoll || tag == Tag::FailuresPoll {
                // Counted by `a11y.out` and the Failures feed's `out`, not `busy`.
            } else if tag == Tag::SafeArea {
                self.safe_area_pending = true;
            } else {
                self.busy += 1;
            }
            if tag == Tag::Connections {
                self.sockets_pending += 1;
            }
            return true;
        }
        false
    }

    /// Whether a result of `tag` submitted as `seq` is newer than the last one applied (and, if
    /// so, records it as applied). Commands' own results are always reported.
    fn newest(&mut self, tag: Tag, seq: u64) -> bool {
        if matches!(tag, Tag::Done(_) | Tag::CameraDone) {
            return true;
        }
        match self.applied.iter_mut().find(|(t, _)| *t == tag) {
            Some((_, last)) if *last > seq => false,
            Some((_, last)) => {
                *last = seq;
                true
            }
            None => {
                self.applied.push((tag, seq));
                true
            }
        }
    }

    /// Points the listings at `udid` (`android` or not): another device's are cleared, so the
    /// views never show one device's rows under another's name.
    pub fn aim(&mut self, udid: &str, android: bool) {
        if self.for_udid.as_deref() != Some(udid) {
            // The old device's live feed is let go now, not after its 5 idle minutes.
            self.release_prefs();
            self.release_a11y();
            if let Some(old) = self.for_udid.replace(udid.to_owned()) {
                let now = [self.contrast, self.hardware_keyboard, self.muted];
                match self.toggles.iter_mut().find(|(u, _)| *u == old) {
                    Some((_, t)) => *t = now,
                    None => self.toggles.push((old, now)),
                }
            }
            let [contrast, keyboard, muted] = self.toggles.iter().find(|(u, _)| u == udid).map_or([false; 3], |(_, t)| *t);
            (self.contrast, self.hardware_keyboard, self.muted) = (contrast, keyboard, muted);
            self.processes.clear();
            self.connections.clear();
            self.traffic.clear();
            self.containers.clear();
            self.log_view.logs.clear();
            self.log_view.held = false;
            self.log_view.log_on = false;
            self.ios_log_next = None;
            self.ios_cursor = None;
            self.proc_next = None;
            self.proc_stale = false;
            self.proc_read = None;
            self.flows.clear();
            self.requests.clear();
            self.prefs.clear();
            self.db.clear();
            self.camera.aim();
            self.mem = crate::data::Memory::default();
            self.certs.clear();
            self.a11y.clear();
            self.reader = Default::default();
            self.net_state = Value::Null;
            self.inspect_refusal = None;
            self.retry = None;
            self.retries = 0;
        }
        self.android = android;
    }

    /// Loads what the pane on screen shows; nothing while no pane is.
    pub fn reload(&mut self, udid: &str) {
        self.retries = 0;
        self.load(udid);
    }

    /// [`Debug::reload`] without starting the retry count over.
    fn load(&mut self, udid: &str) {
        // This is the retry a not-ready device was waiting for.
        self.retry = None;
        if self.page == Some(PaneId::Failures) {
            self.load_failures(udid);
        }
        let Some(pane) = self.pane else { return };
        match pane {
            PaneId::Tools if !self.android => self.submit(udid, Tag::CaState, "ca_debug_state", json!({})),
            PaneId::Tools => self.submit(udid, Tag::Audio, "audio_state", json!({})),
            PaneId::Logs if self.android => self.read_log(udid),
            PaneId::Logs => {
                // The read that starts the kept stream; the pane follows it ([`Debug::due`]).
                self.ios_log_next = None;
                // The cursor first (the feed starts the stream), then the last 30 s: the lines
                // both hold are dropped when the follow joins them.
                self.ios_cursor = None;
                self.submit(udid, Tag::Tail, "logs_watch", json!({}));
                self.submit(udid, Tag::Logs, "logs", json!({"last": "30s", "stream": true}));
            }
            PaneId::Network => {
                self.submit(udid, Tag::NetState, "network_state", json!({}));
                self.submit(udid, Tag::Traffic, "traffic", json!({}));
                self.list_requests(udid);
            }
            PaneId::Storage => self.submit(udid, Tag::Containers, "containers", json!({"sizes": true})),
            PaneId::Processes => {
                self.proc_next = None;
                self.submit(udid, Tag::Processes, "processes", json!({}));
            }
            PaneId::Memory => {
                self.proc_next = None;
                self.submit(udid, Tag::Processes, "processes", json!({}));
                self.submit(udid, Tag::MemArtifacts, "mem_artifacts", json!({"device": udid}));
                // The app in front, measured at once; Leaks and Heap wait for a press. Android's
                // `mem_vmmap` reads /proc/<pid>/smaps, which needs root, so there it waits for a press too.
                if !self.android && !self.sync_app(udid, false) {
                    self.read_footprint(udid);
                }
            }
            PaneId::Preferences => {
                // A reload is the user's retry: the feed tries again at once.
                self.prefs.failures = 0;
                self.prefs.last_watch = None;
                self.submit(udid, Tag::Apps, "apps", json!({}));
                if !self.sync_app(udid, false) {
                    self.list_prefs(udid);
                    self.read_prefs(udid);
                }
            }
            PaneId::Database => {
                self.submit(udid, Tag::Apps, "apps", json!({}));
                if !self.sync_app(udid, false) {
                    self.db.reload();
                    self.flush_db(udid);
                }
            }
            PaneId::Camera => self.reload_camera(udid),
            PaneId::Certificates => self.submit(udid, Tag::Certs, "certs", json!({})),
            PaneId::Recordings => self.list_recordings(),
            PaneId::CameraSources => self.reload_camera_host(),
            PaneId::Accessibility => {
                // A reload starts the feed over: the old one is let go, and the read joins again.
                self.release_a11y();
                // Reading only while a read is out: one that never reached a lane says so.
                self.a11y.reading = self.try_submit(udid, Tag::Observe, "watch", crate::a11y_pane::read_params());
                if self.a11y.reading {
                    self.a11y.following = true;
                    self.a11y.out = Some(self.seq);
                } else {
                    self.a11y.failed(udid, "the debug worker isn't running".into());
                }
                if self.reader.out == 0 && self.try_submit(udid, Tag::Reader, "accessibility", json!({})) {
                    self.reader.out = 1;
                }
            }
            // The Performance pane reads on its own worker ([`crate::perf_pane`]).
            // The Events pane reads the playing recording through its session ([`crate::events`]).
            PaneId::Tooling
            | PaneId::Performance
            | PaneId::Events
            | PaneId::Storyboard
            | PaneId::Health
            | PaneId::Failures
            | PaneId::Navigation => {}
        }
    }

    /// Reads the Failures page's feed for `udid`: the failures after that device's cursor, all of them
    /// the first time.
    fn load_failures(&mut self, udid: &str) {
        // The cursor first, then the list, on one lane in order: a crash filed between the two is
        // in the list or after the cursor, and the feed counts it once.
        self.failures_follow.open(udid, self.seq);
        self.failures.loading();
        self.submit(udid, Tag::Failures, "failures_watch", json!({}));
        self.submit(udid, Tag::Failures, "crash_reports", json!({}));
    }

    /// The Failures page's feed while it shows ([`Debug::due_host`]): it follows the device on the
    /// stage, so another device (or a read that failed) starts it over, and a poll goes out every
    /// few seconds, one at a time and quiet. Seconds until the next look.
    fn due_failures(&mut self, now: f64) -> Option<f64> {
        let udid = self.for_udid.clone()?;
        self.failures_follow.touch(now);
        if self.failures_follow.device() != Some(udid.as_str()) || self.failures_follow.restart_due(now) {
            self.load_failures(&udid);
            self.failures_follow.touch(now);
        }
        let (call, wait) = self.failures_follow.due(now);
        if let Some((method, params)) = call {
            self.submit(&udid, Tag::FailuresPoll, method, params);
            self.failures_follow.sent(self.seq);
        }
        Some(wait)
    }

    /// Reads the recordings again: the Recordings pane's listing, for every device on the host.
    fn list_recordings(&mut self) {
        self.submit_host(Tag::Recordings, "recordings", json!({}));
    }

    /// Reads the recorded name of `id`, whose listed one is shortened; its field opens when it comes.
    pub fn read_recorded_name(&mut self, id: &str) {
        self.recordings.naming = Some(id.to_owned());
        self.submit_host(Tag::RecordingName, "recording", json!({"id": id, "reveal": true}));
    }

    /// Reads the recordings again for the palette, which lists them by name wherever the window is.
    pub fn refresh_recordings(&mut self) {
        self.list_recordings();
    }

    /// The host's listings on screen, which need no device: the Recordings pane or page, and the
    /// Camera sources page or tab.
    pub fn load_host(&mut self) {
        let shown = |p: PaneId| self.pane == Some(p) || self.page == Some(p);
        let (recordings, sources) = (shown(PaneId::Recordings), shown(PaneId::CameraSources));
        if recordings {
            self.list_recordings();
        }
        if sources {
            self.reload_camera_host();
        }
    }

    /// The host page in the stage's place, `page` (none: no page, or the window is hidden). A
    /// page that opens loads at once, device or not; one that goes stops its captures.
    pub fn set_page(&mut self, page: Option<PaneId>) {
        if page == self.page {
            return;
        }
        self.page = page;
        // The Camera sources page lists with its first due refresh ([`Debug::due_host`]).
        if page == Some(PaneId::Recordings) {
            self.list_recordings();
        }
        if page == Some(PaneId::Failures)
            && let Some(udid) = self.for_udid.clone()
        {
            self.load_failures(&udid);
        }
        // Hiding the page ends the feed: no poll, and an answer still out is dropped.
        if page != Some(PaneId::Failures) {
            self.failures_follow.close();
        }
        if page != Some(PaneId::CameraSources) {
            self.camera.show(self.camera.showing(), false);
        }
    }

    /// A Recordings pane change, then the listing again behind it (same lane, so in order).
    pub fn recordings_do(&mut self, op: crate::recordings::Op) {
        let (label, method, params) = op.call();
        self.recordings.did(&op);
        self.submit_host(Tag::Done(label), method, params);
        self.list_recordings();
    }

    /// The Recordings pane reads again every couple of seconds while a recording is being written
    /// or transcoded, so its state and progress move; otherwise once, when it opens. Returns the
    /// seconds until the next read, for the window's wake.
    pub fn due_host(&mut self, now: f64) -> Option<f64> {
        self.worker.as_ref()?;
        let shown = |p: PaneId| self.pane == Some(p) || self.page == Some(p);
        let (recordings, sources) = (shown(PaneId::Recordings), shown(PaneId::CameraSources));
        let mut wake: Option<f64> = None;
        if self.page == Some(PaneId::Failures) {
            wake = self.due_failures(now);
        }
        if recordings && let Some((now_due, secs)) = self.recordings.due(now, self.busy == 0) {
            if now_due {
                self.list_recordings();
            }
            wake = Some(wake.map_or(secs, |w| w.min(secs)));
        }
        // The Camera sources page lists on opening, then every few seconds, with or without a
        // device; a prompt just answered lists again at once.
        if sources {
            let (answered, due) = (self.camera.answered(), self.camera.page_refresh_due(now));
            if answered || due {
                self.reload_camera_host();
            }
            let secs = self.camera.next_page_refresh_in(now);
            wake = Some(wake.map_or(secs, |w| w.min(secs)));
        }
        wake
    }

    /// The Camera pane's catalog and the device's links.
    fn reload_camera(&mut self, udid: &str) {
        self.submit_host(Tag::CameraSources, "camera_sources", json!({}));
        self.submit(udid, Tag::CameraLinks, "camera_links", json!({}));
    }

    /// The Camera sources page's catalog and every device's links: the host's, no device named.
    fn reload_camera_host(&mut self) {
        self.submit_host(Tag::CameraSources, "camera_sources", json!({}));
        self.submit_host(Tag::CameraAllLinks, "camera_links", json!({}));
    }

    /// A Camera control that is the host's ([`crate::camera_tool::Op::host`]): the permission and
    /// the catalog, with or without a device. Returns a status line for one that finishes at once.
    pub fn camera_host(&mut self, op: crate::camera_tool::Op) -> Option<String> {
        use crate::camera_tool::Op;
        match op {
            Op::Allow => self.camera.request_access(),
            Op::Reset(bundle_id) => self.camera.reset_and_ask(bundle_id),
            Op::OpenSettings => return Some(crate::camera_tool::open_settings()),
            Op::Refresh => self.reload_camera_host(),
            Op::Link { .. } | Op::Unlink(_) | Op::Retry => {}
        }
        None
    }

    /// The Camera pane's controls, each naming the selected device. A link or an unlink answers
    /// with the device's links; a failure is shown in the pane and the status line.
    fn camera_do(&mut self, udid: &str, op: crate::camera_tool::Op) -> Option<String> {
        use crate::camera_tool::Op;
        match op {
            Op::Link { facing, source } => {
                self.camera.error = None;
                self.camera.note = None;
                self.submit(udid, Tag::CameraDone, "camera_link", json!({"facing": facing.id(), "source": source}));
            }
            Op::Unlink(facing) => {
                self.camera.error = None;
                self.camera.note = None;
                self.submit(udid, Tag::CameraDone, "camera_unlink", json!({"facing": facing.id()}));
            }
            Op::Retry => self.reload_camera(udid),
            op => return self.camera_host(op),
        }
        None
    }

    /// The Camera pane's per-poll step, called on every poll of a window, with or without a
    /// device: `visible` is the window on screen (not hidden or minimized). The previews capture
    /// only while the pane is the one on screen ([`Debug::pane`]), the window visible and a
    /// device (`udid`) running; otherwise every camera is released.
    ///
    /// The Camera sources page (or its tab) captures the catalog's thumbnails while it shows in a
    /// visible window, device or not.
    pub fn camera_tick(&mut self, udid: Option<&str>, visible: bool) {
        // The Accessibility pane's feed (#4019) goes with the window's sight too.
        if !visible {
            self.release_a11y();
        }
        let page = visible && (self.page == Some(PaneId::CameraSources) || self.pane == Some(PaneId::CameraSources));
        self.camera.show(visible && udid.is_some() && self.pane == Some(PaneId::Camera), page);
    }

    /// Reads the Android device's guest log: the console's critical lines and logcat, streamed by
    /// the device's own `adb logcat` on this window's API lane (the stream stops by itself once
    /// nobody has read it for 30 seconds).
    fn read_log(&mut self, udid: &str) {
        self.submit(udid, Tag::Tail, "logs", json!({"stream": true, "last": "1d", "lines": TAIL_LINES}));
    }

    /// The Network pane's request rows: the sockets (with their bytes, the Size column) and the
    /// device's proxy log.
    fn list_requests(&mut self, udid: &str) {
        // Both platforms: the device's proxy (iOS's shaping proxy; on Android the one Inspect HTTPS
        // starts). With none, the listing fails and lists nothing. `reveal`: the person at the
        // desktop sees their own app's headers as sent (an MCP agent's listing has credentials
        // redacted unless confirmed).
        self.submit(udid, Tag::Flows, "network_flows", json!({"reveal": true}));
        // Android's lookups through emu's NAT come with the sockets (#651); iOS has none to ask for.
        let params = if self.android { json!({"bytes": true, "dns": true}) } else { json!({"bytes": true}) };
        self.submit(udid, Tag::Connections, "connections", params);
    }

    /// Lists the chosen app's preference stores (`prefs_stores`), if one is chosen.
    fn list_prefs(&mut self, udid: &str) {
        if let Some(app) = self.prefs.app.clone() {
            self.submit(udid, Tag::PrefsStores, "prefs_stores", json!({"bundle_id": app}));
        }
    }

    /// The device's choice of app for the app panes.
    pub fn follow(&self) -> Option<&crate::app_follow::Follow> {
        self.follows.get(self.for_udid.as_deref()?)
    }

    fn follow_mut(&mut self) -> Option<&mut crate::app_follow::Follow> {
        Some(self.follows.entry(self.for_udid.clone()?).or_default())
    }

    /// The app in front on the device the panes show changed (`None`: none is known). Returns
    /// whether a pane's app changed with it.
    pub fn front_changed(&mut self, front: Option<&str>) -> bool {
        let Some(udid) = self.for_udid.clone() else { return false };
        let Some(f) = self.follow_mut() else { return false };
        f.note_front(front);
        self.sync_app(&udid, true)
    }

    /// Whether work in the pane on screen holds it on its app: an edit or an add form in
    /// Preferences, a typed query, its result or a cell edit in Database. The app in front moves
    /// the pane only once it is done ([`Debug::front_changed`] runs on every foreground read).
    fn holds_app(&self) -> bool {
        match self.pane {
            Some(PaneId::Preferences) => self.prefs.editing.is_some() || self.prefs.adding.is_some(),
            Some(PaneId::Database) => {
                !self.db.query.text.trim().is_empty()
                    || matches!(self.db.view, Some(crate::database::View::Query { .. }))
                    || self.db.editing.is_some()
                    || self.db.reading()
            }
            _ => false,
        }
    }

    /// The pane on screen, as the one that follows an app.
    fn follow_pane(&self) -> Option<crate::app_follow::Pane> {
        use crate::app_follow::Pane;
        match self.pane? {
            PaneId::Preferences => Some(Pane::Prefs),
            PaneId::Database => Some(Pane::Db),
            PaneId::Memory => Some(Pane::Mem),
            _ => None,
        }
    }

    /// Points the pane on screen at the followed app, reading it afresh when that moved the pane.
    /// `auto`: the app in front moved it, not a press, so work in progress holds it.
    /// Returns whether it did.
    fn sync_app(&mut self, udid: &str, auto: bool) -> bool {
        let Some(pane) = self.follow_pane() else { return false };
        let Some(target) = self.follow().and_then(|f| f.target(pane).map(str::to_owned)) else { return false };
        if auto && self.holds_app() {
            return false;
        }
        match self.pane {
            Some(PaneId::Preferences) if self.prefs.app.as_deref() != Some(target.as_str()) => {
                self.release_prefs();
                self.prefs.pick(target);
                self.list_prefs(udid);
                self.read_prefs(udid);
            }
            Some(PaneId::Database) if self.db.app.as_deref() != Some(target.as_str()) => {
                self.db.perform(crate::database::Op::App(target));
                self.flush_db(udid);
            }
            // A Leaks or Heap run is minutes long and the person's: the footprint waits for it.
            Some(PaneId::Memory) if !self.android && self.mem.app.as_deref() != Some(target.as_str()) && !self.tool_running() => {
                self.mem.app = Some(target);
                self.mem.result = None;
                self.read_footprint(udid);
            }
            _ => return false,
        }
        true
    }

    /// Whether a memory tool the person pressed (not the footprint read) is out.
    fn tool_running(&self) -> bool {
        self.mem.running.is_some_and(|(_, pid)| pid != 0)
    }

    /// Measures the Memory pane's app: `mem_vmmap` reads its footprint without pausing it.
    fn read_footprint(&mut self, udid: &str) {
        if self.tool_running() {
            return;
        }
        let target = self.follow().and_then(|f| f.target(crate::app_follow::Pane::Mem).map(str::to_owned));
        let Some(app) = self.mem.app.clone().or(target) else { return };
        self.mem.app = Some(app.clone());
        self.mem.running = Some((crate::data::Tool::Regions, 0));
        self.mem.error = None;
        self.submit(udid, Tag::Mem, "mem_vmmap", json!({"bundle_id": app}));
    }

    /// Whether a Memory answer applies: a footprint read's only while it is the one wanted (the
    /// app is still the pane's), a tool's only while that tool run is the one out.
    fn mem_answer_applies(&self, app: Option<&str>) -> bool {
        match (self.mem.running, app) {
            (Some((_, 0)), Some(a)) => self.mem.app.as_deref() == Some(a),
            (Some((_, pid)), None) => pid != 0,
            _ => false,
        }
    }

    /// What a pane found for `app`: the followed app gives way to the last with data when it has none.
    fn found_data(&mut self, udid: &str, pane: crate::app_follow::Pane, app: &str, data: bool) {
        if let Some(f) = self.follow_mut() {
            f.found(pane, app, data);
        }
        self.sync_app(udid, true);
    }

    /// Reads the chosen app's preference stores, if one is chosen.
    fn read_prefs(&mut self, udid: &str) {
        if let Some(app) = self.prefs.app.clone() {
            self.submit(udid, Tag::Prefs, "prefs_read", json!({"bundle_id": app, "fresh": true}));
        }
    }

    /// Writes or deletes a key, then reads the stores again behind it on the same lane, so the
    /// pane shows what the app has now; the answer says whether the app sees it yet.
    fn prefs_change(&mut self, udid: &str, deleted: bool, method: &'static str, params: Value) {
        self.prefs.change = None;
        let app = params["bundle_id"].clone();
        self.submit(udid, Tag::PrefsChange(deleted), method, params);
        self.submit_on(Lane::Quick, udid, Tag::Prefs, "prefs_read", json!({"bundle_id": app, "fresh": true}));
    }

    /// Sends what the Database pane asked for, on the slow lane, telling it each submission.
    fn flush_db(&mut self, udid: &str) {
        for ask in self.db.take_asks() {
            // Marked sent only once it is on the lane: a call that never went can't hold the
            // next live check back.
            if self.try_submit(udid, Tag::Db(ask.kind), ask.method, ask.params.clone()) {
                self.db.sent(&ask, self.seq);
            }
        }
    }

    /// Lets the chosen app's live feed go (`prefs_watch {stop: true}`), on the device the panes
    /// show: the pane hid, its app changed or its device did. The next watch starts a new feed.
    fn release_prefs(&mut self) {
        // A watch still out is dropped when it lands ([`Debug::drain`]), so the next may go.
        self.prefs.watch = None;
        self.prefs.last_watch = None;
        let (Some(udid), Some(app), Some(cursor)) = (self.for_udid.clone(), self.prefs.app.clone(), self.prefs.cursor.take()) else {
            return;
        };
        self.stop_feed(&udid, &app, &cursor);
    }

    /// Lets the Accessibility pane's feed go (`watch {stop: true}`) and forgets it: the pane hid,
    /// its window did, the device changed or a reload starts over. The next read joins again.
    fn release_a11y(&mut self) {
        let Some(udid) = self.for_udid.clone() else { return };
        if let Some(cursor) = self.a11y.unfollow() {
            self.submit(&udid, Tag::ObserveStop, "watch", json!({"cursor": cursor, "stop": true}));
        }
    }

    fn stop_feed(&mut self, udid: &str, app: &str, cursor: &str) {
        self.submit(udid, Tag::PrefsStop, "prefs_watch", json!({"bundle_id": app, "cursor": cursor, "stop": true}));
    }

    /// The pane on screen, `pane` (none: the sidebar is closed or the window hidden). Leaving
    /// Preferences releases its feed.
    pub fn set_pane(&mut self, pane: Option<PaneId>) {
        if self.pane == Some(PaneId::Preferences) && pane != self.pane {
            self.release_prefs();
        }
        if self.pane == Some(PaneId::Accessibility) && pane != self.pane {
            self.release_a11y();
        }
        if pane != Some(PaneId::Camera) {
            self.camera.set_visible(false);
        }
        if self.pane == Some(PaneId::CameraSources) && pane != self.pane && self.page != Some(PaneId::CameraSources) {
            self.camera.show(self.camera.showing(), false);
        }
        self.pane = pane;
    }

    /// While a live pane is on screen (Network, an Android device's Logs or its Tools pane, whose
    /// last lines are the guest log's, or Preferences with an app chosen): whether its next listing
    /// is due at `now` (and, if so, asks for it); returns the seconds until the next one, for the
    /// window's wake. A listing still running holds the next one back. `None`: nothing streams, and
    /// no wake is asked for.
    pub fn due(&mut self, udid: &str, now: f64) -> Option<f64> {
        self.worker.as_ref()?;
        let retry = self.retry_due(udid, now);
        let pane = self.due_pane(udid, now);
        match (retry, pane) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Reloads the pane on screen once an interval has passed since a read found the device not
    /// online yet (#821); how long until then, while one is waiting.
    fn retry_due(&mut self, udid: &str, now: f64) -> Option<f64> {
        let at = *self.retry.as_mut()?.get_or_insert(now + crate::requests::INTERVAL);
        if now < at {
            return Some(at - now);
        }
        self.retries += 1;
        self.load(udid);
        None
    }

    /// The pane on screen's own periodic reads ([`Debug::due`]).
    fn due_pane(&mut self, udid: &str, now: f64) -> Option<f64> {
        self.clock = now;
        let log = self.android && matches!(self.pane, Some(PaneId::Logs | PaneId::Tools));
        if !log {
            self.log_view.log_on = false;
        }
        // A pane that isn't on screen reads nothing, and starts over when it shows again.
        let ios_log = !self.android && self.pane == Some(PaneId::Logs);
        let procs = !self.android && matches!(self.pane, Some(PaneId::Processes | PaneId::Memory));
        if !ios_log {
            self.ios_log_next = None;
            self.ios_cursor = None;
        }
        if !procs {
            self.proc_next = None;
        }
        match self.pane {
            // The unified log follows the device's kept stream: the pane's own read has started it,
            // and a short window every interval adds what came since ([`crate::data::follow_log`]).
            Some(PaneId::Logs) if ios_log => {
                let at = *self.ios_log_next.get_or_insert(now + crate::requests::INTERVAL);
                if now < at {
                    return Some(at - now);
                }
                if self.log_view.tail_pending == 0 {
                    match self.ios_cursor.clone() {
                        Some(cursor) => self.submit(udid, Tag::Tail, "logs_watch", json!({"cursor": cursor})),
                        None => self.submit(udid, Tag::Tail, "logs", json!({"last": IOS_LOG_FOLLOW, "stream": true})),
                    }
                }
                self.ios_log_next = Some(now + crate::requests::INTERVAL);
                Some(crate::requests::INTERVAL)
            }
            // The process list, read again every [`PROC_POLL`] seconds, one read at a time.
            Some(PaneId::Processes | PaneId::Memory) if procs => {
                let at = *self.proc_next.get_or_insert(now + PROC_POLL);
                if now < at {
                    return Some(at - now);
                }
                if self.proc_pending == 0 {
                    self.proc_sent = now;
                    self.submit(udid, Tag::ProcPoll, "processes", json!({}));
                }
                self.proc_next = Some(now + PROC_POLL);
                Some(PROC_POLL)
            }
            Some(PaneId::Logs | PaneId::Tools) if log => {
                if now >= self.next_stream || !self.log_view.log_on {
                    if self.log_view.tail_pending == 0 {
                        self.read_log(udid);
                    }
                    self.next_stream = now + crate::requests::INTERVAL;
                }
                self.log_view.log_on = true;
                Some((self.next_stream - now).max(0.0))
            }
            Some(PaneId::Network) => {
                // A selected request's bodies, as soon as it is selected.
                if let Some(seq) = self.requests.take_body_request() {
                    self.submit(udid, Tag::Bodies(seq), "network_flows", json!({"seq": seq, "reveal": true}));
                }
                // Run: the person at the desktop sees their own app's answer, credentials included.
                if let Some(seq) = self.requests.take_replay_request() {
                    self.submit(udid, Tag::Replay(seq), "network_replay", json!({"flow": seq, "reveal": true}));
                }
                if let Some((rules, expect)) = self.requests.mocks.take_set_request() {
                    self.submit(udid, Tag::MockSet, "network_mock", json!({"rules": rules, "expect": expect}));
                }
                if self.requests.mocks.take_list_request() {
                    self.submit(udid, Tag::Mocks, "network_mocks", json!({}));
                }
                // The breakpoint editor's changes and listing (#1866): `network_paused` answers with
                // the rules as well as what they hold, whether or not the proxy inspects.
                if let Some(rules) = self.requests.breakpoint_rules.take_set_request() {
                    self.submit(udid, Tag::BreakpointSet, "network_breakpoints", crate::breakpoint_rules::params(&rules));
                }
                let list_rules = self.requests.breakpoint_rules.take_list_request();
                // What breakpoints hold (#709): only an inspecting proxy holds anything.
                let inspecting = self.net_state["inspecting"] == true;
                if let Some((id, edit)) = self.requests.paused.take_release_request() {
                    let mut params = json!({"id": id});
                    if let Some(edit) = edit {
                        params["edit"] = edit;
                    }
                    self.submit(udid, Tag::Release, "network_release", params);
                }
                if !inspecting {
                    self.requests.paused.off();
                    if list_rules {
                        self.submit(udid, Tag::Paused, "network_paused", json!({}));
                    }
                } else if (self.requests.paused.take_list_request() || list_rules) && now < self.next_stream {
                    self.submit(udid, Tag::Paused, "network_paused", json!({}));
                }
                if now >= self.next_stream {
                    if inspecting {
                        self.submit(udid, Tag::Paused, "network_paused", json!({}));
                    }
                    if self.sockets_pending == 0 {
                        self.list_requests(udid);
                    }
                    self.next_stream = now + crate::requests::INTERVAL;
                }
                Some((self.next_stream - now).max(0.0))
            }
            // Lists on opening, then every few seconds (the previews themselves capture only
            // while the pane can be seen: [`Debug::camera_tick`]).
            Some(PaneId::Camera) => {
                let (answered, due) = (self.camera.answered(), self.camera.refresh_due(now));
                if answered || due {
                    self.reload_camera(udid);
                }
                Some(self.camera.next_refresh_in(now))
            }
            Some(PaneId::Preferences) => {
                let app = self.prefs.app.clone()?;
                // Every interval while it answers; after a failure, backing off (and Reload
                // retries at once), so a failing feed doesn't call every 2 s for as long as the
                // pane shows.
                let wait = self.prefs.backoff();
                let at = self.prefs.last_watch.map_or(now, |t| t + wait);
                if self.prefs.watch.is_some() || now < at {
                    return Some(if self.prefs.watch.is_some() { wait } else { at - now });
                }
                let mut p = json!({"bundle_id": app, "wait_ms": 0});
                if let Some(c) = &self.prefs.cursor {
                    p["cursor"] = json!(c);
                }
                self.prefs.last_watch = Some(now);
                self.submit(udid, Tag::PrefsWatch, "prefs_watch", p);
                self.prefs.watch = Some(self.seq);
                Some(wait)
            }
            // The tree follows the device's `watch` feed while the pane shows (#4019): a poll every
            // [`crate::a11y_pane::POLL`] seconds, one at a time. A failure stops it (Reload is the
            // retry); a feed that ended, or one let go while the window was hidden, joins again.
            Some(PaneId::Accessibility) => {
                if self.a11y.out.is_some() {
                    return Some(crate::a11y_pane::POLL);
                }
                if !self.a11y.following {
                    if self.a11y.error.is_none() {
                        self.load(udid);
                        return Some(crate::a11y_pane::POLL);
                    }
                    return None;
                }
                let at = self.a11y.last_poll.map_or(now, |t| t + crate::a11y_pane::POLL);
                if now < at {
                    return Some(at - now);
                }
                let params = match self.a11y.cursor.clone() {
                    Some(c) => crate::a11y_pane::poll_params(&c),
                    None => crate::a11y_pane::read_params(),
                };
                self.a11y.last_poll = Some(now);
                // A join is a read (the header says so); a poll of the cursor is quiet.
                let tag = if self.a11y.cursor.is_some() { Tag::ObservePoll } else { Tag::Observe };
                self.submit(udid, tag, "watch", params);
                self.a11y.out = Some(self.seq);
                Some(crate::a11y_pane::POLL)
            }
            // The rows shown, checked with `if_changed` at most once a second, one at a time.
            Some(PaneId::Database) => {
                let wait = self.db.due(now);
                self.flush_db(udid);
                wait
            }
            _ => None,
        }
    }

    /// Whether this window has read the shown device's network state and it says inspection is
    /// off: the one state an `on` request may start from.
    fn known_off(&self) -> bool {
        self.net_state.is_object() && self.net_state["inspecting"] == false
    }

    /// Performs one panel action; returns a status line for actions that finish immediately.
    pub fn perform(&mut self, udid: &str, action: DebugAction) -> Option<String> {
        match action {
            DebugAction::Showing(pane) => {
                self.set_pane(pane);
                self.reload(udid);
            }
            DebugAction::Reload => self.reload(udid),
            DebugAction::Recordings(op) => self.recordings_do(op),
            DebugAction::Db(op) => {
                if let crate::database::Op::App(app) = &op
                    && let Some(f) = self.follow_mut()
                {
                    f.pin(app);
                }
                self.db.perform(op);
                self.flush_db(udid);
            }
            DebugAction::Reader(op) => {
                let (method, params) = crate::reader_controls::ReaderControls::call(op, self.android);
                let tag = if matches!(op, crate::reader_controls::Op::Set(_)) { Tag::Reader } else { Tag::ReaderMove };
                if self.try_submit(udid, tag, method, params) {
                    self.reader.out += 1;
                }
            }
            DebugAction::Camera(op) => return self.camera_do(udid, op),
            DebugAction::Api { method: "network_inspect", params, .. } if params["on"] == true && !self.known_off() => {
                // The device's proxy is the user's to change: turn inspection on only from a
                // state this window has read for this device and that says it is off (#884).
                // Anything else (not read yet, or on already) changes nothing.
                return Some("HTTPS inspection: reading the device's state first".into());
            }
            DebugAction::Api { label, method, params, then } => {
                self.submit(udid, Tag::Done(label), method, params);
                if let Some(tag) = then {
                    let (method, params) = match tag {
                        Tag::Containers => ("containers", json!({"sizes": true})),
                        Tag::Processes => ("processes", json!({})),
                        Tag::NetState => ("network_state", json!({})),
                        Tag::Prefs => ("prefs_read", json!({"bundle_id": self.prefs.app.clone()?, "fresh": true})),
                        _ => ("ca_debug_state", json!({})),
                    };
                    // Behind the command it reloads after, on the same lane.
                    self.submit_on(Lane::Quick, udid, tag, method, params);
                }
            }
            DebugAction::ToggleOverlay(id) => {
                let on = !self.overlays.iter().any(|&(i, on)| i == id && on);
                self.submit(udid, Tag::Done("overlay"), "ca_debug", json!({"option": id.to_string(), "on": on}));
                self.submit(udid, Tag::CaState, "ca_debug_state", json!({}));
            }
            DebugAction::ToggleContrast => {
                self.contrast = !self.contrast;
                self.submit(udid, Tag::Done("contrast"), "increase_contrast", json!({"on": self.contrast}));
            }
            DebugAction::ToggleHardwareKeyboard => {
                self.hardware_keyboard = !self.hardware_keyboard;
                self.submit(udid, Tag::Done("hardware keyboard"), "hardware_keyboard", json!({"on": self.hardware_keyboard}));
            }
            DebugAction::ToggleIsland => {
                self.island_hidden = !self.island_hidden;
                self.submit(udid, Tag::Done("dynamic island"), "dynamic_island", json!({"suppressed": self.island_hidden}));
            }
            DebugAction::ToggleMute => {
                self.muted = !self.muted;
                self.submit(udid, Tag::Done("audio mute"), "audio_mute", json!({"on": self.muted}));
            }
            DebugAction::ToggleRecording => match self.recording.take() {
                Some((id, _)) => self.submit(udid, Tag::Done("recording saved"), "audio_capture_stop", json!({"capture_id": id})),
                None => {
                    let dir = std::env::var("HOME").map(|h| format!("{h}/Desktop")).unwrap_or_else(|_| "/tmp".into());
                    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                    let path = format!("{dir}/simee-audio-{secs}.wav");
                    self.recording = Some((String::new(), path.clone()));
                    self.submit(udid, Tag::RecordStarted, "audio_capture_start", json!({"path": path}));
                }
            },
            DebugAction::Replay(id) => self.requests.run(id),
            DebugAction::MockSet(rules, expect) => self.requests.mocks.apply(rules, expect),
            DebugAction::BreakpointSet(rules) => self.requests.breakpoint_rules.apply(rules),
            DebugAction::ExportHar => {
                let path = crate::requests::har_path(std::env::var_os("HOME").map(std::path::PathBuf::from), crate::requests::now_ms());
                self.submit(udid, Tag::Har, "network_har", json!({"path": path.to_string_lossy()}));
            }
            DebugAction::TextSize(delta) => {
                self.text_size = (self.text_size + delta).clamp(0, CONTENT_SIZES.len() as i32 - 1);
                self.submit(udid, Tag::Done("text size"), "content_size", json!({"size": self.text_size.to_string()}));
            }
            DebugAction::Logs(last) => self.submit(udid, Tag::Logs, "logs", json!({"last": last, "stream": true})),
            DebugAction::Reveal(rel) => {
                let Some(root) = &self.data_path else { return Some("device path unknown".into()) };
                let path = format!("{root}/{rel}");
                // The file manager can take a while to answer: `reveal` doesn't wait for it.
                return Some(match crate::host_terms::reveal(std::path::Path::new(&path)) {
                    Ok(()) => format!("revealing {path}"),
                    Err(_) => format!("could not reveal {path}"),
                });
            }
            DebugAction::PrefsApp(app) => {
                if let Some(f) = self.follow_mut() {
                    f.pin(&app);
                }
                if self.prefs.app.as_ref() != Some(&app) {
                    self.release_prefs();
                }
                self.prefs.pick(app);
                self.list_prefs(udid);
                self.read_prefs(udid);
            }
            DebugAction::PickApp(app) => {
                self.app_picker = false;
                if let Some(f) = self.follow_mut() {
                    f.pin(&app);
                }
                self.sync_app(udid, false);
            }
            DebugAction::Follow => {
                if let Some(f) = self.follow_mut() {
                    f.unpin();
                }
                self.sync_app(udid, false);
            }
            DebugAction::TogglePicker => {
                self.app_picker = !self.app_picker;
                self.app_search = rune::TextEdit::default();
            }
            DebugAction::PrefsWrite { store, key, ty, value } => {
                let app = self.prefs.app.clone()?;
                self.prefs.editing = None;
                self.prefs.error = None;
                let params = json!({"bundle_id": app, "store": store, "key": key, "type": ty, "value": value});
                self.prefs_change(udid, false, "prefs_write", params);
            }
            DebugAction::PrefsDelete { store, key } => {
                let app = self.prefs.app.clone()?;
                self.prefs.error = None;
                self.prefs_change(udid, true, "prefs_delete", json!({"bundle_id": app, "store": store, "key": key}));
            }
            DebugAction::PrefsCommit => match self.prefs.commit() {
                Ok(w) => return self.perform(udid, w.action()),
                Err(e) => self.prefs.error = Some(e),
            },
            DebugAction::PrefsAdd => match self.prefs.add() {
                Ok(w) => {
                    self.prefs.adding = None;
                    return self.perform(udid, w.action());
                }
                Err(e) => self.prefs.error = Some(e),
            },
            DebugAction::Mem(tool, pid) => {
                self.mem.running = Some((tool, pid));
                self.mem.error = None;
                self.submit(udid, Tag::Mem, tool.method(), json!({"pid": pid}));
            }
            DebugAction::CertInstall => {
                self.certs.status = None;
                match crate::data::install_params(&self.certs.path.text, self.android, self.certs.user_scope) {
                    Ok(params) => {
                        self.certs.error = None;
                        self.submit(udid, Tag::CertChange, "cert_install", params);
                        // Behind it, on the same lane: the listing shows what it did.
                        self.submit_on(Lane::Quick, udid, Tag::Certs, "certs", json!({}));
                    }
                    Err(e) => self.certs.error = Some(e),
                }
            }
            DebugAction::CertRemove(sha) => {
                self.certs.confirm = None;
                self.certs.status = None;
                self.certs.error = None;
                self.submit(udid, Tag::CertChange, "cert_remove", json!({"fingerprint": sha}));
                self.submit_on(Lane::Quick, udid, Tag::Certs, "certs", json!({}));
            }
        }
        None
    }

    /// Applies finished jobs; returns a status line for the last command, if any.
    pub fn drain(&mut self) -> (bool, Option<Note>) {
        let Some(w) = &self.worker else { return (false, None) };
        let mut done: Vec<_> = w.results.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default();
        // Two lanes finish out of order: apply in submission order, and skip what a newer result
        // of the same tag has already replaced.
        done.sort_by_key(|&(_, seq, ..)| seq);
        let mut status = None;
        let mut changed = !done.is_empty();
        // Results that changed nothing on screen (a log read that found the same lines).
        let (total, mut unchanged) = (done.len(), 0);
        for (tag, seq, device, app, result) in done {
            if tag == Tag::Tail {
                self.log_view.tail_pending = self.log_view.tail_pending.saturating_sub(1);
            } else if tag == Tag::SafeArea {
                self.safe_area_pending = false;
                // Kept per device, whichever device the panes show; only what the OS reported.
                let read = result.ok().and_then(|v| sim_core::safe_area::SafeArea::from_json(&v));
                match read.filter(|a| a.source == sim_core::safe_area::Source::Os) {
                    Some(a) => self.safe_area = Some((device, a)),
                    None if self.safe_area.as_ref().is_some_and(|(u, _)| *u == device) => self.safe_area = None,
                    None => {}
                }
                continue;
            } else if tag == Tag::ProcPoll {
                self.proc_pending = self.proc_pending.saturating_sub(1);
            } else if tag == Tag::FailuresPoll {
                self.failures_follow.polled(seq);
            } else if tag != Tag::ObservePoll {
                self.busy = self.busy.saturating_sub(1);
            }
            // A timed read of the process list shows only while a pane that lists them does.
            let quiet_procs = tag == Tag::ProcPoll;
            if quiet_procs && !matches!(self.pane, Some(PaneId::Processes | PaneId::Memory)) {
                continue;
            }
            // A poll's answer is applied as a read's.
            let tag = match tag {
                Tag::ObservePoll => Tag::Observe,
                Tag::ProcPoll => Tag::Processes,
                Tag::FailuresPoll => Tag::Failures,
                tag => tag,
            };
            if tag == Tag::Connections {
                self.sockets_pending = self.sockets_pending.saturating_sub(1);
            }
            if matches!(tag, Tag::PrefsStop | Tag::ObserveStop) {
                continue;
            }
            // An answer of a feed the pane let go (it hid, reloaded or changed device while the
            // call ran) is dropped; a feed it started is released, unless the pane shows this
            // device (the next call shares that feed).
            if tag == Tag::Observe
                && (self.pane != Some(PaneId::Accessibility)
                    || self.for_udid.as_deref() != Some(device.as_str())
                    || self.a11y.out != Some(seq))
            {
                if let Ok(v) = &result
                    && let Some(cursor) = v["cursor"].as_str()
                    && v["ended"] != true
                    && self.a11y.cursor.as_deref() != Some(cursor)
                    && !(self.pane == Some(PaneId::Accessibility) && self.for_udid.as_deref() == Some(device.as_str()))
                {
                    self.submit(&device, Tag::ObserveStop, "watch", json!({"cursor": cursor, "stop": true}));
                }
                continue;
            }
            // A watch for a feed the pane has let go while it ran (it hid, the window did, or its
            // app or device changed) is never applied: its cursor would seed another feed. Only
            // the watch out now ([`crate::prefs_pane::Prefs::watch`], its generation) applies, so one
            // from before a hide and show, or before the app went A, B and back to A, is dropped
            // too. Its feed, if it started one, is released, unless the pane shows this device and
            // app: the server keeps one feed per (device, app, store), so the watch the pane
            // takes up next (or runs now) shares it, and stopping it would reset that one.
            if tag == Tag::PrefsWatch
                && (self.pane != Some(PaneId::Preferences)
                    || self.prefs.app != app
                    || self.for_udid.as_deref() != Some(device.as_str())
                    || self.prefs.watch != Some(seq))
            {
                if let (Ok(v), Some(app)) = (&result, &app)
                    && let Some(cursor) = v["cursor"].as_str()
                    && v["ended"] != true
                    && self.prefs.cursor.as_deref() != Some(cursor)
                    && !(self.pane == Some(PaneId::Preferences)
                        && self.prefs.app.as_deref() == Some(app.as_str())
                        && self.for_udid.as_deref() == Some(device.as_str()))
                {
                    self.stop_feed(&device, app, cursor);
                }
                continue;
            }
            // A listing asked for another device (the selection moved while it ran) would show
            // its rows, and put their pids and paths behind this device's buttons.
            // The host's listings (the recordings, the camera catalog and every device's links)
            // are the same whichever device asked.
            let host = matches!(tag, Tag::Done(_) | Tag::Recordings | Tag::RecordingName | Tag::CameraSources | Tag::CameraAllLinks);
            if !host && self.for_udid.as_deref().is_some_and(|u| u != device) {
                continue;
            }
            // The Database pane applies only its newest call of each kind for its app, and says
            // whether anything shown changed: a live check that found nothing new doesn't redraw.
            if let Tag::Db(kind) = tag {
                let shown = match result {
                    Ok(v) => self.db.answered(kind, seq, app.as_deref(), &v),
                    Err(e) => self.db.failed(kind, seq, app.as_deref(), e),
                };
                if !shown {
                    unchanged += 1;
                }
                if kind == crate::database::Kind::List
                    && let Some(app) = app.filter(|a| self.db.app.as_deref() == Some(a.as_str()))
                {
                    let data = self.db.listed && !self.db.files.is_empty();
                    self.found_data(&device, crate::app_follow::Pane::Db, &app, data);
                }
                continue;
            }
            // A write's answer for another app (the pick moved while adb stopped the app) would
            // show under this one, and its Launch would start this app: dropped.
            if matches!(tag, Tag::PrefsChange(_)) && self.prefs.app != app {
                continue;
            }
            if !self.newest(tag, seq) {
                continue;
            }
            let value = match result {
                Ok(v) => v,
                // No proxy running just means no flows to show.
                Err(_) if tag == Tag::Flows => {
                    self.flows.clear();
                    continue;
                }
                // The next read tries again.
                Err(_) if tag == Tag::Tail => continue,
                // The list stays, marked: the next read tries again.
                Err(_) if quiet_procs => {
                    self.proc_stale = true;
                    continue;
                }
                Err(e) if matches!(tag, Tag::Bodies(_)) => {
                    if let Tag::Bodies(seq) = tag {
                        self.requests.attach_bodies(seq, Err(e));
                    }
                    continue;
                }
                // The Network pane says so itself, with Retry.
                Err(e) if tag == Tag::Connections && self.pane == Some(PaneId::Network) => {
                    self.requests.error = Some(e);
                    continue;
                }
                // The Preferences and Memory panes say so themselves; a failed watch backs off.
                Err(e) if matches!(tag, Tag::Prefs | Tag::PrefsWatch | Tag::Apps | Tag::PrefsStores | Tag::PrefsChange(_)) => {
                    if tag == Tag::PrefsWatch {
                        self.prefs.watch = None;
                        self.prefs.failures = self.prefs.failures.saturating_add(1);
                    }
                    if tag == Tag::Apps {
                        self.db.error = Some(e.clone());
                    }
                    self.prefs.error = Some(e);
                    continue;
                }
                // The Camera pane says so itself, under the cameras it couldn't link or list.
                Err(e) if tag == Tag::CameraDone => {
                    status = Some(Note::error(&device, format!("camera: {e}")));
                    self.camera.error = Some(e);
                    continue;
                }
                Err(e) if tag == Tag::CameraSources => {
                    self.camera.sources_error = Some(e);
                    continue;
                }
                Err(e) if matches!(tag, Tag::CameraLinks | Tag::CameraAllLinks) => {
                    self.camera.links_error = Some(e);
                    continue;
                }
                // The Certificates pane says so itself.
                Err(e) if matches!(tag, Tag::Certs | Tag::CertChange) => {
                    self.certs.error = Some(e);
                    continue;
                }
                Err(e) if matches!(tag, Tag::Reader | Tag::ReaderMove) => {
                    self.reader.failed(e);
                    continue;
                }
                // The Accessibility pane says so itself; only the stage device's, like an answer.
                Err(e) if tag == Tag::Observe => {
                    if self.for_udid.as_deref().is_none_or(|u| u == device) {
                        self.a11y.failed(&device, e);
                    }
                    continue;
                }
                Err(e) if tag == Tag::MemArtifacts => {
                    self.mem.artifacts_error = Some(e);
                    continue;
                }
                // The Failures page says what the device couldn't answer; a feed it let go of or a
                // device it left is dropped.
                Err(e) if tag == Tag::Failures => {
                    if self.failures_follow.accepts(&device, seq) {
                        if self.failures_follow.refuses(&e) {
                            self.failures.not_following(&e);
                        } else {
                            self.failures_follow.failed();
                            self.failures.failed(e);
                        }
                    }
                    continue;
                }
                Err(e) if tag == Tag::Mem => {
                    if self.mem_answer_applies(app.as_deref()) {
                        self.mem.running = None;
                        self.mem.error = Some(e);
                    }
                    continue;
                }
                Err(e) if matches!(tag, Tag::Replay(_)) => {
                    if let Tag::Replay(seq) = tag {
                        self.requests.attach_replay(seq, Err(e));
                    }
                    continue;
                }
                Err(e) if tag == Tag::MockSet => {
                    self.requests.mocks.set_failed(e);
                    continue;
                }
                Err(e) if tag == Tag::Mocks => {
                    self.requests.mocks.failed(e);
                    continue;
                }
                Err(e) if tag == Tag::Paused => {
                    self.requests.breakpoint_rules.failed(e.clone());
                    self.requests.paused.failed(e);
                    continue;
                }
                Err(e) if tag == Tag::BreakpointSet => {
                    self.requests.breakpoint_rules.set_failed(e);
                    continue;
                }
                Err(e) if tag == Tag::Release => {
                    self.requests.paused.release_failed(e);
                    continue;
                }
                Err(e) if tag == Tag::Recordings => {
                    self.recordings.failed(e);
                    continue;
                }
                Err(e) if tag == Tag::Har => {
                    status = Some(Note::error(&device, format!("HAR export failed: {e}")));
                    continue;
                }
                // A device adb doesn't have online yet (booting, or back from a restart) has
                // nothing to read: the pane reads again shortly, and the status line stays clear.
                Err(e) if !matches!(tag, Tag::Done(_)) && self.android && self.retries < MAX_RETRIES && adb_not_ready(&e) => {
                    self.retry.get_or_insert(None);
                    continue;
                }
                Err(e) => {
                    // Only an `on` request's refusal (a failed off carries the same words), and only
                    // for the device on screen.
                    if tag == Tag::Done(INSPECT_LABEL)
                        && e.contains("trust: \"manual\"")
                        && self.for_udid.as_deref().is_none_or(|u| u == device)
                    {
                        self.inspect_refusal = Some((device.clone(), e.clone()));
                    }
                    let hint = if self.android && adb_not_ready(&e) {
                        " (adb still doesn't have the device online: restart it, or run `adb kill-server`, then reload)"
                    } else {
                        ""
                    };
                    status = Some(Note::error(&device, format!("{}: {e}{hint}", tag.label())));
                    continue;
                }
            };
            match tag {
                Tag::CaState => {
                    self.overlays = value
                        .as_array()
                        .map(|a| a.iter().filter_map(|o| Some((o["id"].as_u64()? as u32, o["on"].as_bool()?))).collect())
                        .unwrap_or_default();
                }
                Tag::Audio => {
                    if let Some(m) = value["muted"].as_bool() {
                        self.muted = m;
                    }
                }
                Tag::Processes => {
                    let fresh: Vec<Process> = parse(value);
                    self.processes = if quiet_procs { crate::data::follow_processes(&self.processes, fresh) } else { fresh };
                    self.proc_stale = false;
                    self.proc_read = Some(if quiet_procs { self.proc_sent } else { self.clock });
                }
                Tag::Connections => {
                    let lookups = crate::requests::dns_rows(&value);
                    self.connections = crate::requests::lenient_rows(value);
                    self.requests.error = None;
                    self.requests.merge_sockets(&self.connections, crate::requests::now_ms());
                    self.requests.merge_dns(&lookups);
                }
                Tag::Traffic => self.traffic = crate::requests::lenient_rows(value),
                Tag::Containers => self.containers = parse(value),
                Tag::Logs | Tag::Tail => {
                    // `logs_watch`'s answer: the cursor to follow from, and the lines after the last. A
                    // `missed` answer lost lines: the pane reads its last 30 s again to cover them.
                    let value = if value.is_object() {
                        if value["cursor"].is_string() {
                            self.ios_cursor = value["cursor"].as_str().map(str::to_owned);
                            if value["missed"].as_bool() == Some(true) && tag == Tag::Tail {
                                self.submit(&device, Tag::Tail, "logs", json!({"last": "30s", "stream": true}));
                            }
                        }
                        value["lines"].clone()
                    } else {
                        value
                    };
                    let lines: Vec<String> = parse(value);
                    // A follow read of an iOS device's log adds to the lines shown; so does an Android
                    // one's window while the reader is scrolled up.
                    let lines = if tag == Tag::Tail && (!self.android || self.log_view.held) {
                        crate::data::follow_log(&self.log_view.logs, lines, self.log_view.keeps())
                    } else {
                        let skip = lines.len().saturating_sub(crate::logs::LINES);
                        lines.into_iter().skip(skip).collect()
                    };
                    // The same lines again (a quiet device): no new rows and no redraw.
                    if lines == self.log_view.logs {
                        unchanged += 1;
                    } else {
                        self.log_view.logs = lines;
                    }
                }
                Tag::NetState => self.net_state = value,
                Tag::RecordStarted => {
                    if let (Some((id, path)), Some(cid)) = (self.recording.as_mut(), value["capture_id"].as_str()) {
                        *id = cid.to_owned();
                        status = Some(Note::info(format!("recording to {path}")));
                    }
                }
                Tag::Flows => {
                    self.flows = parse(value);
                    self.requests.merge_flows(&self.flows);
                }
                Tag::Bodies(seq) => {
                    let flows: Vec<sim_netshape::proxy::Flow> = parse(value);
                    self.requests.attach_bodies(seq, Ok(flows.first()));
                }
                Tag::Apps => {
                    self.prefs.apps = parse(value);
                    self.db.apps = self.prefs.apps.clone();
                }
                Tag::Prefs => {
                    self.prefs.stores = crate::prefs_pane::stores(&value);
                    self.prefs.error = None;
                    if let Some(app) = app.filter(|a| self.prefs.app.as_deref() == Some(a.as_str())) {
                        let data = self.prefs.stores.iter().any(|s| !s.entries.is_empty());
                        self.found_data(&device, crate::app_follow::Pane::Prefs, &app, data);
                    }
                }
                Tag::PrefsStores => self.prefs.known = crate::prefs_pane::store_list(&value),
                Tag::PrefsChange(deleted) => {
                    self.prefs.change = app.map(|app| crate::prefs_pane::Change::of(&value, deleted, &app));
                }
                // Something changed: read the stores again, on this device (`drain` has checked
                // it is the one the panes show).
                Tag::PrefsWatch => {
                    if self.prefs.watched(&value) {
                        self.read_prefs(&device);
                    }
                }
                // Applied above, with the counters.
                Tag::PrefsStop | Tag::ObserveStop | Tag::ObservePoll | Tag::ProcPoll | Tag::SafeArea | Tag::Db(_) => {}
                Tag::Mem => {
                    if self.mem_answer_applies(app.as_deref())
                        && let Some((tool, pid)) = self.mem.running.take()
                    {
                        let pid = value["pid"].as_i64().and_then(|p| i32::try_from(p).ok()).unwrap_or(pid);
                        self.mem.result = Some((tool, pid, value));
                        // A heap dump the tool kept is listed now.
                        self.submit(&device, Tag::MemArtifacts, "mem_artifacts", json!({}));
                    }
                }
                Tag::MemArtifacts => {
                    self.mem.artifacts = crate::data::artifact_rows(&value);
                    self.mem.artifacts_error = None;
                }
                Tag::CameraSources => self.camera.set_sources(&value),
                Tag::CameraLinks => self.camera.set_links(&value, &device),
                Tag::CameraAllLinks => self.camera.set_all_links(&value),
                Tag::CameraDone => {
                    self.camera.set_links(&value["links"], &device);
                    self.camera.note = value["note"].as_str().map(str::to_owned);
                    status = Some(Note::info("camera: done"));
                }
                Tag::Har => status = Some(Note::info(crate::requests::har_saved(&value))),
                Tag::Replay(seq) => self.requests.attach_replay(seq, Ok(value)),
                Tag::Recordings => self.recordings.listed(&value),
                Tag::RecordingName => self.recordings.recorded_name(&value),
                Tag::Mocks => self.requests.mocks.listed(&value),
                Tag::MockSet => self.requests.mocks.applied(&value),
                Tag::Paused => {
                    self.requests.breakpoint_rules.listed(&value);
                    self.requests.paused.listed(&value);
                }
                Tag::BreakpointSet => self.requests.breakpoint_rules.applied(&value),
                Tag::Release => self.requests.paused.released(&value),
                Tag::Certs => self.certs.listed(&value),
                Tag::Reader => self.reader.read(&value, self.android),
                Tag::ReaderMove => {
                    self.reader.moved(&value, sim_hostclock::mono_ns());
                    self.reader.saw(self.a11y.newest());
                }
                // Only the stage device's: a read that comes back after a switch is dropped.
                Tag::Observe if self.for_udid.as_deref().is_none_or(|u| u == device) => {
                    // A poll that found the screen as it was redraws nothing.
                    let same = value["frames"].as_array().is_some_and(Vec::is_empty);
                    if same && value["ended"] != true {
                        unchanged += 1;
                    }
                    self.a11y.took(&device, &value);
                    if !same {
                        self.reader.saw(self.a11y.newest());
                    }
                }
                Tag::Observe => {}
                Tag::Failures if self.failures_follow.accepts(&device, seq) => {
                    self.failures_follow.answered(value["cursor"].as_str(), value.is_array());
                    if self.failures.took(&device, &value) == 0 {
                        unchanged += 1;
                    }
                }
                Tag::Failures | Tag::FailuresPoll => {}
                Tag::CertChange => {
                    let what = if value.get("removed").is_some() {
                        "removed"
                    } else if value["already"] == true {
                        "already trusted"
                    } else {
                        "installed"
                    };
                    let line = format!("{} {what}", value["label"].as_str().unwrap_or("the CA"));
                    self.certs.status = Some(value["note"].as_str().map_or_else(|| line.clone(), |n| format!("{line}: {n}")));
                    if what == "installed" {
                        self.certs.path = rune::TextEdit::default();
                    }
                    status = Some(Note::info(line));
                }
                Tag::Done(label) => {
                    if (label == INSPECT_LABEL || label == INSPECT_OFF_LABEL)
                        && self.inspect_refusal.as_ref().is_some_and(|(u, _)| *u == device)
                    {
                        self.inspect_refusal = None;
                    }
                    // An export says which file it wrote: a taken name got a -N suffix.
                    status = Some(match value["path"].as_str() {
                        Some(path) if label == crate::recordings::EXPORT_LABEL => Note::info(format!("{label}: saved {path}")),
                        _ => Note::info(format!("{label}: done")),
                    });
                }
            }
        }
        // What the Database pane's answers asked for next (a listing's one database's tables).
        if let Some(udid) = self.for_udid.clone() {
            self.flush_db(&udid);
        }
        changed &= unchanged < total || status.is_some();
        (changed, status)
    }
}

fn parse<T: serde::de::DeserializeOwned + Default>(v: Value) -> T {
    serde_json::from_value(v).unwrap_or_default()
}

/// A status line a drained job leaves: an error is tagged with the device its job ran on (it goes
/// with that device, #1504); what a success says (a recording started, a HAR saved) stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub device: Option<String>,
    pub msg: String,
}

impl Note {
    fn info(msg: impl Into<String>) -> Self {
        Self { device: None, msg: msg.into() }
    }

    fn error(device: &str, msg: String) -> Self {
        Self { device: Some(device.to_owned()), msg }
    }
}

// ----- view -------------------------------------------------------------------------------------

/// A window whose presses queue [`Action`]s for its poll: the main window and each pop-out.
pub trait Queue: 'static {
    fn queue(&mut self, a: Action);

    /// Pins or unpins `tool` (a right-click on it). Only the main window has pins.
    fn pin(&mut self, _tool: &crate::tools::Tool) {}

    /// Asks before `tool` runs ([`crate::tools::Tool::asks_first`]): the window's confirmation.
    fn ask(&mut self, tool: &crate::tools::Tool);
}

/// A press that queues `a` for `poll`, which Rune runs again after the press's handlers.
pub fn act<S: Queue>(a: DebugAction) -> impl Fn(&mut S) + 'static {
    move |s: &mut S| s.queue(Action::Debug(a.clone()))
}

pub fn api(label: &'static str, method: &'static str, params: Value) -> DebugAction {
    DebugAction::Api { label, method, params, then: None }
}

/// The status bar `status_bar` sets from the panel: 9:41, full bars, charged.
pub fn demo_status_bar() -> DebugAction {
    api(
        "status bar",
        "status_bar",
        json!({"time": "9:41", "data_network": "5g", "cellular_mode": "active", "cellular_bars": 4, "wifi_mode": "active", "wifi_bars": 3, "battery_state": "charged", "battery_level": 100}),
    )
}

/// A button with an icon and an optional label. `key` makes it findable in tests.
pub fn icon_button<S: 'static>(
    key: impl Into<String>,
    glyph: &'static Icon,
    label: &str,
    show_label: bool,
    t: Theme,
    on: impl Fn(&mut S) + 'static,
) -> El {
    let mut b = row()
        .key(key.into())
        .role("button")
        .label(label.to_string())
        .h(28.0)
        .px(if show_label { 10.0 } else { 7.0 })
        .gap(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .on_press(on)
        .child(icon(glyph, 15.0).color(t.text));
    if show_label {
        b = b.child(text(label.to_string()).font(type_::LABEL).color(t.text));
    }
    b
}

pub(crate) fn switch(on: bool, t: Theme) -> El {
    let knob = el().size(14.0, 14.0).radius(7.0).fill(Color::WHITE);
    let mut track = row().w(30.0).h(18.0).padding(2.0).radius(9.0).fill(if on { tok::accent(0, true) } else { t.control_off });
    if on {
        track = track.child(el().grow(1.0));
    }
    track.child(knob)
}

fn section(title: &str, t: Theme) -> El {
    text(title.to_string()).font(type_::SECTION).color(t.text_secondary).padding(2.0)
}

/// Buttons in rows of three, so a group never overflows the panel.
pub(crate) fn wrap_row(children: Vec<El>) -> El {
    let mut rows = col().w_full().gap(6.0);
    let mut it = children.into_iter().peekable();
    while it.peek().is_some() {
        let mut r = row().gap(6.0);
        for c in it.by_ref().take(3) {
            r = r.child(c);
        }
        rows = rows.child(r);
    }
    rows
}

/// The device's summary: kind, runtime and screen, keyed `<prefix>-kind` and so on.
pub fn facts(s: &State, prefix: &str, t: Theme) -> El {
    let mut facts = col().key(format!("{prefix}-facts")).w_full().gap(4.0);
    if let Some(d) = s.selected_info() {
        let (w, h) = s.screen_size();
        for (key, line) in [
            (format!("{prefix}-kind"), d.label()),
            (format!("{prefix}-runtime"), crate::view::runtime_label(&d.runtime_id)),
            (format!("{prefix}-screen"), format!("{w}×{h} px")),
        ] {
            facts = facts.child(text(line).key(key).font(type_::MONO_CAPTION).color(t.text_secondary).truncate());
        }
    }
    facts
}

/// The Tools pane on iOS (`ios-tools`): `head`, the device's summary, then its controls
/// ([`crate::tools::pane`]): overlays, accessibility, hardware, audio, biometrics, the status bar
/// and location, in sections.
pub fn ios_tools(s: &State, head: El, t: Theme) -> El {
    col().key("ios-tools").w_full().gap(8.0).child(head).child(facts(s, "ios", t)).child(crate::tools::pane(s, t))
}

fn mono_row(key: String, cells: Vec<(String, f32)>, t: Theme, trailing: Option<El>) -> El {
    let mut r = row().key(key).w_full().h(24.0).gap(6.0).center_y();
    for (i, (value, w)) in cells.into_iter().enumerate() {
        let cell = text(value).font(type_::MONO_CAPTION).color(if i == 0 { t.text } else { t.text_secondary }).truncate();
        r = r.child(if w == 0.0 { cell.grow(1.0).min_w(0.0) } else { cell.w(w) });
    }
    if let Some(tr) = trailing {
        r = r.child(tr);
    }
    r
}

pub fn bytes(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GB", n as f64 / f64::from(1u32 << 30)),
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / f64::from(1u32 << 20)),
        n if n >= 1 << 10 => format!("{:.0} KB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

/// One-line summary of `network_state`.
fn net_summary(v: &Value) -> String {
    let p = &v["profile"];
    if p.is_null() {
        return "not shaped".into();
    }
    let mut parts = Vec::new();
    if p["offline"] == true {
        parts.push("offline".to_owned());
    }
    for (key, unit) in [("latency_ms", "ms"), ("down_kbps", "kbps down"), ("up_kbps", "kbps up"), ("loss_pct", "% loss")] {
        if let Some(n) = p[key].as_u64().filter(|&n| n > 0) {
            parts.push(format!("{n} {unit}"));
        }
    }
    let rules = p["rules"].as_array().map_or(0, Vec::len);
    if rules > 0 {
        parts.push(format!("{rules} host rules"));
    }
    let mut profile = if parts.is_empty() { "unshaped".to_owned() } else { parts.join(", ") };
    if let Some(app) = p["bundle_id"].as_str() {
        profile.push_str(&format!(" for {app}"));
    }
    let mut how = Vec::new();
    if v["boot_injected"] == true {
        how.push("all processes".to_owned());
    }
    if let Some(port) = v["proxy_port"].as_u64() {
        how.push(format!("proxy :{port}"));
    }
    if v["injected"] == true {
        how.push("new processes".to_owned());
    }
    if how.is_empty() { profile } else { format!("{profile} · {}", how.join(" + ")) }
}

/// The label of the action that turns HTTPS inspection on or off.
const INSPECT_LABEL: &str = "HTTPS inspection";
/// The label of the action that turns it off (or cleans up a leftover): its failures aren't the
/// refusal of turning it on.
const INSPECT_OFF_LABEL: &str = "HTTPS inspection off";

/// One line for HTTPS inspection's state in `network_state`.
pub fn inspect_summary(v: &Value) -> String {
    if let Some(stale) = v.get("stale").filter(|s| s.is_object()) {
        let what = match (stale["trusted"] == true, stale["guest_proxy"].is_string() || stale["proxy_port"].is_number()) {
            (true, true) => "still trusts its simee CA and points at its proxy",
            (true, false) => "still trusts its simee CA",
            (false, _) => "may still trust its simee CA or point at its proxy",
        };
        return format!("left on by a simee that exited: the device {what}. Clean up removes them");
    }
    if let Some(pid) = v["inspected_by"].as_u64() {
        return format!("on in another simee process (pid {pid}): stop it there, or here");
    }
    if v["inspecting"] != true {
        return "off: requests' HTTPS isn't decrypted, and the device trusts no simee CA".into();
    }
    // The manual path (#873): simee can't tell whether the person installed the CA, so say what
    // decrypts only once they have, never "decrypting" and never "nothing is decrypted".
    if let Some(note) = v["trust_note"].as_str() {
        return format!("on: decrypts only what trusts the simee CA, which is trusted only if you installed it from Settings: {note}");
    }
    match v["pinned"].as_array().map_or(0, Vec::len) {
        0 => "on: decrypting the device's HTTPS with this host's simee CA".into(),
        1 => "on: decrypting · 1 pinned host tunneled".into(),
        n => format!("on: decrypting · {n} pinned hosts tunneled"),
    }
}

/// HTTPS inspection (#182), beside the shaping controls: the same toggle on both platforms; the
/// device trusts the host's simee CA only while it is on. What a simee that exited left on (its CA
/// still trusted, the device pointed at its dead proxy) is offered for cleanup rather than shown
/// as off. The chip joins the presets' row; a line under them says what is on or left over (off
/// takes no room: the chip's help says it, so a short window keeps its table).
fn inspection<S: Queue>(d: &Debug, t: Theme) -> (El, Option<El>) {
    let inspecting = d.net_state["inspecting"] == true;
    let stale = d.net_state.get("stale").is_some_and(Value::is_object);
    // The label is whole for a screen reader; the chip's text is short, for the narrowest sidebar.
    let (label, shown, on) = match (stale, inspecting) {
        (true, _) => ("Clean up HTTPS inspection", "Clean up", false),
        (false, true) => ("Stop inspecting HTTPS", "Stop HTTPS", false),
        (false, false) => ("Inspect HTTPS", "Inspect HTTPS", true),
    };
    let summary = inspect_summary(&d.net_state);
    let label_for_action = if on { INSPECT_LABEL } else { INSPECT_OFF_LABEL };
    let action =
        DebugAction::Api { label: label_for_action, method: "network_inspect", params: json!({"on": on}), then: Some(Tag::NetState) };
    let chip = row()
        .key("net-inspect")
        .role("button")
        .label(label)
        .help(summary.clone())
        .h(18.0)
        .px(6.0)
        .gap(5.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .hover(t.hover)
        .on_press(act::<S>(action))
        .child(icon(&icons::LOCK, 13.0).color(t.text))
        .child(text(shown).font(type_::LABEL).color(t.text));
    let mut line = (inspecting || stale || d.net_state["inspected_by"].is_number())
        .then(|| text(summary).key("net-inspect-summary").font(type_::MONO_CAPTION).color(t.text).truncate().w_full());
    // No root shell: the refusal, and the way forward the API offers, as a control.
    let refusal = d.inspect_refusal.as_ref().filter(|(u, _)| d.for_udid.as_deref() == Some(u.as_str())).map(|(_, why)| why);
    if let (Some(why), false) = (refusal, inspecting) {
        let manual = DebugAction::Api {
            label: INSPECT_LABEL,
            method: "network_inspect",
            params: json!({"on": true, "trust": "manual"}),
            then: Some(Tag::NetState),
        };
        line = Some(
            col()
                .key("net-inspect-refused")
                .w_full()
                .gap(3.0)
                .child(text(why.clone()).key("net-inspect-refusal").font(type_::MONO_CAPTION).color(t.text).w_full())
                .child(
                    row()
                        .key("net-inspect-manual")
                        .role("button")
                        .label("Inspect HTTPS, installing the CA by hand")
                        .help("Leaves the simee CA in Download for you to install from Settings; it stays trusted after inspection is off until you remove it")
                        .h(18.0)
                        .px(6.0)
                        .center_y()
                        .radius(radius::SM)
                        .fill(t.control_off)
                        .hover(t.hover)
                        .on_press(act::<S>(manual))
                        .child(text("Install the CA by hand").font(type_::LABEL).color(t.text)),
                ),
        );
    }
    (chip, line)
}

/// The top of the Network pane: shaping presets and state, and the traffic totals of the busiest
/// processes or apps. Each request and socket is a row of the requests table under it.
fn shaping<S: Queue>(d: &Debug, t: Theme) -> El {
    let boot = d.net_state["boot_injected"] == true;
    let platform = if d.android { Platform::Android } else { Platform::Ios };
    // The presets are tools ([`crate::tools::shaping`]): the palette runs the same ones.
    // Compact chips, so the requests table under them keeps its room in a short window.
    let mut buttons = row().key("net-presets").w_full().gap(4.0).flex_wrap();
    for tool in crate::tools::shaping(Some(platform), boot) {
        let Does::Act(Action::Debug(action)) = tool.does.clone() else { continue };
        let pin = tool.clone();
        let asked = tool.asks_first().then(|| tool.clone());
        buttons = buttons.child(
            row()
                .key(tool.key.clone())
                .role("button")
                .label(tool.label.clone())
                .help(tool.about.clone())
                .h(24.0)
                .px(8.0)
                .center_y()
                .radius(radius::SM)
                .fill(t.control_off)
                .hover(t.hover)
                .on_press(move |s: &mut S| match &asked {
                    Some(tool) => s.ask(tool),
                    None => s.queue(Action::Debug(action.clone())),
                })
                .on_secondary_press(move |s: &mut S, _, tx: &mut rune::Tx| {
                    s.pin(&pin);
                    tx.request_poll();
                })
                .child(text(tool.label.clone()).font(type_::LABEL).color(t.text)),
        );
    }
    let (chip, inspect_line) = inspection::<S>(d, t);
    let c = col()
        .key("panel-network")
        .w_full()
        .gap(4.0)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(section("SHAPING", t))
                .child(
                    text(net_summary(&d.net_state))
                        .key("net-summary")
                        .font(type_::MONO_CAPTION)
                        .color(t.text)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(chip),
        )
        .child(buttons);
    let c = match inspect_line {
        Some(line) => c.child(line),
        None => c,
    };
    let mut busiest: Vec<&Traffic> = d.traffic.iter().collect();
    busiest.sort_by_key(|tr| std::cmp::Reverse(tr.bytes_in + tr.bytes_out));
    let line = busiest
        .iter()
        .take(3)
        .map(|tr| format!("{} ↓{} ↑{}", tr.process, bytes(tr.bytes_in), bytes(tr.bytes_out)))
        .collect::<Vec<_>>()
        .join(" · ");
    let line = if line.is_empty() { "No traffic yet".to_owned() } else { line };
    c.child(
        row()
            .key("net-traffic")
            .w_full()
            .gap(6.0)
            .center_y()
            .help(
                busiest
                    .iter()
                    .map(|tr| format!("{}: ↓{} ↑{}", tr.process, bytes(tr.bytes_in), bytes(tr.bytes_out)))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .child(section(&format!("TRAFFIC ({})", d.traffic.len()), t))
            .child(text(line).key("net-traffic-top").font(type_::MONO_CAPTION).color(t.text_secondary).truncate().grow(1.0).min_w(0.0)),
    )
}

/// The Network pane (#662): its header, shaping at its top, then the requests table
/// ([`crate::requests::view`]), which scrolls itself both ways and fits its columns to `width`,
/// the pane's.
pub fn network_pane<S: crate::requests::Streams>(d: &Debug, width: f32, t: Theme) -> El {
    col()
        .key("network-pane")
        .w_full()
        .h_full()
        .gap(8.0)
        .child(crate::sidebar::header(PaneId::Network, view_trailing::<S>(d, t), t))
        .child(shaping::<S>(d, t))
        .child(el().w_full().h(1.0).fill(t.separator))
        .child(crate::requests::view::<S>(&d.requests, d.android, width, t).grow(1.0).min_h(0.0))
}

/// An app's container bytes, data and bundle. An unmeasured size (`null`) counts as nothing; the
/// Storage pane asks for sizes.
fn container_bytes(a: &App) -> u64 {
    a.data_bytes.unwrap_or_default() + a.bundle_bytes.unwrap_or_default()
}

/// The Storage view: app containers, largest first, with a test push and Finder (iOS) and
/// clearing an app's data.
pub fn storage_view<S: Queue>(d: &Debug, t: Theme) -> El {
    let mut apps: Vec<&App> = d.containers.iter().filter(|a| a.data.is_some()).collect();
    apps.sort_by_key(|a| std::cmp::Reverse(container_bytes(a)));
    let mut c = col().key("panel-storage").w_full().gap(2.0).child(section(&format!("APP CONTAINERS ({})", apps.len()), t));
    for (i, a) in apps.into_iter().take(200).enumerate() {
        let data = a.data.clone().unwrap_or_default();
        let name = a.bundle_id.strip_prefix("com.apple.").map_or_else(|| a.bundle_id.clone(), |n| format!("·{n}"));
        let mut buttons = row().gap(4.0);
        if !d.android {
            // An APNs payload, and the data container in the file manager: iOS's.
            buttons = buttons
                .child(icon_button(format!("push-{i}"), &icons::BELL, "Send test push", false, t, {
                    let id = a.bundle_id.clone();
                    act::<S>(api("push", "push", json!({"bundle_id": id, "payload": {"aps": {"alert": {"title": "simee", "body": "Test notification"}, "sound": "default"}}})))
                }))
                .child(icon_button(format!("reveal-{i}"), &icons::REVEAL, &crate::host_terms::reveal_in_files(), false, t, act::<S>(DebugAction::Reveal(data.clone()))));
        }
        buttons = buttons.child(icon_button(
            format!("clear-{i}"),
            &icons::TRASH,
            "Clear app data",
            false,
            t,
            act::<S>(DebugAction::Api {
                label: "clear data",
                method: "clear_container",
                params: json!({"path": data}),
                then: Some(Tag::Containers),
            }),
        ));
        c = c.child(mono_row(format!("container-{i}"), vec![(name, 0.0), (bytes(container_bytes(a)), 64.0)], t, Some(buttons)).h(30.0));
    }
    c
}

/// The Processes section's title: the count, and when a list that couldn't be read again was read.
fn processes_title(d: &Debug) -> String {
    let stale = match (d.proc_stale, d.proc_read) {
        (true, Some(at)) => format!(", last read failed, read {} s ago", (d.clock - at).max(0.0).round()),
        (true, None) => ", last read failed".to_owned(),
        _ => String::new(),
    };
    format!("PROCESSES ({}{stale})", d.processes.len())
}

/// The most rows the Processes pane draws; past it, it says how many it left out. An iOS 27 simulator
/// runs about 360 processes, and a process that starts while the pane shows is the list's last row.
const PROC_ROWS: usize = 600;

/// The Processes view: each with its pid, CPU and memory, and a terminate button.
pub fn processes_view<S: Queue>(d: &Debug, t: Theme) -> El {
    let mut c = col().key("panel-processes").w_full().gap(2.0).child(section(&processes_title(d), t));
    for (i, p) in d.processes.iter().take(PROC_ROWS).enumerate() {
        let kill = icon_button(
            format!("kill-{i}"),
            &icons::CLOSE,
            "Terminate process",
            false,
            t,
            act::<S>(DebugAction::Api { label: "kill", method: "kill", params: json!({"pid": p.pid}), then: Some(Tag::Processes) }),
        );
        c = c.child(
            mono_row(
                format!("process-{i}"),
                vec![(p.name.clone(), 0.0), (p.pid.to_string(), 48.0), (format!("{:.1}%", p.cpu), 44.0), (bytes(p.rss_kb * 1024), 60.0)],
                t,
                Some(kill),
            )
            .h(30.0),
        );
    }
    if d.processes.len() > PROC_ROWS {
        let more = format!("{} more not shown", d.processes.len() - PROC_ROWS);
        c = c.child(text(more).key("processes-more").font(type_::LABEL).color(t.text_secondary));
    }
    c
}

/// What the Logs pane says on iOS before a log is loaded.
const NO_IOS_LOG: &str = "No log yet. Load the unified log's last 30 seconds or 2 minutes.";

/// The Logs pane on iOS: the unified log's last 30 seconds or 2 minutes ([`crate::logs`]).
pub fn logs_view<S: crate::logs::LogHost>(d: &Debug, t: Theme) -> El {
    let loaders = row()
        .gap(6.0)
        .child(icon_button("logs-30s", &icons::TERMINAL, "Last 30s", true, t, act::<S>(DebugAction::Logs("30s"))))
        .child(icon_button("logs-2m", &icons::TERMINAL, "Last 2m", true, t, act::<S>(DebugAction::Logs("2m"))));
    crate::logs::pane::<S>(d, "pane-log", Some(loaders), NO_IOS_LOG, t)
}

/// A pane header's busy mark and reload button.
pub fn view_trailing<S: Queue>(d: &Debug, t: Theme) -> Vec<El> {
    let mut out = Vec::new();
    if d.busy > 0 {
        out.push(text("…").key("pane-busy").font(type_::BODY).color(t.text_secondary));
    }
    out.push(icon_button("pane-reload", &icons::REFRESH, "Reload", false, t, act::<S>(DebugAction::Reload)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pane drew the first 200 of a simulator's 360 processes and nothing about the rest, so an
    /// app launched while it showed (the last row) never appeared (#4020).
    #[test]
    fn a_simulators_newest_process_has_a_row_and_a_cut_list_says_so() {
        let list = |n: usize| -> Vec<Process> {
            let one = |pid| json!({"pid": pid, "ppid": 1, "cpu": 0.0, "rss_kb": 1, "elapsed": "00:01", "name": "p", "path": "/p"});
            (0..n).map(|pid| serde_json::from_value(one(pid)).expect("a process")).collect()
        };
        let mut s = crate::init();
        s.debug.processes = list(360);
        let mut rt = rune::Runtime::new(
            s,
            |s: &State, _| processes_view::<State>(&s.debug, tok::theme(true)),
            (300.0, 900.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(rt.find("process-359").is_some(), "the newest");
        assert!(rt.find("processes-more").is_none());
        rt.state.debug.processes = list(PROC_ROWS + 5);
        rt.update(|_, _| {});
        rt.frame(0.1);
        assert!(rt.find("processes-more").is_some(), "what was left out is said");
    }

    #[test]
    fn inspection_says_decrypting_only_when_the_device_trusts_the_ca() {
        assert!(inspect_summary(&json!({"inspecting": true, "pinned": []})).starts_with("on: decrypting"));
        let manual = inspect_summary(&json!({"inspecting": true, "pinned": [], "trust_note": "install it from Settings"}));
        assert!(!manual.contains("decrypting") && manual.ends_with("install it from Settings"), "{manual}");
        assert!(manual.contains("only if you installed it") && !manual.contains("nothing is decrypted"), "{manual}");
        assert!(inspect_summary(&json!({"inspecting": false})).starts_with("off"));
    }

    /// A refusal for no root shell is kept for the pane (with its retry chip) and cleared when
    /// inspection turns on.
    #[test]
    fn a_no_root_refusal_is_kept_until_inspection_turns_on() {
        fn call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
            match (method, params.get("trust")) {
                ("network_inspect", None) => Err("this image has no root shell; pass trust: \"manual\" to install it yourself".into()),
                _ => Ok(json!({})),
            }
        }
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), call);
        d.net_state = json!({"inspecting": false});
        let on = |trust: Option<&str>| {
            let mut params = json!({"on": true});
            if let Some(t) = trust {
                params["trust"] = json!(t);
            }
            DebugAction::Api { label: INSPECT_LABEL, method: "network_inspect", params, then: None }
        };
        d.perform("A1", on(None));
        while d.busy > 0 {
            d.drain();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(d.inspect_refusal.as_ref().is_some_and(|(u, e)| u == "A1" && e.contains("no root shell")));
        d.perform("A1", on(Some("manual")));
        while d.busy > 0 {
            d.drain();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(d.inspect_refusal.is_none(), "turning it on by hand clears the refusal");
    }

    /// The refusal belongs to the device that was refused and to an `on` request: a result for
    /// another device, or a failed off (whose error holds the same words), sets nothing, and a
    /// success for the device it belongs to clears it.
    #[test]
    fn the_refusal_is_tied_to_its_device_and_to_turning_it_on() {
        fn call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
            match (method, params.get("trust"), params["on"].as_bool()) {
                ("network_inspect", None, _) => Err("this image has no root shell; pass trust: \"manual\" to install it yourself".into()),
                _ => Ok(json!({})),
            }
        }
        fn settle(d: &mut Debug) {
            drain_until(d, "the request settles", |d| d.busy == 0);
        }
        let api =
            |label: &'static str, on: bool| DebugAction::Api { label, method: "network_inspect", params: json!({"on": on}), then: None };
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), call);
        d.net_state = json!({"inspecting": false});
        d.for_udid = Some("B".into());
        // A's refusal arrives while B is selected: dropped.
        d.perform("A", api(INSPECT_LABEL, true));
        settle(&mut d);
        assert!(d.inspect_refusal.is_none(), "another device's refusal");
        // A failed off on the selected device is not a refusal of turning it on.
        d.perform("B", api(INSPECT_OFF_LABEL, false));
        settle(&mut d);
        assert!(d.inspect_refusal.is_none(), "a failed off");
        // B's own refusal is kept, keyed by B.
        d.perform("B", api(INSPECT_LABEL, true));
        settle(&mut d);
        assert_eq!(d.inspect_refusal.as_ref().map(|(u, _)| u.as_str()), Some("B"));
        // A late success for A leaves B's refusal alone.
        d.perform(
            "A",
            DebugAction::Api {
                label: INSPECT_LABEL,
                method: "network_inspect",
                params: json!({"on": true, "trust": "manual"}),
                then: None,
            },
        );
        settle(&mut d);
        assert!(d.inspect_refusal.is_some(), "A's success doesn't clear B's refusal");
        // Turning it off from here (after it was turned on elsewhere) clears it.
        d.perform(
            "B",
            DebugAction::Api {
                label: INSPECT_OFF_LABEL,
                method: "network_inspect",
                params: json!({"on": false, "trust": "manual"}),
                then: None,
            },
        );
        settle(&mut d);
        assert!(d.inspect_refusal.is_none(), "a successful off clears the stale refusal");
    }

    /// What the API was asked, in order, by [`api_log_call`].
    static ASKED: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());

    /// The inspection state [`api_log_call`] answers `network_state` with.
    static INSPECTING: Mutex<bool> = Mutex::new(false);

    fn api_log_call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        ASKED.lock().unwrap().push((method.to_owned(), params.clone()));
        match method {
            "network_state" => Ok(json!({"inspecting": *INSPECTING.lock().unwrap()})),
            _ => Ok(json!({})),
        }
    }

    fn asked(method: &str) -> usize {
        ASKED.lock().unwrap().iter().filter(|(m, _)| m == method).count()
    }

    /// #884: the desktop changes a device's proxy only when the user turns inspection on there.
    /// Showing the Network pane, reloading it and aiming at devices read state and never ask for
    /// inspection; when another client turns it off, the next read shows off and nothing turns it
    /// back on. An `on` press with no state read for the device does nothing, and one from the
    /// state that says off goes through, once.
    #[test]
    fn the_desktop_turns_inspection_on_only_when_the_user_presses_it() {
        ASKED.lock().unwrap().clear();
        *INSPECTING.lock().unwrap() = true;
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), api_log_call);
        d.aim("A", true);
        d.perform("A", DebugAction::Showing(Some(PaneId::Network)));
        drain_until(&mut d, "inspection reads on", |d| d.busy == 0 && d.net_state["inspecting"] == true);
        // Another client turns it off; the desktop's next reads show it.
        *INSPECTING.lock().unwrap() = false;
        d.perform("A", DebugAction::Reload);
        drain_until(&mut d, "the state reads off", |d| d.busy == 0 && d.net_state["inspecting"] == false);
        d.aim("B", true);
        d.perform("B", DebugAction::Reload);
        d.aim("A", true);
        d.perform("A", DebugAction::Reload);
        drain_until(&mut d, "reads settle", |d| d.busy == 0);
        assert_eq!(asked("network_inspect"), 0, "no read, reload or device switch sets a proxy: {:?}", ASKED.lock().unwrap());
        assert_eq!(d.net_state["inspecting"], false, "it shows the new state");

        // The press asks, from a state that says off.
        let on = || DebugAction::Api { label: INSPECT_LABEL, method: "network_inspect", params: json!({"on": true}), then: None };
        assert!(d.perform("A", on()).is_none());
        drain_until(&mut d, "the press is answered", |d| d.busy == 0);
        assert_eq!(asked("network_inspect"), 1, "the user's press");
    }

    /// #884: the state is per device. After aiming at another device nothing has been read for
    /// it, and an `on` request (a press queued for the card as it was) is declined.
    #[test]
    fn inspection_does_not_turn_on_from_a_state_nobody_read_for_this_device() {
        ASKED.lock().unwrap().clear();
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), api_log_call);
        d.aim("A", true);
        d.net_state = json!({"inspecting": false});
        d.aim("B", true);
        let on = DebugAction::Api { label: INSPECT_LABEL, method: "network_inspect", params: json!({"on": true}), then: None };
        assert!(d.perform("B", on.clone()).is_some_and(|m| m.contains("reading")), "declined, and says why");
        d.net_state = json!({"inspecting": true});
        assert!(d.perform("B", on).is_some(), "already on: nothing to ask");
        assert_eq!(d.busy, 0);
        assert_eq!(asked("network_inspect"), 0);
    }

    #[test]
    fn byte_formatting() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(2048), "2 KB");
        assert_eq!(bytes(5 << 20), "5.0 MB");
        assert_eq!(bytes(3 << 30), "3.0 GB");
    }

    static GATE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);

    /// A stand-in for the API: listings wait on `GATE`, commands answer at once.
    fn fake_call(_: &mut Session, method: &str, _: &Value) -> Result<Value, String> {
        if method == "containers"
            && let Some(gate) = GATE.lock().map_err(|e| e.to_string())?.take()
        {
            gate.recv().ok();
        }
        Ok(json!([]))
    }

    /// A slow listing doesn't hold up a toggle queued after it; a command's follow-up reload
    /// stays behind the command.
    #[test]
    fn a_slow_listing_does_not_delay_a_toggle() {
        let (release, gate) = mpsc::channel::<()>();
        *GATE.lock().expect("gate") = Some(gate);
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), fake_call);
        d.submit("A1", Tag::Containers, "containers", json!({}));
        d.perform("A1", DebugAction::ToggleContrast);
        let start = std::time::Instant::now();
        let mut status = None;
        while status.is_none() {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the toggle finished while the listing waits");
            status = d.drain().1.map(|n| n.msg);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(status.as_deref(), Some("contrast: done"));
        assert_eq!(d.busy, 1, "the listing is still running");
        release.send(()).expect("release");
        while d.busy > 0 {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the listing finished");
            d.drain();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(Tag::Containers.lane(), Lane::Slow);
        assert_eq!(Tag::Done("x").lane(), Lane::Quick);
    }

    /// How many `audio_state` calls [`booting_call`] has answered, per device.
    static AUDIO_CALLS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// A stand-in for an Android device that is restarting: its first `audio_state` finds adb
    /// without it online, later ones answer muted. Its log has no lines yet.
    fn booting_call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        let device = params["device"].as_str().unwrap_or_default().to_owned();
        match method {
            "audio_state" => {
                let mut calls = AUDIO_CALLS.lock().map_err(|e| e.to_string())?;
                calls.push(device.clone());
                if calls.iter().filter(|d| **d == device).count() == 1 {
                    return Err("dumpsys audio failed: adb: device offline".into());
                }
                Ok(json!({"muted": true}))
            }
            "processes" => Err("adb: error: device 'emulator-5700' not found".into()),
            "containers" => Err("adb: error: device unauthorized.".into()),
            _ => Ok(json!([])),
        }
    }

    /// #821: after a restart the Tools pane's first `audio_state` finds the device offline. That
    /// says nothing on the status line, and the pane reads again an interval later, which loads
    /// the mute state.
    #[test]
    fn an_offline_device_retries_its_tools_pane_without_a_status() {
        let device = "restart-a";
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), booting_call);
        d.aim(device, true);
        d.pane = Some(PaneId::Tools);
        d.reload(device);
        let (start, mut status) = (std::time::Instant::now(), None);
        while d.retry.is_none() {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the offline answer");
            status = status.or(d.drain().1.map(|n| n.msg));
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(status, None, "a device not online yet isn't an error");
        assert!(!d.muted);
        assert_eq!(d.retry, Some(None), "a retry waits for the next poll");
        let wait = d.due(device, 10.0).expect("a wake is scheduled");
        assert!(wait <= crate::requests::INTERVAL);
        assert_eq!(d.retry, Some(Some(10.0 + crate::requests::INTERVAL)));
        let audio = || AUDIO_CALLS.lock().expect("calls").iter().filter(|d| *d == device).count();
        assert_eq!(audio(), 1, "not before the interval");
        d.due(device, 10.0 + crate::requests::INTERVAL);
        assert_eq!(d.retry, None);
        while !d.muted {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the mute state loads");
            status = status.or(d.drain().1.map(|n| n.msg));
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(audio(), 2, "read again, once");
        assert_eq!(status, None);
    }

    /// A device adb doesn't list yet is retried like an offline one; a real failure (an
    /// unauthorized device) goes to the status line under the pane's name, not a variant's.
    #[test]
    fn a_failed_read_is_labeled_by_its_pane() {
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), booting_call);
        d.aim("restart-b", true);
        d.pane = Some(PaneId::Processes);
        d.reload("restart-b");
        drain_until(&mut d, "not found", |d| d.retry.is_some());
        d.pane = Some(PaneId::Storage);
        d.reload("restart-b");
        assert_eq!(d.retry, None, "a reload is the retry");
        let start = std::time::Instant::now();
        let mut status = None;
        while status.is_none() {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the failure is reported");
            status = d.drain().1.map(|n| n.msg);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(status.as_deref(), Some("Storage: adb: error: device unauthorized."));
        assert_eq!(d.retry, None);
    }

    /// A stand-in for an adb that never brings the device online.
    fn offline_call(_: &mut Session, _: &str, _: &Value) -> Result<Value, String> {
        Err("dumpsys audio failed: adb: device offline".into())
    }

    /// An adb that stays offline is retried [`MAX_RETRIES`] times, then the error is shown with
    /// what to do, and nothing retries after it.
    #[test]
    fn an_offline_device_stops_retrying_and_shows_the_error() {
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), offline_call);
        d.aim("restart-c", true);
        d.pane = Some(PaneId::Tools);
        d.reload("restart-c");
        let start = std::time::Instant::now();
        let mut now = 0.0;
        let mut status = None;
        while status.is_none() {
            assert!(start.elapsed() < std::time::Duration::from_secs(20), "the error appears");
            status = d.drain().1.map(|n| n.msg);
            if d.retry.is_some() {
                d.due("restart-c", now);
                now += crate::requests::INTERVAL;
                d.due("restart-c", now);
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let status = status.expect("an error");
        assert!(status.contains("adb: device offline"), "{status}");
        assert!(status.contains("adb kill-server"), "says what to do: {status}");
        assert_eq!(d.retries, MAX_RETRIES);
        assert_eq!(d.retry, None, "no retry after the cap");
    }

    #[test]
    fn adb_not_ready_is_only_a_device_not_online_yet() {
        assert!(adb_not_ready("dumpsys audio failed: adb: device offline"));
        assert!(adb_not_ready("adb: error: device 'emulator-5700' not found"));
        assert!(adb_not_ready("error: no devices/emulators found"));
        assert!(adb_not_ready("error: device still connecting"));
        assert!(!adb_not_ready("error: device unauthorized."));
        assert!(!adb_not_ready("file not found"));
        assert_eq!(Tag::Audio.label(), "Tools");
        assert_eq!(Tag::Done("audio mute").label(), "audio mute");
    }

    static STALE_GATE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);

    /// The listing asked for first (`{"before": true}`) waits on `STALE_GATE` and still shows
    /// the app; every later one sees it cleared.
    fn clearing_call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        if method != "containers" {
            return Ok(json!({}));
        }
        if params["before"] == json!(true) {
            if let Some(gate) = STALE_GATE.lock().map_err(|e| e.to_string())?.take() {
                gate.recv().ok();
            }
            return Ok(json!([{"bundle_id": "com.example", "data": "Data/x", "bundle": null, "data_bytes": 9, "bundle_bytes": 0}]));
        }
        Ok(json!([]))
    }

    /// "Clear app data" while a slow Storage listing runs: the command's quick reload lands
    /// first, and the older listing finishing after it is dropped, not shown over it.
    #[test]
    fn an_older_listing_never_overwrites_a_newer_reload() {
        let (release, gate) = mpsc::channel::<()>();
        *STALE_GATE.lock().expect("gate") = Some(gate);
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), clearing_call);
        d.submit("A1", Tag::Containers, "containers", json!({"before": true}));
        d.perform("A1", DebugAction::Api { label: "cleared", method: "clear_container", params: json!({}), then: Some(Tag::Containers) });
        let start = std::time::Instant::now();
        while d.busy > 1 {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the command and its reload finished");
            d.drain();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(d.containers.is_empty(), "the reload after the clear");
        release.send(()).expect("release");
        while d.busy > 0 {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the listing finished");
            d.drain();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(d.containers.is_empty(), "the older listing was dropped: {:?}", d.containers);
        // Per tag, a result older than the newest applied is dropped.
        assert!(d.newest(Tag::Processes, 7) && !d.newest(Tag::Processes, 6) && d.newest(Tag::Processes, 8));
        assert!(d.newest(Tag::Done("x"), 1), "command results always report");
    }

    /// A listing asked for the old device that lands after the selection moved is dropped: its
    /// rows would sit under the new device's kill and clear buttons.
    #[test]
    fn a_listing_for_the_previous_device_is_dropped() {
        fn call(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
            match method {
                "processes" => Ok(
                    json!([{"pid": 7, "ppid": 1, "cpu": 0.0, "rss_kb": 1, "elapsed": "1s", "path": "/x", "name": format!("of-{}", p["device"].as_str().unwrap_or_default())}]),
                ),
                _ => Ok(json!([])),
            }
        }
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), call);
        d.pane = Some(PaneId::Processes);
        d.aim("A", false);
        d.reload("A");
        d.aim("B", true);
        d.reload("B");
        let start = std::time::Instant::now();
        while d.busy > 0 {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the jobs finished");
            d.drain();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let names: Vec<_> = d.processes.iter().map(|p| p.name.clone()).collect();
        assert_eq!(names, ["of-B"], "only B's rows");
    }

    static CAMERA_CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());

    /// The camera tests share `CAMERA_CALLS`: one at a time, each from an empty record.
    static CAMERA_TESTS: Mutex<()> = Mutex::new(());

    fn one_camera_test_at_a_time() -> std::sync::MutexGuard<'static, ()> {
        let guard = CAMERA_TESTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        CAMERA_CALLS.lock().expect("calls").clear();
        guard
    }

    /// A stand-in for the camera API: one webcam, a back link, and `webcam:bad` that can't link.
    fn camera_call(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        CAMERA_CALLS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), p.clone()));
        match method {
            "camera_sources" => Ok(json!({
                "permission": {"status": "authorized", "fix": null},
                "sources": [{"source": "webcam:cam0", "name": "FaceTime HD Camera", "kind": "built-in", "virtual": false}]
            })),
            "camera_links" => Ok(json!([
                {"device": p["device"], "facing": "back", "source": "webcam:cam0", "state": "linked"},
                {"device": "other", "facing": "front", "source": "pattern:testcard", "state": "linked"}
            ])),
            "camera_link" if p["source"] == "webcam:bad" => Err("no host camera matches `bad`".into()),
            "camera_link" => Ok(json!({
                "device": p["device"], "applied": "live", "note": "apps already running get the camera when relaunched",
                "links": [{"device": p["device"], "facing": p["facing"], "source": p["source"], "state": "linked"}]
            })),
            "camera_unlink" => Ok(json!({"device": p["device"], "unlinked": [p["facing"]], "applied": "live", "links": []})),
            _ => Ok(json!([])),
        }
    }

    fn settle(d: &mut Debug) -> Option<String> {
        let start = std::time::Instant::now();
        let mut status = None;
        while d.busy > 0 {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the jobs finished");
            status = d.drain().1.map(|n| n.msg).or(status);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        status
    }

    fn calls_of(method: &str) -> Vec<Value> {
        CAMERA_CALLS.lock().expect("calls").iter().filter(|(m, _)| m == method).map(|(_, p)| p.clone()).collect()
    }

    /// #324: the Camera pane loads the catalog and the device's links when it comes on screen, and
    /// links and unlinks through the API naming the device each time; the answer's links replace
    /// the pane's, a failure is shown in it, and another device's rows never are.
    #[test]
    fn the_camera_pane_links_and_unlinks_naming_the_device() {
        use crate::camera_tool::{Facing, Op};
        let _one = one_camera_test_at_a_time();
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), camera_call);
        d.aim("A1", false);
        // Another pane on screen: nothing is listed.
        d.perform("A1", DebugAction::Showing(Some(PaneId::Tools)));
        settle(&mut d);
        assert!(calls_of("camera_sources").is_empty());
        // The Camera pane comes on screen: it lists the catalog and the device's links, named.
        d.perform("A1", DebugAction::Showing(Some(PaneId::Camera)));
        settle(&mut d);
        assert_eq!(calls_of("camera_sources"), [json!({})], "the catalog is the host's: no device named");
        assert_eq!(calls_of("camera_links"), [json!({"device": "A1"})], "the links of the device on the stage, named");
        assert_eq!(d.camera.sources.len(), 1);
        assert!(d.camera.loaded && d.camera.permission.allows());
        assert_eq!(d.camera.links.len(), 1, "another device's row isn't shown");
        assert_eq!(d.camera.link(Facing::Back).map(|l| l.source.as_str()), Some("webcam:cam0"));

        d.perform("A1", DebugAction::Camera(Op::Link { facing: Facing::Front, source: "qr:hello".into() }));
        let status = settle(&mut d);
        assert_eq!(calls_of("camera_link"), [json!({"device": "A1", "facing": "front", "source": "qr:hello"})]);
        assert_eq!(d.camera.links.len(), 1);
        assert_eq!(
            d.camera.link(Facing::Front).map(|l| l.source.as_str()),
            Some("qr:hello"),
            "the link call's answer is what the pane shows"
        );
        assert_eq!(d.camera.note.as_deref(), Some("apps already running get the camera when relaunched"));
        assert_eq!(status.as_deref(), Some("camera: done"));

        d.perform("A1", DebugAction::Camera(Op::Unlink(Facing::Both)));
        settle(&mut d);
        assert_eq!(calls_of("camera_unlink"), [json!({"device": "A1", "facing": "both"})]);
        assert!(d.camera.links.is_empty() && d.camera.note.is_none());

        d.perform("A1", DebugAction::Camera(Op::Link { facing: Facing::Back, source: "webcam:bad".into() }));
        let status = settle(&mut d);
        assert_eq!(d.camera.error.as_deref(), Some("no host camera matches `bad`"));
        assert_eq!(status.as_deref(), Some("camera: no host camera matches `bad`"));
        d.perform("A1", DebugAction::Camera(Op::Link { facing: Facing::Back, source: "qr:ok".into() }));
        settle(&mut d);
        assert!(d.camera.error.is_none(), "the next call clears it");

        // The selection moved while a link ran: its answer isn't the new device's.
        d.perform("A1", DebugAction::Camera(Op::Link { facing: Facing::Back, source: "qr:late".into() }));
        d.aim("B2", true);
        settle(&mut d);
        assert!(d.camera.links.is_empty(), "A1's answer dropped: {:?}", d.camera.links);
    }

    /// While the pane is on screen it lists on opening and again every few seconds; another pane,
    /// a closed sidebar or no device asks for nothing and schedules no wake.
    #[test]
    fn the_camera_pane_refreshes_only_while_on_screen() {
        let _one = one_camera_test_at_a_time();
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), camera_call);
        d.aim("A1", false);
        let jobs = || calls_of("camera_sources").len();
        let refresh = crate::camera_tool::REFRESH;
        d.perform("A1", DebugAction::Showing(Some(PaneId::Camera)));
        settle(&mut d);
        assert_eq!(jobs(), 1, "opening lists");
        assert_eq!(d.due("A1", 100.0), Some(refresh), "the first look after opening is due at once");
        settle(&mut d);
        assert_eq!(jobs(), 2);
        assert_eq!(d.due("A1", 101.0), Some(refresh - 1.0));
        settle(&mut d);
        assert_eq!(jobs(), 2, "not before its time");
        assert_eq!(d.due("A1", 100.0 + refresh), Some(refresh));
        settle(&mut d);
        assert_eq!(jobs(), 3, "one listing per refresh");
        for pane in [Some(PaneId::Storage), None] {
            d.perform("A1", DebugAction::Showing(pane));
            settle(&mut d);
            assert_eq!(d.due("A1", 500.0), None, "{pane:?}: no wake");
        }
        assert_eq!(jobs(), 3, "nothing asked for while another pane or none is on screen");
        // A failed listing is the pane's to show, and Retry lists again.
        d.perform("A1", DebugAction::Showing(Some(PaneId::Camera)));
        settle(&mut d);
        let before = jobs();
        d.perform("A1", DebugAction::Camera(crate::camera_tool::Op::Retry));
        settle(&mut d);
        assert_eq!(jobs(), before + 1);
    }

    /// #1372: the Camera sources page lists the catalog and every device's links with no device
    /// named, with or without one on the stage, on opening and then every few seconds; its
    /// permission and Refresh need no device either. A Recordings page lists when it opens.
    #[test]
    fn host_pages_load_with_or_without_a_device() {
        use crate::camera_tool::Op;
        let _one = one_camera_test_at_a_time();
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), camera_call);
        let refresh = crate::camera_tool::REFRESH;
        assert_eq!(d.due_host(10.0), None, "no host page: nothing to do");
        d.set_page(Some(PaneId::CameraSources));
        assert_eq!(d.due_host(10.0), Some(refresh), "opening lists at once");
        settle(&mut d);
        assert_eq!(calls_of("camera_sources"), [json!({})]);
        assert_eq!(calls_of("camera_links"), [json!({})], "every device's links: no device named");
        assert_eq!(d.camera.sources.len(), 1);
        assert_eq!(d.camera.all_links.len(), 1, "the other device's row (the fake's first names no device: left out)");
        assert_eq!(d.camera.used_across("pattern:testcard"), [("other", "Front")]);
        assert_eq!(d.due_host(11.0), Some(refresh - 1.0));
        settle(&mut d);
        assert_eq!(calls_of("camera_sources").len(), 1, "not before its time");
        // A device on the stage changes nothing: the host's rows are kept whichever it is.
        d.aim("A1", false);
        d.due_host(10.0 + refresh);
        settle(&mut d);
        assert_eq!(calls_of("camera_links").len(), 2);
        assert_eq!(d.camera.all_links.len(), 1, "applied with A1 on the stage");
        d.camera_host(Op::Refresh);
        settle(&mut d);
        assert_eq!(calls_of("camera_links").len(), 3, "Refresh lists again");
        assert!(Op::Refresh.host() && Op::Allow.host() && Op::OpenSettings.host() && Op::Reset("x".into()).host());
        assert!(!Op::Retry.host() && !Op::Unlink(crate::camera_tool::Facing::Back).host());
        // The page goes: no more listings, no wake.
        d.set_page(None);
        assert_eq!(d.due_host(100.0), None);
        // A Recordings page lists when it opens, device or not (a page is never the inspector's
        // pane, so nothing else would).
        let before = CAMERA_CALLS.lock().expect("calls").iter().filter(|(m, _)| m == "recordings").count();
        d.set_page(Some(PaneId::Recordings));
        settle(&mut d);
        assert_eq!(calls_of("recordings").len(), before + 1);
    }

    /// A failed `camera_sources` or `camera_links` lands in the pane's own error, not the call's.
    #[test]
    fn the_camera_listings_report_their_failures() {
        fn failing(_: &mut Session, method: &str, _: &Value) -> Result<Value, String> {
            match method {
                "camera_sources" => Err("no AVFoundation".into()),
                "camera_links" => Err("console down".into()),
                _ => Ok(json!([])),
            }
        }
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), failing);
        d.aim("A1", false);
        d.perform("A1", DebugAction::Camera(crate::camera_tool::Op::Retry));
        settle(&mut d);
        assert_eq!(d.camera.sources_error.as_deref(), Some("no AVFoundation"));
        assert_eq!(d.camera.links_error.as_deref(), Some("console down"));
        assert!(d.camera.error.is_none() && !d.camera.loaded);
    }

    /// The switches are each device's own (as last set), and Android's mute is read back.
    #[test]
    fn switches_belong_to_their_device() {
        let mut d = Debug::default();
        d.aim("A", false);
        d.muted = true;
        d.contrast = true;
        d.aim("B", true);
        assert!(!d.muted && !d.contrast, "B's own");
        d.hardware_keyboard = true;
        d.aim("A", false);
        assert!(d.muted && d.contrast && !d.hardware_keyboard);
        d.aim("B", true);
        assert!(d.hardware_keyboard && !d.muted);
    }

    static CALLED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// A stand-in for the API that records each method it's asked for.
    fn recording_call(_: &mut Session, method: &str, _: &Value) -> Result<Value, String> {
        CALLED.lock().map_err(|e| e.to_string())?.push(method.to_owned());
        Ok(json!([]))
    }

    fn wait_idle(d: &mut Debug) {
        let start = std::time::Instant::now();
        while d.busy > 0 || d.log_view.tail_pending > 0 {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the jobs finished");
            d.drain();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    static CONNECTIONS_PARAMS: Mutex<Vec<Value>> = Mutex::new(Vec::new());

    fn connections_call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        if method == "connections" {
            CONNECTIONS_PARAMS.lock().map_err(|e| e.to_string())?.push(params.clone());
        }
        Ok(json!([]))
    }

    static MOCK_CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());

    fn mock_call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "network_mocks" => {
                MOCK_CALLS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), params.clone()));
                Ok(json!({"rules": [{"id": "mock-test", "respond": {"status": 418}}], "file": null, "error": null}))
            }
            "network_mock" => {
                MOCK_CALLS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), params.clone()));
                Ok(json!({"rules": 1, "file": null, "inspecting": true}))
            }
            _ => Ok(json!([])),
        }
    }

    /// The proxy refuses a set built from rules it no longer follows: the form stays as typed, the
    /// error says why, and the rules are listed again (#1209).
    #[test]
    fn a_refused_mock_save_lists_the_rules_again() {
        fn conflicting(_: &mut Session, method: &str, _: &Value) -> Result<Value, String> {
            match method {
                "network_mocks" => Ok(json!({"rules": [{"id": "theirs", "respond": {"status": 500}}], "file": null, "error": null})),
                "network_mock" => Err("the mock rules changed since they were read: list them again".into()),
                _ => Ok(json!([])),
            }
        }
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), conflicting);
        d.aim("A", false);
        d.perform("A", DebugAction::Showing(Some(PaneId::Network)));
        wait_idle(&mut d);
        d.requests.mocks.toggle();
        d.due("A", 0.0);
        wait_idle(&mut d);
        d.requests.mocks.create(None);
        d.due("A", 50.0);
        wait_idle(&mut d);
        d.perform("A", DebugAction::MockSet(vec![], vec![]));
        d.due("A", 100.0);
        wait_idle(&mut d);
        let m = &d.requests.mocks;
        assert!(m.editor.as_ref().is_some_and(|e| e.error.as_deref().is_some_and(|e| e.contains("changed since"))));
        assert!(!m.loaded && m.notice.is_none());
        d.due("A", 200.0);
        wait_idle(&mut d);
        assert!(d.requests.mocks.loaded, "the new listing is a basis again");
        assert_eq!(d.requests.mocks.rules[0]["id"], "theirs", "and shows what the other client set");
    }

    static PAUSED_CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());

    fn paused_call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "network_paused" => {
                PAUSED_CALLS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), params.clone()));
                Ok(json!({"paused": [{"id": "p1", "breakpoint": "b", "stage": "response", "method": "GET", "host": "h.com",
                                      "path": "/x", "request_headers": [], "status": 200, "response_headers": [], "remaining_ms": 9000}],
                          "breakpoints": [{"id": "b"}], "inspecting": true}))
            }
            "network_release" => {
                PAUSED_CALLS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), params.clone()));
                Ok(json!({"released": params["id"], "stage": "response", "edited": params.get("edit").is_some()}))
            }
            _ => Ok(json!([])),
        }
    }

    /// #709: with inspection on, the Network pane lists what breakpoints hold (`network_paused`);
    /// Drop sends `network_release` with the 502 edit, and its answer lists again. With
    /// inspection off nothing is asked and nothing shows.
    #[test]
    fn paused_requests_are_listed_and_released_through_the_worker() {
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), paused_call);
        d.aim("A", false);
        d.perform("A", DebugAction::Showing(Some(PaneId::Network)));
        wait_idle(&mut d);
        d.net_state = json!({"inspecting": false});
        d.due("A", 1000.0);
        wait_idle(&mut d);
        assert!(PAUSED_CALLS.lock().expect("calls").is_empty(), "no proxy inspecting: nothing held");
        d.net_state = json!({"inspecting": true});
        d.due("A", 2000.0);
        wait_idle(&mut d);
        assert_eq!(d.requests.paused.holds.len(), 1);
        d.requests.paused.drop_hold("p1");
        d.due("A", 2000.5);
        wait_idle(&mut d);
        let calls = PAUSED_CALLS.lock().expect("calls").clone();
        let release = calls.iter().find(|(m, _)| m == "network_release").map(|(_, p)| p.clone()).expect("released");
        assert_eq!((release["id"].as_str(), release["edit"]["rewrite_response"]["status"].as_u64()), (Some("p1"), Some(502)));
        assert_eq!(d.requests.paused.notice.as_deref(), Some("p1 let go, dropped"));
        d.due("A", 2001.0);
        wait_idle(&mut d);
        assert!(PAUSED_CALLS.lock().expect("calls").iter().filter(|(m, _)| m == "network_paused").count() >= 2, "listed again at once");
        d.net_state = json!({"inspecting": false});
        d.due("A", 2001.5);
        assert!(d.requests.paused.holds.is_empty(), "inspection off: nothing can be held");
    }

    static BP_CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());

    fn bp_call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "network_paused" => {
                BP_CALLS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), params.clone()));
                Ok(json!({"paused": [], "breakpoints": [{"id": "old"}], "inspecting": false}))
            }
            "network_breakpoints" => {
                BP_CALLS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), params.clone()));
                Ok(json!({"rules": params["rules"].as_array().map_or(0, Vec::len), "inspecting": false}))
            }
            _ => Ok(json!([])),
        }
    }

    /// #1866: opening the breakpoint section lists the rules through `network_paused`, even with
    /// inspection off; a confirmed save sends `network_breakpoints {rules}`, and its answer closes
    /// the form and lists again.
    #[test]
    fn the_breakpoint_editor_lists_and_sets_rules_through_the_worker() {
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), bp_call);
        d.aim("A", false);
        d.perform("A", DebugAction::Showing(Some(PaneId::Network)));
        wait_idle(&mut d);
        d.net_state = json!({"inspecting": false});
        d.requests.breakpoint_rules.toggle();
        d.due("A", 0.0);
        wait_idle(&mut d);
        let b = &d.requests.breakpoint_rules;
        assert!(b.loaded && b.rules.len() == 1 && b.inspecting == Some(false), "listed with inspection off");
        d.requests.breakpoint_rules.create(None);
        let rules = vec![json!({"id": "old"}), json!({"id": "bp-1", "on": "response"})];
        d.perform("A", DebugAction::BreakpointSet(rules.clone()));
        d.due("A", 100.0);
        wait_idle(&mut d);
        let calls = BP_CALLS.lock().expect("calls").clone();
        assert!(calls.iter().any(|(m, p)| m == "network_breakpoints" && p["rules"] == json!(rules)), "{calls:?}");
        assert!(d.requests.breakpoint_rules.editor.is_none(), "the answer closes the form");
        assert_eq!(d.requests.breakpoint_rules.notice.as_deref(), Some("2 breakpoints set"));
        d.due("A", 200.0);
        wait_idle(&mut d);
        assert!(BP_CALLS.lock().expect("calls").iter().filter(|(m, _)| m == "network_paused").count() >= 2, "listed again after the save");
        assert!(d.requests.breakpoint_rules.loaded);
    }

    /// #708: opening the mock section lists the rules (`network_mocks`); a confirmed save sets
    /// them (`network_mock {rules}`), and its answer closes the form and lists again.
    #[test]
    fn the_mock_editor_lists_and_sets_rules_through_the_worker() {
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), mock_call);
        d.aim("A", false);
        d.perform("A", DebugAction::Showing(Some(PaneId::Network)));
        wait_idle(&mut d);
        d.requests.mocks.toggle();
        d.due("A", 0.0);
        wait_idle(&mut d);
        assert_eq!(d.requests.mocks.rules.len(), 1);
        d.requests.mocks.create(None);
        let rules = vec![json!({"id": "mock-test", "respond": {"status": 418}})];
        d.perform("A", DebugAction::MockSet(rules.clone(), d.requests.mocks.rules.clone()));
        d.due("A", 100.0);
        wait_idle(&mut d);
        let calls = MOCK_CALLS.lock().expect("calls").clone();
        assert!(calls.iter().any(|(m, p)| m == "network_mock" && p["rules"] == json!(rules) && p["expect"].is_array()), "{calls:?}");
        assert!(d.requests.mocks.editor.is_none(), "the answer closes the form");
        assert_eq!(d.requests.mocks.notice.as_deref(), Some("1 mock rule set"));
        d.due("A", 200.0);
        wait_idle(&mut d);
        assert!(MOCK_CALLS.lock().expect("calls").iter().filter(|(m, _)| m == "network_mocks").count() >= 2, "listed again after the save");
    }

    /// #688: the requests listing asks `connections` for bytes, or the Size column reads "—" on
    /// every row. Both the pane's load and its interval listing send the flag.
    #[test]
    fn the_requests_listing_asks_for_bytes() {
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), connections_call);
        d.aim("A", false);
        d.perform("A", DebugAction::Showing(Some(PaneId::Network)));
        wait_idle(&mut d);
        assert!(d.due("A", 0.0).is_some());
        wait_idle(&mut d);
        let sent = std::mem::take(&mut *CONNECTIONS_PARAMS.lock().expect("params"));
        assert!(sent.len() >= 2, "{sent:?}");
        assert!(sent.iter().all(|p| p["bytes"] == true), "{sent:?}");
    }

    /// #662: only the pane on screen loads. The Network pane lists sockets every interval while it
    /// shows; selecting Logs or Tools, or closing the sidebar (no pane), stops it: no listing, and
    /// no wake asked for.
    #[test]
    fn only_the_pane_on_screen_loads_and_network_polls_only_while_shown() {
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), recording_call);
        d.aim("A", false);
        let take = || std::mem::take(&mut *CALLED.lock().expect("calls"));
        d.perform("A", DebugAction::Showing(Some(PaneId::Network)));
        wait_idle(&mut d);
        let first = take();
        for m in ["network_state", "traffic", "network_flows", "connections"] {
            assert!(first.iter().any(|c| c == m), "{m}: {first:?}");
        }
        assert!(d.due("A", 0.0).is_some(), "the Network pane streams");
        wait_idle(&mut d);
        assert!(take().contains(&"connections".to_owned()), "a listing at its interval");
        assert_eq!(d.due("A", 0.5), Some(crate::requests::INTERVAL - 0.5), "the next one waits for its interval");
        for pane in [Some(PaneId::Storage), Some(PaneId::Tools), None] {
            d.perform("A", DebugAction::Showing(pane));
            wait_idle(&mut d);
            take();
            assert_eq!(d.due("A", 10.0), None, "{pane:?}: no listing, no wake");
            wait_idle(&mut d);
            assert!(take().is_empty(), "{pane:?}: nothing asked for");
        }
        // Each pane loads its own data, and nothing else.
        for (pane, want) in [
            (PaneId::Logs, &["logs", "logs_watch"][..]),
            (PaneId::Tools, &["ca_debug_state"]),
            (PaneId::Storage, &["containers"]),
            (PaneId::Processes, &["processes"]),
            (PaneId::Preferences, &["apps"]),
            (PaneId::Memory, &["mem_artifacts", "processes"][..]),
            (PaneId::Database, &["apps"]),
            (PaneId::Certificates, &["certs"]),
        ] {
            d.perform("A", DebugAction::Showing(Some(pane)));
            wait_idle(&mut d);
            // Two lanes answer at once: the order they are called in isn't fixed.
            let mut got = take();
            got.sort();
            let mut want = want.to_vec();
            want.sort_unstable();
            assert_eq!(got, want, "{pane:?}");
        }
        // Android's log is the API's `logs` stream (#656): its Logs pane asks for just that.
        d.aim("B", true);
        d.perform("B", DebugAction::Showing(Some(PaneId::Logs)));
        wait_idle(&mut d);
        assert_eq!(take(), ["logs"]);
        // Its Memory pane loads the processes and the kept artifacts, as iOS's does (#4023).
        d.perform("B", DebugAction::Showing(Some(PaneId::Memory)));
        wait_idle(&mut d);
        let mut got = take();
        got.sort();
        assert_eq!(got, ["mem_artifacts", "processes"]);
    }

    static FAILURE_CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());
    /// What the stand-in device has filed: the crash times it knows, newest last.
    static FILED: Mutex<Vec<(String, u32)>> = Mutex::new(Vec::new());

    fn crash_report(at: &str, pid: u32) -> String {
        sim_guest::dropbox::Entry {
            time: at.into(),
            tag: "data_app_crash".into(),
            kind: sim_guest::dropbox::Kind::Crash,
            process: Some("com.example.app".into()),
            pid: Some(pid),
            package: Some("com.example.app".into()),
            summary: Some("boom".into()),
            text: "Process: com.example.app\n\njava.lang.IllegalStateException: boom\n\tat com.example.app.Main.run(Main.kt:1)".into(),
        }
        .report()
    }

    fn ios_report(at: &str) -> String {
        json!({"procName": "Demo", "captureTime": at}).to_string()
    }

    /// A stand-in Android device: `failures_watch` answers the crashes filed after its cursor (the
    /// number it has seen), `crash_reports` lists every one filed, newest first. A device named
    /// `ios*` answers both as iOS does, an `ios-old*` one has no `failures_watch`; `broken*` fails every
    /// read.
    fn failure_call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        FAILURE_CALLS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), params.clone()));
        let device = params["device"].as_str().unwrap_or_default();
        if device.starts_with("broken") {
            return Err("adb: device offline".into());
        }
        let filed = FILED.lock().map_err(|e| e.to_string())?.clone();
        match method {
            "failures_watch" if device.starts_with("ios-old") => Err("`failures_watch` isn't available on iOS devices".into()),
            "failures_watch" => {
                let seen: usize = params["cursor"].as_str().and_then(|c| c.parse().ok()).unwrap_or(filed.len());
                let ios = device.starts_with("ios");
                let failures: Vec<Value> = filed[seen.min(filed.len())..]
                    .iter()
                    .map(|(at, pid)| {
                        if ios {
                            json!({"at": at, "kind": "crash", "tag": "309", "process": "Demo", "pid": pid,
                        "path": format!("/L/Demo-{at}.ips"), "report": ios_report(at)})
                        } else {
                            json!({"at": at, "tag": "data_app_crash", "process": "com.example.app", "pid": pid, "summary": "boom",
                        "report": crash_report(at, *pid)})
                        }
                    })
                    .collect();
                Ok(json!({"cursor": filed.len().to_string(), "failures": failures}))
            }
            "crash_reports" if device.starts_with("ios") => Ok(json!(
                filed.iter().rev().map(|(at, _)| json!({"path": format!("/L/Demo-{at}.ips"), "text": ios_report(at)})).collect::<Vec<_>>()
            )),
            "crash_reports" => Ok(json!(filed.iter().rev().map(|(at, pid)| crash_report(at, *pid)).collect::<Vec<_>>())),
            _ => Ok(json!({})),
        }
    }

    /// The failure feed's tests share the stand-in's state: one at a time.
    static FAILURE_TESTS: Mutex<()> = Mutex::new(());

    fn failure_window(filed: &[(&str, u32)]) -> (Debug, impl Fn() -> Vec<(String, Value)>) {
        *FILED.lock().expect("filed") = filed.iter().map(|(a, p)| ((*a).to_owned(), *p)).collect();
        FAILURE_CALLS.lock().expect("calls").clear();
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), failure_call);
        (d, || std::mem::take(&mut *FAILURE_CALLS.lock().expect("calls")))
    }

    fn quiet(d: &mut Debug) {
        drain_until(d, "the follow read is back", |d| !d.failures_follow.polling());
        wait_idle(d);
    }

    /// #4018: a crash from before the page opened is listed. The cursor is taken first, then the
    /// list, so one filed between the two is in one of them and counted once.
    #[test]
    fn the_failures_page_lists_a_crash_from_before_it_opened() {
        let _one = FAILURE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let (mut d, take) = failure_window(&[("2026-12-12 09:15:42", 1)]);
        d.aim("A", true);
        d.set_page(Some(PaneId::Failures));
        assert!(d.failures.status().is_some_and(|s| s.starts_with("Reading")), "not \"No failures yet\" while it reads");
        wait_idle(&mut d);
        let calls = take();
        assert_eq!(calls.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(), ["failures_watch", "crash_reports"], "the cursor first");
        assert_eq!(calls[0].1, json!({"device": "A"}));
        assert_eq!(d.failures.rows().len(), 1);
        assert_eq!(d.failures.rows()[0].count, 1);
        assert!(d.failures.selected().is_some(), "the newest group is selected, its report in the page");
        // Reload starts over and counts the same crash once.
        d.reload("A");
        wait_idle(&mut d);
        assert_eq!(d.failures.rows()[0].count, 1);
    }

    /// #4018: one that arrives while the page is open appears with no press, from the cursor, on a
    /// poll that never counts as busy; hiding the page ends the poll.
    #[test]
    fn a_crash_while_the_failures_page_is_open_appears_and_hiding_ends_the_poll() {
        let _one = FAILURE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let (mut d, take) = failure_window(&[("2026-12-12 09:15:42", 1)]);
        d.aim("A", true);
        d.set_page(Some(PaneId::Failures));
        wait_idle(&mut d);
        take();
        assert_eq!(d.due_host(0.0), Some(crate::failures_pane::POLL), "it asks to be woken");
        assert!(take().is_empty(), "an interval from opening");
        FILED.lock().expect("filed").push(("2026-12-12 09:40:00".into(), 2));
        let wake = d.due_host(crate::failures_pane::POLL);
        assert_eq!(wake, Some(crate::failures_pane::POLL));
        assert_eq!(d.busy, 0, "a follow read is quiet");
        quiet(&mut d);
        assert_eq!(take(), [("failures_watch".to_owned(), json!({"device": "A", "cursor": "1", "wait_ms": 0}))]);
        assert_eq!(d.failures.rows()[0].count, 2, "the new crash is in its group");
        // One read at a time, and the next after an interval.
        d.due_host(crate::failures_pane::POLL + 1.0);
        assert!(take().is_empty());
        d.due_host(crate::failures_pane::POLL * 2.0);
        quiet(&mut d);
        assert_eq!(take().len(), 1);
        // Hidden: no wake, no call, and an answer still out is dropped.
        d.due_host(crate::failures_pane::POLL * 3.0);
        d.set_page(None);
        assert_eq!(d.due_host(crate::failures_pane::POLL * 4.0), None);
        std::thread::sleep(std::time::Duration::from_millis(50));
        d.drain();
        let before = d.failures.rows()[0].count;
        FILED.lock().expect("filed").push(("2026-12-12 09:50:00".into(), 3));
        assert_eq!(d.due_host(100.0), None);
        d.drain();
        assert_eq!(d.failures.rows()[0].count, before);
        assert!(take().iter().filter(|(m, _)| m == "failures_watch").count() <= 1, "nothing polls once it's hidden");
    }

    /// #5166: an iPhone's page follows `failures_watch` too, and a crash the list already had is
    /// counted once. A read that fails is said in the page.
    #[test]
    fn an_ios_failures_page_follows_the_feed_after_one_listing() {
        let _one = FAILURE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let (mut d, take) = failure_window(&[("2026-12-12 09:15:42", 1)]);
        d.aim("ios-1", false);
        d.set_page(Some(PaneId::Failures));
        wait_idle(&mut d);
        assert_eq!(take().iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(), ["failures_watch", "crash_reports"]);
        assert_eq!((d.failures.rows().len(), d.failures.rows()[0].kind), (1, "ios"));
        FILED.lock().expect("filed").push(("2026-12-12 09:40:00".into(), 2));
        assert_eq!(d.due_host(0.0), Some(crate::failures_pane::POLL));
        d.due_host(crate::failures_pane::POLL);
        quiet(&mut d);
        assert_eq!(take().iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(), ["failures_watch"], "the list is read once");
        assert_eq!(d.failures.rows().iter().map(|r| r.count).sum::<usize>(), 2);
        assert_eq!(d.failures.note(), None);
        // One without the feed lists what there is and says that it doesn't follow.
        d.aim("ios-old", false);
        d.due_host(20.0);
        wait_idle(&mut d);
        assert_eq!(take().len(), 2);
        assert!(d.failures.status().is_none(), "{:?}", d.failures.status());
        assert!(d.failures.rows().iter().any(|r| r.devices.iter().any(|v| v == "ios-old")));
        let note = d.failures.note().expect("a note").to_owned();
        assert!(note.contains("don't appear by themselves") && note.contains("isn't available"), "{note}");
        d.due_host(40.0);
        assert!(take().is_empty(), "nothing to follow");
        // A device that can't answer: the page says so.
        d.aim("broken-1", false);
        d.due_host(50.0);
        wait_idle(&mut d);
        let said = d.failures.status().expect("a status");
        assert!(said.contains("device offline") && !said.starts_with("No failures yet"), "{said}");
    }

    /// A device switch lets go of the feed: the new device is read, and the old one's late answer is
    /// dropped.
    #[test]
    fn switching_device_restarts_the_failures_feed_and_drops_a_late_answer() {
        let _one = FAILURE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let (mut d, take) = failure_window(&[("2026-12-12 09:15:42", 1)]);
        d.aim("A", true);
        d.set_page(Some(PaneId::Failures));
        wait_idle(&mut d);
        take();
        d.aim("B", true);
        d.due_host(1.0);
        wait_idle(&mut d);
        let calls = take();
        assert_eq!(
            calls.iter().map(|(m, p)| (m.as_str(), p["device"].as_str().unwrap_or_default())).collect::<Vec<_>>(),
            [("failures_watch", "B"), ("crash_reports", "B")]
        );
        assert!(!d.failures_follow.accepts("A", u64::MAX), "A's answers are no longer the feed's");
        assert_eq!(d.failures.rows()[0].devices, ["A", "B"]);
    }

    static CERT_CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());

    /// A stand-in for the certificate methods: one added CA, an install that works and a removal
    /// the device refuses.
    fn cert_call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        CERT_CALLS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), params.clone()));
        match method {
            "certs" => Ok(json!({"certs": [{"sha256": "ab", "label": "Root", "store": "user", "removable": true}],
                "inspection_ca": {"trusted": false}, "notes": []})),
            "cert_install" => Ok(json!({"installed": true, "already": false, "label": "Example Root CA", "note": "until reboot"})),
            "cert_remove" => Err("the device refused".into()),
            _ => Ok(json!([])),
        }
    }

    /// The Certificates pane lists the device's CAs; Install reads the file here and sends its
    /// certificate (and, on Android, the scope), then lists again; a failure shows in the pane.
    #[test]
    fn the_certificates_pane_installs_and_removes_through_the_api() {
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), cert_call);
        d.aim("A", true);
        let take = || std::mem::take(&mut *CERT_CALLS.lock().expect("calls"));
        d.perform("A", DebugAction::Showing(Some(PaneId::Certificates)));
        wait_idle(&mut d);
        assert_eq!(take().iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(), ["certs"]);
        assert!(d.certs.listed && d.certs.rows.len() == 1 && d.certs.rows[0].removable);

        // No path: nothing is asked for.
        d.perform("A", DebugAction::CertInstall);
        wait_idle(&mut d);
        assert!(take().is_empty());
        assert!(d.certs.error.as_deref().is_some_and(|e| e.contains("path")));

        let dir = std::env::temp_dir().join(format!("simee-desktop-certs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let pem = dir.join("root.pem");
        std::fs::write(&pem, crate::data::tests::ROOT_PEM).expect("pem");
        d.certs.path = rune::TextEdit::new(pem.display().to_string());
        d.certs.user_scope = true;
        d.perform("A", DebugAction::CertInstall);
        wait_idle(&mut d);
        let calls = take();
        assert_eq!(calls.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(), ["cert_install", "certs"]);
        assert_eq!(calls[0].1["scope"], json!("user"));
        assert_eq!(calls[0].1["device"], json!("A"));
        assert!(calls[0].1["pem"].as_str().is_some_and(|p| p.starts_with("-----BEGIN CERTIFICATE-----")));
        assert_eq!(d.certs.status.as_deref(), Some("Example Root CA installed: until reboot"));
        assert!(d.certs.error.is_none() && d.certs.path.text.is_empty(), "the field clears once it's installed");

        d.perform("A", DebugAction::CertRemove("ab".into()));
        wait_idle(&mut d);
        let calls = take();
        assert_eq!(calls[0], ("cert_remove".to_owned(), json!({"fingerprint": "ab", "device": "A"})));
        assert_eq!(d.certs.error.as_deref(), Some("the device refused"));
        std::fs::remove_dir_all(dir).ok();
    }

    /// Every `logs` call a test's [`logcat_call`] answered: the device it was for and its params.
    static LOG_CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());
    static LOG_GATE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);

    /// A stand-in for the API's `logs`: one line naming the device it was asked for. The device
    /// `slow-log` answers once `LOG_GATE` opens.
    fn logcat_call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        let device = params["device"].as_str().unwrap_or_default().to_owned();
        if method != "logs" {
            return Ok(json!([]));
        }
        LOG_CALLS.lock().map_err(|e| e.to_string())?.push((device.clone(), params.clone()));
        if device == "slow-log"
            && let Some(gate) = LOG_GATE.lock().map_err(|e| e.to_string())?.take()
        {
            gate.recv().ok();
        }
        // Android's answer: an object with its `lines`, no cursor.
        Ok(json!({"lines": [format!("{device} line")], "buffers": ["main"], "cleared": false, "backend_used": "native"}))
    }

    fn log_calls(device: &str) -> usize {
        LOG_CALLS.lock().expect("calls").iter().filter(|(d, _)| d == device).count()
    }

    /// The Accessibility pane's read: on the slow lane; a failure for a device no longer on the
    /// stage is dropped, the stage device's is shown, and a read with no worker says so (#671).
    #[test]
    fn a11y_read_errors_are_the_stage_devices_and_an_unqueued_read_fails() {
        fn call(_: &mut Session, method: &str, _: &Value) -> Result<Value, String> {
            match method {
                "watch" => Err("observe: timed out".into()),
                _ => Ok(json!({})),
            }
        }
        assert_eq!(Tag::Observe.lane(), Lane::Slow);
        // No worker: the read never goes out.
        let mut d = Debug { pane: Some(PaneId::Accessibility), ..Debug::default() };
        d.load("A");
        assert!(!d.a11y.reading);
        assert_eq!(d.a11y.error_on(Some("A")), Some("the debug worker isn't running"));
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), call);
        d.pane = Some(PaneId::Accessibility);
        d.for_udid = Some("B".into());
        // A's read fails after the switch to B: dropped.
        d.load("A");
        assert!(d.a11y.reading);
        drain_until(&mut d, "A's read settles", |d| d.busy == 0);
        assert_eq!(d.a11y.error, None, "another device's failure");
        // B's own failure shows, on B only.
        d.load("B");
        drain_until(&mut d, "B's read settles", |d| d.busy == 0);
        assert!(!d.a11y.reading);
        assert_eq!(d.a11y.error_on(Some("B")), Some("observe: timed out"));
        assert_eq!(d.a11y.error_on(Some("A")), None);
    }

    static FEED_CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());

    /// A stand-in for `watch`: a join answers a whole frame and cursor `1:0`, a poll an empty feed.
    fn feed_call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        if method != "watch" {
            return Ok(json!({}));
        }
        let device = params["device"].as_str().unwrap_or_default().to_owned();
        FEED_CALLS.lock().map_err(|e| e.to_string())?.push((device.clone(), params.clone()));
        let frame = serde_json::to_value(crate::a11y_pane::demo_frame(false, &device, 100, 200)).map_err(|e| e.to_string())?;
        Ok(match params.get("cursor") {
            None => json!({"cursor": "1:0", "frames": [frame]}),
            Some(c) => json!({"cursor": c, "frames": []}),
        })
    }

    fn feed_calls(device: &str) -> Vec<Value> {
        FEED_CALLS.lock().expect("calls").iter().filter(|(d, _)| d == device).map(|(_, p)| p.clone()).collect()
    }

    /// The Accessibility pane follows `watch` while it shows (#4019): a join, then polls from its
    /// cursor, one at a time; hiding the pane lets the feed go and nothing is asked after; the
    /// pane showing again joins again.
    #[test]
    fn the_accessibility_pane_follows_the_feed_only_while_it_shows() {
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), feed_call);
        d.aim("feed-A", false);
        d.set_pane(Some(PaneId::Accessibility));
        d.reload("feed-A");
        // The reload also reads the screen reader's state, which does count as busy.
        drain_until(&mut d, "the join and the reader's state land", |d| d.a11y.cursor.is_some() && d.busy == 0);
        assert!(d.a11y.model.frame().is_some());
        // A poll goes at once, and only one at a time.
        assert!(d.due("feed-A", 10.0).is_some());
        assert_eq!(d.due("feed-A", 10.1).map(|s| s > 0.0), Some(true));
        assert_eq!(d.busy, 0, "a follow poll is quiet: the header doesn't blink");
        drain_until(&mut d, "the poll lands", |d| d.a11y.out.is_none());
        assert_eq!(d.busy, 0);
        let asked = feed_calls("feed-A");
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert_eq!(asked[1]["cursor"], "1:0");
        // Too soon for the next poll; then it goes.
        let before = feed_calls("feed-A").len();
        d.due("feed-A", 10.2);
        assert_eq!(feed_calls("feed-A").len(), before);
        // The pane hides: the feed is stopped, and nothing more is asked.
        d.set_pane(None);
        assert!(d.due("feed-A", 20.0).is_none());
        drain_until(&mut d, "the stop lands", |d| d.busy == 0);
        let asked = feed_calls("feed-A");
        assert_eq!(asked.last().map(|p| p["stop"].clone()), Some(json!(true)), "{asked:?}");
        assert_eq!(d.a11y.cursor, None);
        let n = asked.len();
        d.due("feed-A", 30.0);
        drain_until(&mut d, "idle", |d| d.busy == 0);
        assert_eq!(feed_calls("feed-A").len(), n, "a hidden pane has no feed");
        // A window out of sight lets go too, and showing it again joins again.
        d.set_pane(Some(PaneId::Accessibility));
        d.reload("feed-A");
        drain_until(&mut d, "joined again", |d| d.a11y.cursor.is_some());
        d.camera_tick(Some("feed-A"), false);
        assert_eq!(d.a11y.cursor, None);
        assert!(d.due("feed-A", 40.0).is_some(), "visible again: it joins");
        drain_until(&mut d, "rejoined", |d| d.a11y.cursor.is_some());
    }

    /// A stand-in for a phone with TalkBack on: `accessibility` reads or sets it, a move answers the
    /// element, and Activate is refused.
    fn reader_call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        match (method, params["action"].as_str()) {
            ("accessibility", _) => {
                let on = params.get("talkback").and_then(Value::as_bool).unwrap_or(true);
                Ok(json!({"fields": {"talkback": {"supported": true, "value": on}, "voiceover": {"supported": false}}}))
            }
            ("screen_reader_nav", Some("next")) => Ok(json!({"moved": true, "focused": {"announcement": "On, Wi-Fi, Switch"}})),
            ("screen_reader_nav", _) => Err("TalkBack is off".into()),
            _ => Ok(json!({})),
        }
    }

    /// The Accessibility pane's screen reader controls (#673): the state is read with the tree, a
    /// move's answer is what it says, a failure stays in the pane, and a device change forgets all.
    #[test]
    fn the_screen_reader_controls_read_set_and_move_the_devices_reader() {
        use crate::reader_controls::Op;
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), reader_call);
        d.aim("pixel", true);
        d.set_pane(Some(PaneId::Accessibility));
        d.reload("pixel");
        assert!(!d.reader.moves(), "not before it was read");
        drain_until(&mut d, "the state lands", |d| d.reader.out == 0);
        assert!(d.reader.on == Some(true) && d.reader.moves());
        d.perform("pixel", DebugAction::Reader(Op::Move("next")));
        assert!(!d.reader.moves(), "one at a time");
        drain_until(&mut d, "the move lands", |d| d.reader.out == 0);
        assert_eq!(d.reader.says.as_deref(), Some("On, Wi-Fi, Switch"));
        d.perform("pixel", DebugAction::Reader(Op::Move("activate")));
        drain_until(&mut d, "the refusal lands", |d| d.reader.out == 0);
        assert_eq!(d.reader.error.as_deref(), Some("TalkBack is off"));
        d.perform("pixel", DebugAction::Reader(Op::Set(false)));
        drain_until(&mut d, "off", |d| d.reader.out == 0);
        assert!(d.reader.on == Some(false) && d.reader.says.is_none() && d.reader.error.is_none());
        d.aim("other", true);
        assert_eq!(d.reader.on, None);
    }

    /// A stand-in for an iPhone with VoiceOver on, whose feed's next poll finds another screen.
    fn outline_call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        let mut frame = serde_json::to_value(crate::a11y_pane::demo_frame(false, "phone", 100, 200)).map_err(|e| e.to_string())?;
        let row = frame["windows"][0]["root"]["children"][2]["children"][1].clone();
        Ok(match method {
            "accessibility" => json!({"fields": {"voiceover": {"supported": true, "value": true}}}),
            "screen_reader_nav" => json!({"moved": true, "focused": {"window": 1, "key": row["key"], "label": row["label"],
                "bounds": row["bounds"], "announcement": "Bluetooth, On"}}),
            "watch" if params["cursor"].is_null() => json!({"cursor": "1:0", "frames": [frame]}),
            "watch" => {
                frame["captured_ns"] = json!(sim_hostclock::mono_ns());
                frame["read_ms"] = json!(0);
                frame["windows"][0]["root"]["children"] = json!([]);
                json!({"cursor": "2:0", "reset": true, "frames": [frame]})
            }
            _ => json!({}),
        })
    }

    /// A move's element is outlined from the answer and the feed's frame (#6047), and the next poll
    /// that finds another screen ends it.
    #[test]
    fn a_reader_moves_outline_lasts_until_the_feed_shows_another_screen() {
        use crate::reader_controls::Op;
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), outline_call);
        d.aim("phone", false);
        d.set_pane(Some(PaneId::Accessibility));
        d.reload("phone");
        drain_until(&mut d, "the state and the tree land", |d| d.reader.moves() && d.a11y.cursor.is_some());
        assert_eq!(d.reader.outlined(), None, "nothing was moved here yet");
        d.perform("phone", DebugAction::Reader(Op::Move("next")));
        drain_until(&mut d, "the move lands", |d| d.reader.out == 0);
        assert!(d.reader.outlined().is_some());
        d.due("phone", 10.0);
        drain_until(&mut d, "the poll lands", |d| d.a11y.out.is_none());
        assert_eq!(d.reader.outlined(), None);
        assert!(d.reader.says.is_some(), "what it said last stays");
    }

    /// A device change while a poll is out (#4019): the old feed is stopped with its cursor, the
    /// late answer isn't applied, and the new device joins its own.
    #[test]
    fn a_device_change_stops_the_feed_drops_the_late_answer_and_joins_the_new_one() {
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), feed_call);
        d.aim("feed-C", false);
        d.set_pane(Some(PaneId::Accessibility));
        d.reload("feed-C");
        drain_until(&mut d, "C joins", |d| d.a11y.cursor.is_some());
        d.due("feed-C", 10.0);
        assert!(d.a11y.out.is_some(), "a poll is out");
        d.aim("feed-D", false);
        assert_eq!(d.a11y.cursor, None);
        assert!(d.a11y.model.frame().is_none(), "C's tree is gone");
        d.reload("feed-D");
        drain_until(&mut d, "D joins", |d| d.a11y.cursor.is_some() && d.busy == 0);
        let c = feed_calls("feed-C");
        assert_eq!(c.last().map(|p| (p["stop"].clone(), p["cursor"].clone())), Some((json!(true), json!("1:0"))), "{c:?}");
        assert_eq!(d.a11y.device.as_deref(), Some("feed-D"), "C's late answer wasn't applied");
        assert_eq!(feed_calls("feed-D").len(), 1, "D joined once");
    }

    /// Drains `d` until `done`, failing after 5 s.
    fn drain_until(d: &mut Debug, what: &str, done: impl Fn(&Debug) -> bool) {
        let start = std::time::Instant::now();
        while !done(d) {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "{what}");
            d.drain();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Every call [`ios_live_call`] answered: the device, the method and its params.
    static LIVE_CALLS: Mutex<Vec<(String, String, Value)>> = Mutex::new(Vec::new());

    /// A stand-in for an iOS device whose log gains a line per read and whose process 2 ends and a
    /// process 9 starts after the first list: the `ios-live-*` devices.
    fn ios_live_call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        let device = params["device"].as_str().unwrap_or_default().to_owned();
        let mut calls = LIVE_CALLS.lock().map_err(|e| e.to_string())?;
        let nth = calls.iter().filter(|(d, m, _)| *d == device && m == method).count();
        calls.push((device.clone(), method.to_owned(), params.clone()));
        let proc = |pid: i32, cpu: f64| json!({"pid": pid, "ppid": 1, "cpu": cpu, "rss_kb": 10, "elapsed": "00:01", "name": format!("p{pid}"), "path": ""});
        match method {
            // The cursor is taken first (`c0`); each follow from `c<n>` answers the one new line and `c<n+1>`.
            // A `missed-` device's feed says lines were lost on its second follow.
            "logs_watch" => match params["cursor"].as_str() {
                None => Ok(json!({"cursor": "c0", "lines": []})),
                Some(c) => {
                    let n = c[1..].parse::<usize>().unwrap_or(0) + 1;
                    let lost = device.starts_with("ios-live-missed") && n == 2;
                    Ok(json!({"cursor": format!("c{n}"), "lines": [format!("line {n}")], "missed": lost}))
                }
            },
            // The pane's own read, and the window a missed answer reads again: the newest three lines.
            "logs" => {
                let n = calls.iter().filter(|(d, m, p)| *d == device && m == "logs_watch" && p["cursor"].is_string()).count();
                Ok(json!((n.saturating_sub(2)..=n).map(|i| format!("line {i}")).collect::<Vec<_>>()))
            }
            "processes" if nth == 0 => Ok(json!([proc(1, 1.0), proc(2, 2.0), proc(3, 3.0)])),
            "processes" => Ok(json!([proc(9, 0.5), proc(3, 4.0), proc(1, 1.5)])),
            _ => Ok(json!([])),
        }
    }

    fn live_calls(device: &str, method: &str) -> usize {
        LIVE_CALLS.lock().expect("calls").iter().filter(|(d, m, _)| d == device && m == method).count()
    }

    fn live_window(device: &str, pane: PaneId) -> Debug {
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), ios_live_call);
        d.aim(device, false);
        d.perform(device, DebugAction::Showing(Some(pane)));
        drain_until(&mut d, "the first read", |d| d.busy == 0);
        d
    }

    /// The iOS Logs pane follows the device's log with no press: a new line shows after a check
    /// an interval later, once, quietly, and the first read asked for the kept stream.
    #[test]
    fn the_ios_log_follows_while_its_pane_shows() {
        let dev = "ios-live-log";
        let mut d = live_window(dev, PaneId::Logs);
        assert_eq!(d.log_view.logs, ["line 0"]);
        let first = |method: &str| LIVE_CALLS.lock().expect("calls").iter().find(|(x, m, _)| x == dev && m == method).map(|c| c.2.clone());
        assert_eq!(first("logs").map(|p| p["stream"].clone()), Some(json!(true)), "the first read asked for the kept stream");
        assert_eq!(first("logs_watch").map(|p| p["cursor"].clone()), Some(Value::Null), "after taking the cursor");
        assert_eq!(live_calls(dev, "logs_watch"), 1);
        // The first check only sets the clock: the first read is the pane's own.
        assert_eq!(d.due(dev, 10.0), Some(crate::requests::INTERVAL));
        assert_eq!(live_calls(dev, "logs"), 1);
        assert!(d.due(dev, 11.0).is_some_and(|w| w > 0.0), "not due yet");
        assert_eq!(live_calls(dev, "logs"), 1);
        d.due(dev, 12.0);
        assert_eq!(d.busy, 0, "a follow read isn't a busy mark");
        drain_until(&mut d, "a new line", |d| d.log_view.logs.len() == 2);
        assert_eq!(d.log_view.logs, ["line 0", "line 1"]);
        d.due(dev, 14.0);
        drain_until(&mut d, "another", |d| d.log_view.logs.len() == 3);
        assert_eq!(d.log_view.logs, ["line 0", "line 1", "line 2"], "the shared lines aren't repeated");
        let watches: Vec<Value> = LIVE_CALLS
            .lock()
            .expect("calls")
            .iter()
            .filter(|(x, m, _)| x == dev && m == "logs_watch")
            .map(|c| c.2["cursor"].clone())
            .collect();
        assert_eq!(watches, [Value::Null, json!("c0"), json!("c1")], "each follow reads from the cursor the last answered");
        assert_eq!(live_calls(dev, "logs"), 1, "no window read follows: the cursor does");
        // "Last 2m" is more history, then the follow goes on from there.
        d.perform(dev, DebugAction::Logs("2m"));
        drain_until(&mut d, "the longer window", |d| live_calls(dev, "logs") == 2 && d.busy == 0);
        assert_eq!(d.log_view.logs, ["line 0", "line 1", "line 2"]);
    }

    /// A feed that lost lines (`missed`) reads the last 30 s again once, and follows on by cursor.
    #[test]
    fn a_missed_answer_reads_the_window_again_and_the_follow_goes_on() {
        let dev = "ios-live-missed";
        let mut d = live_window(dev, PaneId::Logs);
        d.due(dev, 10.0);
        d.due(dev, 12.0);
        drain_until(&mut d, "the first follow", |d| d.log_view.logs.len() == 2);
        d.due(dev, 14.0);
        drain_until(&mut d, "the window read the missed answer asked for", |_| live_calls(dev, "logs") == 2);
        drain_until(&mut d, "its lines", |d| d.log_view.tail_pending == 0 && d.log_view.logs.len() == 3);
        d.due(dev, 16.0);
        drain_until(&mut d, "the follow after it", |_| live_calls(dev, "logs_watch") == 4);
        let last = LIVE_CALLS.lock().expect("calls").iter().rfind(|(x, m, _)| x == dev && m == "logs_watch").map(|c| c.2["cursor"].clone());
        assert_eq!(last, Some(json!("c2")), "from the cursor the missed answer gave");
        assert_eq!(d.busy, 0);
    }

    /// A list that can't be read says how old it is.
    #[test]
    fn a_stale_process_list_says_when_it_was_read() {
        let dev = "ios-live-age";
        let mut d = live_window(dev, PaneId::Processes);
        d.due(dev, 10.0);
        d.due(dev, 12.5);
        drain_until(&mut d, "the timed read", |d| d.proc_read == Some(12.5));
        // Reads that fail from then on leave the list as it was, marked.
        d.proc_stale = true;
        d.clock = 27.5;
        assert_eq!(processes_title(&d), "PROCESSES (3, last read failed, read 15 s ago)");
        d.proc_stale = false;
        assert_eq!(processes_title(&d), "PROCESSES (3)");
    }

    /// The process list is read again while its pane shows: an ended process leaves, the rest keep
    /// their rows, and a new one goes last; a failed read marks the list stale and says nothing.
    #[test]
    fn the_process_list_follows_while_its_pane_shows() {
        let dev = "ios-live-procs";
        let mut d = live_window(dev, PaneId::Processes);
        assert_eq!(d.processes.iter().map(|p| p.pid).collect::<Vec<_>>(), [1, 2, 3]);
        d.due(dev, 10.0);
        assert_eq!(live_calls(dev, "processes"), 1);
        d.due(dev, 12.0);
        assert_eq!(live_calls(dev, "processes"), 1, "not before PROC_POLL");
        d.due(dev, 12.5);
        drain_until(&mut d, "the timed read", |_| live_calls(dev, "processes") == 2);
        assert_eq!(d.busy, 0, "a timed read isn't a busy mark");
        drain_until(&mut d, "the next list", |d| d.processes.len() == 3 && d.processes[1].pid == 3);
        assert_eq!(d.processes.iter().map(|p| p.pid).collect::<Vec<_>>(), [1, 3, 9], "2 ended, 9 is last");
        assert_eq!(d.processes[0].cpu, 1.5, "the figures are the new read's");
        assert!(!d.proc_stale);
    }

    /// No pane on screen: no timed read of either kind; and a device's late answer isn't shown
    /// under another.
    #[test]
    fn a_hidden_pane_makes_no_reads_and_a_device_switch_drops_late_ones() {
        let dev = "ios-live-hidden";
        let mut d = live_window(dev, PaneId::Processes);
        d.due(dev, 10.0);
        d.perform(dev, DebugAction::Showing(None));
        let before = LIVE_CALLS.lock().expect("calls").len();
        assert_eq!(d.due(dev, 100.0), None);
        assert_eq!(d.due(dev, 200.0), None);
        assert_eq!(LIVE_CALLS.lock().expect("calls").len(), before);
        // A read out when the pane hides, or the device changes, isn't applied.
        d.perform(dev, DebugAction::Showing(Some(PaneId::Processes)));
        d.due(dev, 300.0);
        d.due(dev, 303.0);
        d.aim("ios-live-other", false);
        std::thread::sleep(std::time::Duration::from_millis(100));
        d.drain();
        assert!(d.processes.is_empty(), "the old device's list isn't shown under the new one");
    }

    /// A window's data on `device`, showing `pane`, its `logs` answered by [`logcat_call`].
    fn logging(device: &str, android: bool, pane: Option<PaneId>) -> Debug {
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), logcat_call);
        d.aim(device, android);
        d.pane = pane;
        d
    }

    /// #1618: a log read that finds the same lines is no change: the window isn't redrawn for it.
    #[test]
    fn a_log_read_of_the_same_lines_changes_nothing() {
        let mut d = logging("log-same", true, Some(PaneId::Logs));
        d.due("log-same", 0.0);
        let mut seen = false;
        let start = std::time::Instant::now();
        while !seen {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the read");
            seen = d.drain().0;
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(d.log_view.logs, ["log-same line"]);
        d.due("log-same", 100.0);
        std::thread::sleep(std::time::Duration::from_millis(200));
        let (changed, _) = d.drain();
        assert!(!changed, "the same lines redrew the window");
        assert_eq!(d.log_view.logs, ["log-same line"]);
    }

    /// #656: two windows, each with its own Debug and API lanes, read the guest log of the device
    /// each shows, at once; neither sees the other's lines, and a read is no busy mark.
    #[test]
    fn two_android_windows_each_read_their_own_devices_log() {
        let (mut a, mut b) = (logging("log-a", true, Some(PaneId::Logs)), logging("log-b", true, Some(PaneId::Logs)));
        assert_eq!(a.due("log-a", 0.0), Some(crate::requests::INTERVAL));
        assert_eq!(b.due("log-b", 0.0), Some(crate::requests::INTERVAL));
        assert_eq!(a.busy + b.busy, 0, "a log read isn't a busy mark");
        drain_until(&mut a, "a's log", |d| !d.log_view.logs.is_empty());
        drain_until(&mut b, "b's log", |d| !d.log_view.logs.is_empty());
        assert_eq!(a.log_view.logs, ["log-a line"]);
        assert_eq!(b.log_view.logs, ["log-b line"]);
        let calls = LOG_CALLS.lock().expect("calls");
        let asked = calls.iter().find(|(d, _)| d == "log-a").expect("a asked");
        assert_eq!(asked.1, json!({"stream": true, "last": "1d", "lines": TAIL_LINES, "device": "log-a"}));
        assert_eq!(calls.iter().filter(|(d, _)| d == "log-a" || d == "log-b").count(), 2, "one read each");
    }

    /// The log is read again every interval while a pane shows it (Logs, or Android's Tools pane
    /// with its last lines), and not at all once nothing does or on iOS (whose log loads by its
    /// buttons).
    #[test]
    fn the_log_is_read_while_a_pane_shows_it_and_not_otherwise() {
        let mut d = logging("log-c", true, Some(PaneId::Logs));
        assert!(d.due("log-c", 10.0).is_some());
        drain_until(&mut d, "the first read", |d| log_calls("log-c") == 1 && d.log_view.tail_pending == 0);
        assert_eq!(d.due("log-c", 11.0), Some(1.0), "not due yet");
        assert_eq!(log_calls("log-c"), 1);
        assert!(d.due("log-c", 12.1).is_some());
        drain_until(&mut d, "the second read", |d| log_calls("log-c") == 2 && d.log_view.tail_pending == 0);

        // Nothing shows it: nothing is asked for, however long the window runs.
        for pane in [None, Some(PaneId::Storage)] {
            d.pane = pane;
            for t in [20.0, 50.0, 500.0] {
                assert_eq!(d.due("log-c", t), None, "{pane:?} {t}");
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(log_calls("log-c"), 2, "no read for a log nobody shows");

        // The Tools pane's last lines show it with no Logs pane open, and read at once.
        d.pane = Some(PaneId::Tools);
        assert!(d.due("log-c", 600.0).is_some());
        drain_until(&mut d, "the Tools pane's read", |d| log_calls("log-c") == 3 && d.log_view.tail_pending == 0);

        // Neighbor: an iOS device's Tools pane doesn't read the log, and its Logs pane follows it
        // by its own reads ([`the_ios_log_follows_while_its_pane_shows`]), not by this stream: the
        // first check only starts its clock.
        let mut ios = logging("log-ios", false, Some(PaneId::Tools));
        assert_eq!(ios.due("log-ios", 0.0), None);
        let mut ios = logging("log-ios", false, Some(PaneId::Logs));
        assert_eq!(ios.due("log-ios", 0.0), Some(crate::requests::INTERVAL));
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(log_calls("log-ios"), 0);
    }

    /// A read still running holds the next one back: a slow adb isn't asked again every interval.
    #[test]
    fn a_slow_log_read_holds_the_next_one_back() {
        let (release, gate) = mpsc::channel::<()>();
        *LOG_GATE.lock().expect("gate") = Some(gate);
        let mut d = logging("slow-log", true, Some(PaneId::Logs));
        d.due("slow-log", 0.0);
        let start = std::time::Instant::now();
        while log_calls("slow-log") == 0 {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the read started");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        d.due("slow-log", 2.5);
        d.due("slow-log", 5.0);
        assert_eq!(log_calls("slow-log"), 1, "one read in flight");
        release.send(()).expect("release");
        drain_until(&mut d, "the read", |d| !d.log_view.logs.is_empty());
        d.due("slow-log", 7.5);
        drain_until(&mut d, "the next read", |d| log_calls("slow-log") == 2 && d.log_view.tail_pending == 0);
    }

    /// Another device's log never shows under this one's name: the lines clear with the aim.
    #[test]
    fn aiming_at_another_device_drops_the_log_of_the_last() {
        let mut d = logging("log-d", true, Some(PaneId::Logs));
        d.log_view.logs = vec!["log-d line".into()];
        d.aim("log-e", true);
        assert!(d.log_view.logs.is_empty());
    }

    static LEAKS_GATE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);

    /// `mem_leaks` waits on `LEAKS_GATE` (a large app's minutes-long run); the rest answer at once.
    fn slow_leaks_call(_: &mut Session, method: &str, _: &Value) -> Result<Value, String> {
        if method == "mem_leaks"
            && let Some(gate) = LEAKS_GATE.lock().map_err(|e| e.to_string())?.take()
        {
            gate.recv().ok();
            return Ok(json!({"leak_count": 0}));
        }
        Ok(json!([]))
    }

    /// A memory tool runs on a lane of its own: a slow `mem_leaks` doesn't hold up the Network
    /// pane's listings, which keep refreshing while it runs.
    #[test]
    fn a_slow_leaks_run_does_not_block_a_network_refresh() {
        let (release, gate) = mpsc::channel::<()>();
        *LEAKS_GATE.lock().expect("gate") = Some(gate);
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), slow_leaks_call);
        d.aim("A", false);
        d.perform("A", DebugAction::Mem(crate::data::Tool::Leaks, 812));
        d.perform("A", DebugAction::Showing(Some(PaneId::Network)));
        let start = std::time::Instant::now();
        let settle = |d: &mut Debug, what: &str| {
            while d.busy > 1 || d.sockets_pending > 0 {
                assert!(start.elapsed() < std::time::Duration::from_secs(5), "{what} while leaks runs");
                d.drain();
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        settle(&mut d, "the Network pane listed");
        assert!(d.mem.running.is_some(), "leaks is still running");
        assert!(d.due("A", 100.0).is_some());
        assert_eq!(d.sockets_pending, 1, "a refresh asked for");
        settle(&mut d, "the refresh came back");
        assert!(d.mem.running.is_some() && d.busy == 1, "only leaks is out");
        release.send(()).expect("release");
        wait_idle(&mut d);
        assert!(d.mem.result.is_some(), "leaks answered");
        assert_eq!(Tag::Mem.lane(), Lane::Tools);
    }

    /// Android's Preferences pane (#180) lists the apps and the picked app's stores, reads them and
    /// follows the feed as iOS's does.
    #[test]
    fn android_preferences_list_read_and_watch() {
        static ASKED: Mutex<Vec<String>> = Mutex::new(Vec::new());
        fn call(_: &mut Session, method: &str, _: &Value) -> Result<Value, String> {
            ASKED.lock().map_err(|e| e.to_string())?.push(method.to_owned());
            Ok(if method == "prefs_watch" { json!({"cursor": "1:0", "events": []}) } else { json!([]) })
        }
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), call);
        d.aim("P", true);
        d.perform("P", DebugAction::Showing(Some(PaneId::Preferences)));
        d.perform("P", DebugAction::PrefsApp("com.example".into()));
        wait_idle(&mut d);
        assert!(d.due("P", 0.0).is_some(), "the feed polls");
        wait_idle(&mut d);
        let mut asked = ASKED.lock().expect("calls").clone();
        asked.sort();
        assert_eq!(asked, ["apps", "prefs_read", "prefs_stores", "prefs_watch"]);
        assert_eq!(d.prefs.cursor.as_deref(), Some("1:0"));
    }

    /// The live feed is released (`prefs_watch {stop: true}` with its cursor) when the pane hides,
    /// when another app is picked and when the device changes; a watch that lands after its
    /// feed was let go is never applied, and its feed is released too.
    #[test]
    fn the_preferences_feed_is_released_when_it_is_no_longer_shown() {
        static WATCHES: Mutex<Vec<Value>> = Mutex::new(Vec::new());
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        fn call(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
            if method != "prefs_watch" {
                return Ok(json!([]));
            }
            WATCHES.lock().map_err(|e| e.to_string())?.push(p.clone());
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(json!({"cursor": format!("{n}:0"), "events": []}))
        }
        let stops = || -> Vec<(String, String, String)> {
            WATCHES
                .lock()
                .expect("calls")
                .drain(..)
                .filter(|p| p["stop"] == true)
                .map(|p| {
                    let s = |k: &str| p[k].as_str().unwrap_or_default().to_owned();
                    (s("device"), s("bundle_id"), s("cursor"))
                })
                .collect()
        };
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), call);
        d.aim("A", false);
        d.perform("A", DebugAction::Showing(Some(PaneId::Preferences)));
        d.perform("A", DebugAction::PrefsApp("a".into()));
        d.due("A", 0.0);
        wait_idle(&mut d);
        let first = d.prefs.cursor.clone().expect("the feed started");
        stops();
        d.perform("A", DebugAction::Showing(Some(PaneId::Logs)));
        wait_idle(&mut d);
        assert_eq!(stops(), [("A".into(), "a".into(), first)], "hidden: released");
        assert_eq!(d.prefs.cursor, None);
        d.perform("A", DebugAction::Showing(Some(PaneId::Preferences)));
        d.due("A", 10.0);
        wait_idle(&mut d);
        let second = d.prefs.cursor.clone().expect("a new feed");
        d.perform("A", DebugAction::PrefsApp("b".into()));
        wait_idle(&mut d);
        assert_eq!(stops(), [("A".into(), "a".into(), second)], "another app: released");
        d.due("A", 20.0);
        wait_idle(&mut d);
        let third = d.prefs.cursor.clone().expect("b's feed");
        d.aim("B", false);
        wait_idle(&mut d);
        assert_eq!(stops(), [("A".into(), "b".into(), third)], "another device: released on the old one");
        // A first watch still out when the pane hides: its answer is dropped and its feed let go.
        d.perform("B", DebugAction::Showing(Some(PaneId::Preferences)));
        d.perform("B", DebugAction::PrefsApp("c".into()));
        d.due("B", 30.0);
        d.perform("B", DebugAction::Showing(None));
        wait_idle(&mut d);
        wait_idle(&mut d);
        let late = stops();
        assert_eq!(late.len(), 1, "{late:?}");
        assert_eq!((late[0].0.as_str(), late[0].1.as_str()), ("B", "c"));
        assert_eq!(d.prefs.cursor, None, "never applied");
    }

    /// #718, #825: a watch still out for the same app on the same device when its feed is let go
    /// (the pane hid and showed again, or the app went A, B and back to A) is never applied when it
    /// lands after the new feed's first watch went out: only the watch out now (its generation)
    /// applies. The server keeps one feed per (device, app), so both watches share it: the late
    /// answer's feed is not stopped, or the current watch's would reset.
    #[test]
    fn a_late_watch_for_the_same_app_is_dropped_without_stopping_the_shared_feed() {
        static WATCHES: Mutex<Vec<Value>> = Mutex::new(Vec::new());
        /// The server's feeds: one per (device, app), started by a watch with no cursor.
        static FEEDS: Mutex<Vec<(String, String, u64)>> = Mutex::new(Vec::new());
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        fn call(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
            if method != "prefs_watch" {
                return Ok(json!([]));
            }
            WATCHES.lock().map_err(|e| e.to_string())?.push(p.clone());
            let key = (p["device"].as_str().unwrap_or_default().to_owned(), p["bundle_id"].as_str().unwrap_or_default().to_owned());
            let mut feeds = FEEDS.lock().map_err(|e| e.to_string())?;
            if p["stop"] == true {
                feeds.retain(|f| (&f.0, &f.1) != (&key.0, &key.1));
                return Ok(json!({"stopped": true}));
            }
            let id = match feeds.iter().find(|f| (&f.0, &f.1) == (&key.0, &key.1)) {
                Some(f) => f.2,
                None => {
                    let id = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    feeds.push((key.0, key.1, id));
                    id
                }
            };
            Ok(json!({"cursor": format!("{id}:0"), "events": []}))
        }
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), call);
        d.aim("A", false);
        d.perform("A", DebugAction::Showing(Some(PaneId::Preferences)));
        d.perform("A", DebugAction::PrefsApp("a".into()));
        type Away = fn(&mut Debug);
        let hide_and_show: Away = |d| {
            d.perform("A", DebugAction::Showing(None));
            d.perform("A", DebugAction::Showing(Some(PaneId::Preferences)));
        };
        let other_app_and_back: Away = |d| {
            d.perform("A", DebugAction::PrefsApp("b".into()));
            d.perform("A", DebugAction::PrefsApp("a".into()));
        };
        for (i, away) in [hide_and_show, other_app_and_back].into_iter().enumerate() {
            let now = 100.0 * i as f64;
            wait_idle(&mut d);
            WATCHES.lock().expect("calls").clear();
            // The old feed's watch goes out, the pane lets the feed go and takes it up again, and
            // the new feed's first watch goes out before the old one's answer is read.
            assert!(d.due("A", now).is_some());
            away(&mut d);
            assert!(d.due("A", now + 1.0).is_some(), "the new feed's watch goes out at once");
            wait_idle(&mut d);
            let calls: Vec<Value> = WATCHES.lock().expect("calls").drain(..).collect();
            let firsts: Vec<&Value> = calls.iter().filter(|p| p["stop"] != true).collect();
            assert_eq!(firsts.len(), 2, "{calls:?}");
            assert!(firsts[1].get("cursor").is_none(), "the new feed starts afresh: {calls:?}");
            let cursor = d.prefs.cursor.clone().expect("the current watch applied");
            let live = FEEDS.lock().expect("feeds").iter().any(|f| f.0 == "A" && f.1 == "a" && format!("{}:0", f.2) == cursor);
            assert!(live, "case {i}: the current feed survives the late answer: {cursor} {calls:?}");
            assert_eq!(d.prefs.watch, None, "nothing out");
        }
    }

    /// A failing watch backs off (2, 4, 8 … s, at most a minute) rather than calling every 2 s,
    /// says when it tries again, and Reload retries at once.
    #[test]
    fn a_failing_watch_backs_off_until_reload() {
        static WATCHED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        fn call(_: &mut Session, method: &str, _: &Value) -> Result<Value, String> {
            match method {
                "prefs_watch" => {
                    WATCHED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    Err("no feed".into())
                }
                _ => Ok(json!([])),
            }
        }
        let watched = || WATCHED.load(std::sync::atomic::Ordering::Relaxed);
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), call);
        d.aim("A", false);
        d.perform("A", DebugAction::Showing(Some(PaneId::Preferences)));
        d.perform("A", DebugAction::PrefsApp("a".into()));
        d.due("A", 0.0);
        wait_idle(&mut d);
        assert_eq!((watched(), d.prefs.failures), (1, 1));
        assert_eq!(d.due("A", 2.0), Some(2.0), "waits 4 s after one failure");
        assert_eq!(d.due("A", 4.0), Some(4.0), "asked again");
        wait_idle(&mut d);
        assert_eq!((watched(), d.prefs.failures), (2, 2));
        assert_eq!(d.due("A", 11.0), Some(1.0), "then 8 s");
        d.due("A", 12.0);
        wait_idle(&mut d);
        assert_eq!(watched(), 3);
        d.prefs.failures = 20;
        assert_eq!(d.prefs.backoff(), crate::prefs_pane::MAX_BACKOFF);
        d.perform("A", DebugAction::Reload);
        assert_eq!(d.prefs.failures, 0, "Reload retries");
        d.due("A", 12.5);
        wait_idle(&mut d);
        assert_eq!(watched(), 4, "at once");
    }

    /// The Preferences pane: an app picked reads its stores, the live feed polls `prefs_watch`
    /// while it shows, and a change reads them again; a commit writes the typed value.
    #[test]
    fn preferences_read_watch_and_write() {
        static PREFS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());
        fn call(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
            PREFS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), p.clone()));
            match method {
                "prefs_watch" if p.get("cursor").is_none() => Ok(json!({"cursor": "1:0", "events": []})),
                "prefs_watch" => {
                    Ok(json!({"cursor": "1:1", "events": [{"store": "s", "key": "k", "old": null, "new": null, "at": "now"}]}))
                }
                "prefs_read" => {
                    Ok(json!([{"store": {"id": "s", "kind": "domain", "name": "s"}, "values": {"k": {"type": "long", "value": 3}}}]))
                }
                _ => Ok(Value::Null),
            }
        }
        let methods = || PREFS.lock().expect("calls").drain(..).collect::<Vec<_>>();
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), call);
        d.aim("A", false);
        d.perform("A", DebugAction::Showing(Some(PaneId::Preferences)));
        assert_eq!(d.due("A", 0.0), None, "no app picked: no feed");
        d.perform("A", DebugAction::PrefsApp("com.example".into()));
        wait_idle(&mut d);
        assert_eq!(d.prefs.stores.len(), 1);
        assert_eq!(d.prefs.stores[0].entries[0].key, "k");
        methods();
        assert!(d.due("A", 0.0).is_some());
        wait_idle(&mut d);
        assert_eq!(d.prefs.cursor.as_deref(), Some("1:0"), "the feed started");
        assert!(d.due("A", 5.0).is_some());
        wait_idle(&mut d);
        let calls: Vec<String> = methods().into_iter().map(|(m, _)| m).collect();
        assert_eq!(calls, ["prefs_watch", "prefs_watch", "prefs_read"], "a change reads the stores again");
        assert_eq!(d.prefs.changes, 1);
        d.prefs.editing = Some(crate::prefs_pane::Editing { store: "s".into(), key: "k".into(), path: Vec::new(), ty: "long".into() });
        d.prefs.edit = rune::TextEdit::new("42");
        d.perform("A", DebugAction::PrefsCommit);
        wait_idle(&mut d);
        let calls = methods();
        let write = calls.iter().find(|(m, _)| m == "prefs_write").expect("a write");
        assert_eq!(write.1["value"], json!(42));
        assert_eq!(write.1["type"], json!("long"));
        assert!(calls.iter().any(|(m, _)| m == "prefs_read"), "then a read");
        // A value that isn't its type says so, and writes nothing.
        d.prefs.editing = Some(crate::prefs_pane::Editing { store: "s".into(), key: "k".into(), path: Vec::new(), ty: "long".into() });
        d.prefs.edit = rune::TextEdit::new("lots");
        d.perform("A", DebugAction::PrefsCommit);
        assert!(d.prefs.error.as_deref().is_some_and(|e| e.contains("whole number")));
        wait_idle(&mut d);
        assert!(methods().is_empty());
    }
    // ----- the app panes follow the app in front (#4021) -----------------------------------------

    static FOLLOW_CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());
    /// Held by every test that reads FOLLOW_CALLS: one clearing it while another reads it lost
    /// `mem_vmmap` on CI (#4354).
    static FOLLOW_TESTS: Mutex<()> = Mutex::new(());

    fn follow_tests() -> std::sync::MutexGuard<'static, ()> {
        FOLLOW_TESTS.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `a` has a preference, `b` has none; every other call answers an empty list.
    fn follow_call(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        FOLLOW_CALLS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), p.clone()));
        Ok(match (method, p["bundle_id"].as_str()) {
            ("prefs_read", Some("a")) => json!([{"store": {"id": "a.plist"}, "values": {"k": {"type": "string", "value": "v"}}}]),
            ("mem_vmmap", _) => json!({"pid": 77, "physical_footprint_bytes": 1048576}),
            ("apps", _) => json!(["a", "b", "c", "d"]),
            _ => json!([]),
        })
    }

    fn followed(pane: PaneId) -> Debug {
        FOLLOW_CALLS.lock().expect("calls").clear();
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), follow_call);
        d.aim("A", false);
        d.perform("A", DebugAction::Showing(Some(pane)));
        wait_idle(&mut d);
        d
    }

    #[test]
    fn preferences_open_on_the_app_in_front_and_follow_it() {
        let _one = follow_tests();
        let mut d = followed(PaneId::Preferences);
        assert!(d.front_changed(Some("a")), "the front app is read with no press");
        wait_idle(&mut d);
        assert_eq!(d.prefs.app.as_deref(), Some("a"));
        assert!(d.follow().is_some_and(|f| !f.pinned()));
        assert!(d.prefs.stores.iter().any(|s| !s.entries.is_empty()));
        // The launcher in front doesn't clear the pane.
        assert!(!d.front_changed(Some("com.apple.springboard")));
        assert!(!d.front_changed(None));
        assert_eq!(d.prefs.app.as_deref(), Some("a"));
        // An app with nothing to show gives way to the last that had data.
        assert!(d.front_changed(Some("b")));
        wait_idle(&mut d);
        assert_eq!(d.prefs.app.as_deref(), Some("a"));
    }

    #[test]
    fn a_pinned_app_stays_when_the_front_app_changes_until_follow_is_pressed() {
        let _one = follow_tests();
        let mut d = followed(PaneId::Preferences);
        d.front_changed(Some("a"));
        d.perform("A", DebugAction::PickApp("c".into()));
        wait_idle(&mut d);
        assert_eq!(d.prefs.app.as_deref(), Some("c"));
        assert!(!d.front_changed(Some("d")));
        assert_eq!(d.prefs.app.as_deref(), Some("c"));
        d.perform("A", DebugAction::Follow);
        wait_idle(&mut d);
        assert_eq!(d.prefs.app.as_deref(), Some("d"));
    }

    #[test]
    fn database_and_memory_follow_the_same_choice_per_device() {
        let _one = follow_tests();
        let mut d = followed(PaneId::Database);
        d.front_changed(Some("a"));
        wait_idle(&mut d);
        assert_eq!(d.db.app.as_deref(), Some("a"));
        d.perform("A", DebugAction::PickApp("c".into()));
        wait_idle(&mut d);
        assert_eq!(d.db.app.as_deref(), Some("c"));
        // Moving to Memory keeps the choice and measures it, with no press.
        FOLLOW_CALLS.lock().expect("calls").clear();
        d.perform("A", DebugAction::Showing(Some(PaneId::Memory)));
        wait_idle(&mut d);
        let calls = FOLLOW_CALLS.lock().expect("calls").clone();
        let vmmap = calls.iter().find(|(m, _)| m == "mem_vmmap").expect("the footprint was read");
        assert_eq!(vmmap.1["bundle_id"], json!("c"));
        assert!(calls.iter().all(|(m, _)| m != "mem_leaks" && m != "mem_heap"), "those wait for a press: {calls:?}");
        assert_eq!(d.mem.result.as_ref().map(|r| r.1), Some(77));
        // Another device has its own choice.
        d.aim("B", false);
        assert!(d.follow().is_none());
    }
    #[test]
    fn the_stock_android_launcher_in_front_keeps_the_pane_on_its_app() {
        let _one = follow_tests();
        FOLLOW_CALLS.lock().expect("calls").clear();
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), follow_call);
        d.aim("A", true);
        d.perform("A", DebugAction::Showing(Some(PaneId::Preferences)));
        d.front_changed(Some("a"));
        wait_idle(&mut d);
        for l in ["com.google.android.apps.nexuslauncher", "com.android.launcher3", "com.android.systemui"] {
            assert!(!d.front_changed(Some(l)), "{l}");
            assert_eq!(d.prefs.app.as_deref(), Some("a"), "{l}");
        }
    }

    #[test]
    fn an_edit_or_a_typed_query_holds_the_pane_on_its_app_until_it_is_done() {
        let _one = follow_tests();
        let mut d = followed(PaneId::Preferences);
        d.front_changed(Some("a"));
        wait_idle(&mut d);
        d.prefs.adding = Some(crate::prefs_pane::Adding { store: "a.plist".into(), ty: "string".into() });
        assert!(!d.front_changed(Some("c")), "the front app changed during the edit");
        assert_eq!(d.prefs.app.as_deref(), Some("a"));
        assert!(d.prefs.adding.is_some(), "the edit stays");
        d.prefs.adding = None;
        assert!(d.front_changed(Some("c")), "done: the next foreground read moves the pane");
        assert_eq!(d.prefs.app.as_deref(), Some("c"));

        let mut d = followed(PaneId::Database);
        d.front_changed(Some("a"));
        wait_idle(&mut d);
        d.db.query = rune::TextEdit::new("SELECT 1");
        assert!(!d.front_changed(Some("c")));
        assert_eq!(d.db.app.as_deref(), Some("a"));
        assert_eq!(d.db.query.text, "SELECT 1");
        d.db.query = rune::TextEdit::default();
        assert!(d.front_changed(Some("c")));
        assert_eq!(d.db.app.as_deref(), Some("c"));
    }

    #[test]
    fn a_late_memory_answer_for_another_app_or_tool_is_dropped() {
        let _one = follow_tests();
        let mut d = followed(PaneId::Memory);
        d.front_changed(Some("a"));
        wait_idle(&mut d);
        assert_eq!(d.mem.app.as_deref(), Some("a"));
        // Two front changes with reads in flight: only the wanted app's answer applies.
        d.mem.running = Some((crate::data::Tool::Regions, 0));
        d.mem.app = Some("b".into());
        assert!(!d.mem_answer_applies(Some("a")), "A's late answer");
        assert!(d.mem_answer_applies(Some("b")));
        assert!(!d.mem_answer_applies(None), "a footprint read is not a pressed tool's");
        // A pressed Leaks run: its answer is its own, a footprint answer isn't.
        d.mem.running = Some((crate::data::Tool::Leaks, 5));
        assert!(d.mem_answer_applies(None) && !d.mem_answer_applies(Some("b")));
        // A front change during it starts no footprint read and keeps the run.
        FOLLOW_CALLS.lock().expect("calls").clear();
        assert!(!d.front_changed(Some("c")));
        wait_idle(&mut d);
        assert_eq!((d.mem.app.as_deref(), d.mem.running), (Some("b"), Some((crate::data::Tool::Leaks, 5))));
        assert!(FOLLOW_CALLS.lock().expect("calls").iter().all(|(m, _)| m != "mem_vmmap"));
    }
}
