//! The Share control (#266): the device on the stage streamed over WebRTC, through the API's
//! `stream_start`, `stream_status` and `stream_stop` (docs/streaming.md "Streams from the API"),
//! never a desktop-only path. This module only asks and draws.
//!
//! - **The toolbar's Share button** (and the Tools pane's and palette's Share) starts a stream of
//!   the device on the main window's stage to a WHIP endpoint ([`whip_url`]: `SIMEE_SHARE_WHIP`,
//!   else a MediaMTX on this host), and a second press stops it. It is there for every iOS and
//!   Android device with a screen on the stage, every form factor: the API streams both platforms
//!   (on macOS by VideoToolbox; on Linux only Android devices, in a build with `openh264`), and a
//!   start the host can't serve says the API's reason.
//! - **The plate** over the stage, while a stream is starting, live, stopping or failed: its state,
//!   the WHEP URL a viewer plays (`whep_url`, the WHIP URL's `/whip` as `/whep`) with Copy, and
//!   Stop; a failure's reason with Dismiss.
//!
//! The stream lives in this process on the API's lease (30 s), which [`Share::poll`] renews with
//! `stream_status` every [`RENEW`] while it runs; that read is also how an ended stream (the
//! device shut down, the server went away) comes back as a failure with its reason. Streams keep
//! running when the stage shows another device, and end with the app. Every call goes through
//! the share's own API threads, one per device, so the window never waits for one and a slow
//! start on one device never holds up another's renewals. The state of one device's
//! control is [`Machine`], pure and tested on its own.

use std::collections::BTreeMap;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::tok::{radius, type_};
use rune::{Color, El, Icon, Tx, icon, row, text};
use serde_json::{Value, json};
use sim_core::frames::Jank;

use crate::debug::{Call, Queue};
use crate::icons;
use crate::registry::Context;
use crate::tools::Tool;
use crate::{Action, State};

/// How often a live stream's lease is renewed: well inside the API's 30 s, so a slow call or two
/// never lets it lapse.
pub const RENEW: Duration = Duration::from_secs(10);
/// The environment variable naming the WHIP endpoint, `{device}` standing for the device's path.
pub const WHIP_ENV: &str = "SIMEE_SHARE_WHIP";
/// The endpoint when it names none: MediaMTX's WebRTC listener on this host, a path per device.
pub const DEFAULT_WHIP: &str = "http://127.0.0.1:8889/{device}/whip";
/// The toolbar's button.
pub const BUTTON_KEY: &str = "share-button";
/// The plate over the stage, and what is in it.
pub const PLATE_KEY: &str = "share-plate";
pub const STATE_KEY: &str = "share-state";
pub const URL_KEY: &str = "share-url";
pub const COPY_KEY: &str = "share-copy";
pub const STOP_KEY: &str = "share-stop";
pub const DISMISS_KEY: &str = "share-dismiss";
/// The Tools pane's section.
const SECTION: &str = "capture";

/// What a press asks of the Share control, for the device on the stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Starts a stream, or stops the one running.
    Toggle,
    /// Puts the WHEP URL on the clipboard.
    Copy,
    /// Lets go of a failure's note.
    Dismiss,
}

/// Where one device's control is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    /// `stream_start` is out: it returns once the WHIP server answered.
    Starting,
    /// Running: its id and where a viewer plays it (none for a WHIP URL without a `/whip` path).
    Live { id: String, whep: Option<String> },
    /// `stream_stop` is out.
    Stopping { id: String, whep: Option<String> },
    /// It couldn't start, or ended by itself: the API's reason.
    Failed(String),
}

impl Phase {
    /// The URL a viewer plays, while there is one.
    pub fn whep(&self) -> Option<&str> {
        match self {
            Phase::Live { whep, .. } | Phase::Stopping { whep, .. } => whep.as_deref(),
            _ => None,
        }
    }

    /// Whether a call is out and a press waits for it.
    pub fn busy(&self) -> bool {
        matches!(self, Phase::Starting | Phase::Stopping { .. })
    }
}

/// An API call the control asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    Start { whip_url: String },
    Renew { id: String },
    Stop { id: String },
}

impl Job {
    /// The method and its parameters, for `device`.
    pub fn call(&self, device: &str) -> (&'static str, Value) {
        match self {
            Job::Start { whip_url } => ("stream_start", json!({"device": device, "whip_url": whip_url})),
            Job::Renew { id } => ("stream_status", json!({"device": device, "stream_id": id})),
            Job::Stop { id } => ("stream_stop", json!({"device": device, "stream_id": id})),
        }
    }
}

/// What a call answered.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Started(Result<Value, String>),
    Status(Result<Value, String>),
    Stopped(Result<Value, String>),
}

/// One device's Share control: idle → starting → live → stopping → idle, or failed from starting
/// or live. Given the poll clock (seconds), it says which call to make; given the answer, where
/// it is and what to say on the status line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Machine {
    phase: Phase,
    /// The clock at the last renewal (or the start), and whether one is out.
    renewed_at: Option<f64>,
    renewing: bool,
}

impl Machine {
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// A press: starts a stream to `whip_url` when idle or failed, stops the live one; nothing
    /// while a call is out.
    pub fn press(&mut self, whip_url: &str) -> Option<Job> {
        match &self.phase {
            Phase::Idle | Phase::Failed(_) => {
                self.phase = Phase::Starting;
                Some(Job::Start { whip_url: whip_url.to_owned() })
            }
            Phase::Live { id, whep } => {
                let id = id.clone();
                self.phase = Phase::Stopping { id: id.clone(), whep: whep.clone() };
                Some(Job::Stop { id })
            }
            Phase::Starting | Phase::Stopping { .. } => None,
        }
    }

    /// Lets go of a failure.
    pub fn dismiss(&mut self) {
        if matches!(self.phase, Phase::Failed(_)) {
            self.phase = Phase::Idle;
        }
    }

    /// The renewal due at `t`, if one is: every [`RENEW`] while live, one at a time.
    pub fn due(&mut self, t: f64) -> Option<Job> {
        let Phase::Live { id, .. } = &self.phase else { return None };
        if self.renewing || self.renewed_at.is_some_and(|at| t - at < RENEW.as_secs_f64() - 1e-3) {
            return None;
        }
        (self.renewed_at, self.renewing) = (Some(t), true);
        Some(Job::Renew { id: id.clone() })
    }

    /// Seconds until the next renewal, while live.
    pub fn wake_in(&self, t: f64) -> Option<f64> {
        matches!(self.phase, Phase::Live { .. }).then(|| self.renewed_at.map_or(0.0, |at| (RENEW.as_secs_f64() - (t - at)).max(0.0)))
    }

    /// Applies an answer at `t`; returns the line for the status line, if any.
    pub fn answer(&mut self, a: Answer, t: f64) -> Option<String> {
        match (a, &self.phase) {
            (Answer::Started(Ok(v)), Phase::Starting) => {
                let id = v["stream_id"].as_str().unwrap_or_default().to_owned();
                let whep = v["whep_url"].as_str().map(str::to_owned);
                let note = match &whep {
                    Some(url) => format!("Sharing: watch at {url}"),
                    None => "Sharing: the WHIP URL has no /whip path, so there's no WHEP URL to show".to_owned(),
                };
                self.phase = Phase::Live { id, whep };
                (self.renewed_at, self.renewing) = (Some(t), false);
                Some(note)
            }
            (Answer::Started(Err(e)), Phase::Starting) => {
                let why = reason(&e);
                self.phase = Phase::Failed(why.clone());
                Some(format!("Can't share: {why}"))
            }
            (Answer::Status(r), Phase::Live { id, .. }) => {
                self.renewing = false;
                let id = id.clone();
                match r {
                    Ok(v) if v["state"] == "ended" => {
                        let why = v["reason"].as_str().map_or_else(|| "it ended".to_owned(), reason);
                        self.phase = Phase::Failed(format!("The stream ended: {why}"));
                        Some(format!("Sharing ended: {why}"))
                    }
                    Ok(v) => {
                        let whep = v["whep_url"].as_str().map(str::to_owned);
                        self.phase = Phase::Live { id, whep };
                        None
                    }
                    Err(e) => {
                        let why = reason(&e);
                        self.phase = Phase::Failed(format!("The stream ended: {why}"));
                        Some(format!("Sharing ended: {why}"))
                    }
                }
            }
            // A renewal that lands while stopping, or after: the stop's answer decides.
            (Answer::Status(_), _) => {
                self.renewing = false;
                None
            }
            (Answer::Stopped(r), Phase::Stopping { .. }) => {
                self.phase = Phase::Idle;
                (self.renewed_at, self.renewing) = (None, false);
                // A stream that is gone already (its lease lapsed, it ended) is stopped too.
                Some(match r {
                    Ok(_) => "Stopped sharing".to_owned(),
                    Err(e) => format!("Stopped sharing ({})", reason(&e)),
                })
            }
            _ => None,
        }
    }
}

/// An API error's first line, for the status line and the plate.
fn reason(e: &str) -> String {
    let first = e.split('\n').next().unwrap_or(e).trim();
    first.chars().take(160).collect()
}

/// A device's name as one URL path segment: lowercase letters and digits, runs of anything else
/// as one `-` (`iPhone 17 Pro` → `iphone-17-pro`).
pub fn path_segment(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    if out.is_empty() { "device".to_owned() } else { out.to_owned() }
}

/// The WHIP endpoint a device is shared to: `template` (`SIMEE_SHARE_WHIP`, else
/// [`DEFAULT_WHIP`]) with `{device}` as the device's [`path_segment`].
pub fn whip_url(template: Option<&str>, name: &str) -> String {
    let template = template.map(str::trim).filter(|t| !t.is_empty()).unwrap_or(DEFAULT_WHIP);
    template.replace("{device}", &path_segment(name))
}

type Results = Arc<Mutex<Vec<(String, Answer)>>>;

/// The thread that calls the API for the window.
struct Worker {
    /// One thread per device, started on its first job: a slow `stream_start` for one device
    /// never delays another's renewals (the API's lease is shorter than its start timeout).
    jobs: BTreeMap<String, Sender<Job>>,
    results: Results,
    waker: rune::Waker,
    call: Call,
}

impl Worker {
    fn send(&mut self, device: &str, job: Job) -> bool {
        if !self.jobs.contains_key(device) {
            let (tx, rx) = channel::<Job>();
            let (out, waker, call, name) = (self.results.clone(), self.waker.clone(), self.call, device.to_owned());
            let spawned = std::thread::Builder::new().name("simee-share".into()).spawn(move || {
                let mut session = sim_api::Session::default();
                for job in rx {
                    let (method, params) = job.call(&name);
                    let r = call(&mut session, method, &params);
                    let answer = match job {
                        Job::Start { .. } => Answer::Started(r),
                        Job::Renew { .. } => Answer::Status(r),
                        Job::Stop { .. } => Answer::Stopped(r),
                    };
                    if let Ok(mut r) = out.lock() {
                        r.push((name.clone(), answer));
                    }
                    waker();
                }
            });
            if spawned.is_err() {
                return false;
            }
            self.jobs.insert(device.to_owned(), tx);
        }
        self.jobs.get(device).is_some_and(|t| t.send(job).is_ok())
    }
}

/// The main window's Share controls, one [`Machine`] per device that has shared.
#[derive(Default)]
pub struct Share {
    worker: Option<Worker>,
    devices: BTreeMap<String, Machine>,
    /// A headless scene's fixed phase for one device, never asked of the API.
    fixed: Option<(String, Phase)>,
    /// What to say on the status line, taken by the window's poll.
    note: Option<String>,
}

impl Share {
    /// Starts the API thread (not in headless scenes).
    pub fn start(&mut self, waker: rune::Waker) {
        self.start_with(waker, sim_api::call_method);
    }

    pub(crate) fn start_with(&mut self, waker: rune::Waker, call: Call) {
        self.worker = Some(Worker { jobs: BTreeMap::new(), results: Arc::default(), waker, call });
    }

    /// A headless scene's control for `device`, in `phase`.
    pub fn set_fixed(&mut self, device: &str, phase: Phase) {
        self.fixed = Some((device.to_owned(), phase));
    }

    /// Where `device`'s control is.
    pub fn phase(&self, device: &str) -> Phase {
        match &self.fixed {
            Some((d, p)) if d == device => p.clone(),
            _ => self.devices.get(device).map(|m| m.phase().clone()).unwrap_or_default(),
        }
    }

    /// The line the last answer left for the status line, once.
    pub fn take_note(&mut self) -> Option<String> {
        self.note.take()
    }

    fn submit(&mut self, device: &str, job: Job) -> bool {
        self.worker.as_mut().is_some_and(|w| w.send(device, job))
    }

    /// A press for `device`, shared to `whip_url` when it starts.
    pub fn toggle(&mut self, device: &str, whip_url: &str) {
        if self.fixed.is_some() {
            return;
        }
        let m = self.devices.entry(device.to_owned()).or_default();
        let Some(job) = m.press(whip_url) else { return };
        if !self.submit(device, job) {
            // No API thread: back where it was, and say so.
            let m = self.devices.entry(device.to_owned()).or_default();
            m.phase = Phase::Failed("the API thread isn't running".into());
            self.note = Some("Can't share: the API thread isn't running".into());
        }
    }

    pub fn dismiss(&mut self, device: &str) {
        if let Some(m) = self.devices.get_mut(device) {
            m.dismiss();
        }
    }

    /// One window poll at `t` (seconds): applies the answers, renews the live streams' leases
    /// (any device's, shown or not) and wakes the window for the next renewal. Returns whether
    /// what is drawn changed.
    pub fn poll(&mut self, t: f64, tx: &mut Tx) -> bool {
        let changed = self.drain(t);
        let mut due = Vec::new();
        let mut wake: Option<f64> = None;
        for (device, m) in &mut self.devices {
            if let Some(job) = m.due(t) {
                due.push((device.clone(), job));
            }
            if let Some(w) = m.wake_in(t) {
                wake = Some(wake.map_or(w, |x: f64| x.min(w)));
            }
        }
        for (device, job) in due {
            self.submit(&device, job);
        }
        if let Some(w) = wake {
            tx.wake_after(Duration::from_secs_f64(w.max(0.05)));
        }
        changed
    }

    /// Applies finished calls; returns whether anything changed.
    fn drain(&mut self, t: f64) -> bool {
        let Some(w) = &self.worker else { return false };
        let done: Vec<_> = w.results.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default();
        let changed = !done.is_empty();
        for (device, a) in done {
            if let Some(note) = self.devices.entry(device).or_default().answer(a, t) {
                self.note = Some(note);
            }
        }
        changed
    }
}

// ----- the main window --------------------------------------------------------------------------

/// The device on the main window's stage, when a screen shows and it isn't in a window of its own.
fn stage_device(s: &State) -> Option<String> {
    let udid = s.selected.clone()?;
    (s.showing_screen() && !s.popouts.is_open(&udid)).then_some(udid)
}

/// Where the stage device is shared to.
fn whip_for(s: &State, udid: &str) -> String {
    let name = s.devices.iter().find(|d| d.udid == udid).map_or(udid, |d| d.name.as_str());
    whip_url(std::env::var(WHIP_ENV).ok().as_deref(), name)
}

/// A press, key or tool in the main window.
pub fn apply_main(s: &mut State, op: Op, tx: &mut Tx) {
    let Some(udid) = stage_device(s) else {
        if op != Op::Dismiss {
            s.status = Some("Can't share: no screen is showing for the selected device".to_owned());
        }
        return;
    };
    match op {
        Op::Toggle => {
            let whip = whip_for(s, &udid);
            s.share.toggle(&udid, &whip);
        }
        Op::Dismiss => s.share.dismiss(&udid),
        Op::Copy => {
            s.status = Some(match s.share.phase(&udid).whep() {
                Some(url) => {
                    tx.copy(url.to_owned());
                    format!("Copied {url}")
                }
                None => "Nothing to copy: the device isn't shared".to_owned(),
            });
        }
    }
}

/// The main window's poll: applies answers, renews leases, passes notes to the status line.
pub fn poll_main(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    let mut changed = s.share.poll(t, tx);
    if let Some(note) = s.share.take_note() {
        s.status = Some(note);
        changed = true;
    }
    changed
}

/// The toolbar button's label for `phase`.
pub fn button_label(phase: &Phase) -> &'static str {
    match phase {
        Phase::Idle => "Share: stream this device over WebRTC",
        Phase::Starting => "Starting the stream",
        Phase::Live { .. } => "Stop sharing",
        Phase::Stopping { .. } => "Stopping the stream",
        Phase::Failed(_) => "Share again",
    }
}

/// Why `udid` can't be shared from the main window now: no screen shows, or it has its own window.
fn unavailable(s: &State, udid: &str) -> Option<String> {
    if s.popouts.is_open(udid) {
        return Some("Share: the device is in its own window".to_owned());
    }
    let on_stage = s.selected.as_deref() == Some(udid);
    (!(on_stage && s.showing_screen())).then(|| "Share: no screen is showing for this device".to_owned())
}

/// The stage device's toolbar button: its label, and why it can't be pressed now (a call is out,
/// or no screen is showing).
pub fn toolbar(s: &State, udid: &str) -> (String, Option<String>) {
    let phase = s.share.phase(udid);
    let label = button_label(&phase).to_owned();
    let why = if let Some(why) = unavailable(s, udid) { Some(why) } else { phase.busy().then(|| format!("{label}…")) };
    (label, why)
}

/// The plate's words for its state.
pub fn state_word(phase: &Phase) -> &'static str {
    match phase {
        Phase::Idle => "",
        Phase::Starting => "Starting…",
        Phase::Live { .. } => "Live",
        Phase::Stopping { .. } => "Stopping…",
        Phase::Failed(_) => "Can't share",
    }
}

/// The plate's widest, in points; narrower on a narrow stage.
const PLATE_W: f32 = 460.0;
const BUTTON: f32 = 26.0;
/// The plate's inset from the stage's bottom edge: above the record bar (its 30-point button and
/// padding), with a gap.
fn plate_bottom(record_bottom: f32) -> f32 {
    record_bottom + 40.0 + 8.0
}

/// The plate for `phase` (nothing while idle), centered on a stage `room` wide, `bottom` above
/// its bottom edge. White on a dark translucent plate, as the record bar, on a light or dark window.
pub fn plate<S: Queue>(phase: &Phase, room: Option<f32>, bottom: f32) -> Option<El> {
    if *phase == Phase::Idle {
        return None;
    }
    let white = Color::WHITE;
    let width = room.map_or(PLATE_W, |r| (r - 24.0).clamp(160.0, PLATE_W));
    let left = room.map_or(0.0, |r| ((r - width) / 2.0).floor().max(0.0));
    let tone = crate::hud::jank_color(Some(match phase {
        Phase::Live { .. } => Jank::Smooth,
        Phase::Failed(_) => Jank::Bad,
        _ => Jank::Some,
    }));
    let small = |key: &'static str, glyph: &'static Icon, label: &str, op: Op, disabled: bool| {
        row()
            .key(key)
            .role("button")
            .label(label.to_owned())
            .help(label.to_owned())
            .size(BUTTON, BUTTON)
            .center()
            .radius(radius::SM)
            .hover(white.alpha(0.16))
            .disabled(disabled)
            .on_press(move |s: &mut S| s.queue(Action::Share(op)))
            .child(icon(glyph, 15.0).color(if disabled { white.alpha(0.45) } else { white }))
    };
    let mut bar = row()
        .key(PLATE_KEY)
        .pin(Some(left), None, None, Some(bottom))
        .w(width)
        .gap(8.0)
        .pl(10.0)
        .pr(4.0)
        .py(4.0)
        .center_y()
        .radius(radius::LG)
        .fill(Color::BLACK.alpha(0.55))
        .child(icon(&icons::EXPORT, 15.0).color(tone))
        .child(text(state_word(phase)).key(STATE_KEY).font(type_::LABEL).color(tone));
    match phase {
        Phase::Failed(why) => {
            bar = bar
                .child(text(why.clone()).key(URL_KEY).font(type_::LABEL).color(white).grow(1.0).min_w(0.0).truncate().help(why.clone()))
                .child(small(DISMISS_KEY, &icons::CLOSE, "Dismiss", Op::Dismiss, false));
        }
        _ => {
            let (url, copyable) = match phase.whep() {
                Some(url) => (url.to_owned(), true),
                None if *phase == Phase::Starting => ("Connecting to the WHIP server".to_owned(), false),
                None => ("No WHEP URL: the WHIP URL has no /whip path".to_owned(), false),
            };
            bar = bar
                .child(text(url.clone()).key(URL_KEY).font(type_::MONO_CAPTION).color(white).grow(1.0).min_w(0.0).truncate().help(url))
                .child(small(COPY_KEY, &icons::COPY, "Copy the WHEP URL", Op::Copy, !copyable))
                .child(small(STOP_KEY, &icons::STOP, "Stop sharing", Op::Toggle, !matches!(phase, Phase::Live { .. })));
        }
    }
    Some(bar)
}

/// The main window's plate, over the stage device's screen; `room` is the stage's width.
pub fn main_overlay(s: &State, room: Option<f32>) -> Option<El> {
    let udid = stage_device(s)?;
    // The record bar's inset, as `record::main_overlay` takes it.
    let record = if s.media { crate::record::INSET } else { crate::record::INSET.max(crate::scene::hud_bottom(s)) };
    plate::<State>(&s.share.phase(&udid), room, plate_bottom(record))
}

// ----- the palette and the Tools pane ------------------------------------------------------------

/// Share and Copy share URL, in the Screen, streaming and logs section, on both platforms.
pub fn tools(ctx: &Context) -> Vec<Tool> {
    if ctx.platform.is_none() {
        return Vec::new();
    }
    let tool = |id: &str, label: &str, about: &str, glyph: &'static Icon, op: Op| {
        let mut t = Tool::new(format!("share:{id}"), format!("tool-share-{id}"), label).about(about).section(SECTION, glyph);
        t.does = crate::tools::Does::Act(Action::Share(op));
        if op == Op::Toggle {
            // On while sharing, so a screen reader hears a toggle button, not a plain one (#2026).
            t.look = crate::tools::Look::Pressed(crate::tools::Switch::ScreenShare);
        }
        t
    };
    vec![
        tool(
            "toggle",
            "Share",
            "Stream the screen over WebRTC (WHIP) and show where to watch it, or stop the stream",
            &icons::EXPORT,
            Op::Toggle,
        ),
        tool("copy", "Copy share URL", "Copy the WHEP URL a viewer plays the shared screen at", &icons::COPY, Op::Copy),
    ]
}

// ----- headless scenes -------------------------------------------------------------------------------

/// The stream a scene shares.
pub const SCENE_WHEP: &str = "http://127.0.0.1:8889/iphone-17/whep";

/// A scene's control for the selected device in `phase`.
pub fn scene_state(s: &mut State, phase: Phase) {
    if let Some(udid) = s.selected.clone() {
        s.share.set_fixed(&udid, phase);
    }
}

fn live() -> Phase {
    Phase::Live { id: "stream-1".into(), whep: Some(SCENE_WHEP.into()) }
}

fn failed() -> Phase {
    Phase::Failed("WHIP POST http://127.0.0.1:8889/iphone-17/whip: connection refused".into())
}

/// `--scene share-<state>-<kind>` (and `-light`): a live share on an iPhone and a Pixel in both
/// themes, and starting and failed on an iPhone.
pub static SCENES: &[crate::Scene] = &[
    ("share-live-ios", |s| {
        crate::demo(s);
        scene_state(s, live());
    }),
    ("share-live-ios-light", |s| {
        crate::demo(s);
        s.dark = false;
        scene_state(s, live());
    }),
    ("share-live-android", |s| {
        crate::bodies::android_scene(s);
        scene_state(s, Phase::Live { id: "stream-1".into(), whep: Some("http://127.0.0.1:8889/pixel-9/whep".into()) });
    }),
    ("share-live-android-light", |s| {
        crate::bodies::android_scene(s);
        s.dark = false;
        scene_state(s, Phase::Live { id: "stream-1".into(), whep: Some("http://127.0.0.1:8889/pixel-9/whep".into()) });
    }),
    ("share-starting-ios", |s| {
        crate::demo(s);
        scene_state(s, Phase::Starting);
    }),
    ("share-failed-ios", |s| {
        crate::demo(s);
        scene_state(s, failed());
    }),
];

#[cfg(test)]
mod tests {
    use std::sync::{MutexGuard, PoisonError};
    use std::time::Instant;

    use rune::{Env, Runtime};

    use super::*;

    // ----- the state machine ---------------------------------------------------------------------

    fn started(id: &str, whep: Option<&str>) -> Answer {
        let mut v = json!({"stream_id": id, "whip_resource": "http://127.0.0.1:8889/a/whip/session-0", "lease_ttl_s": 30});
        if let Some(w) = whep {
            v["whep_url"] = json!(w);
        }
        Answer::Started(Ok(v))
    }

    #[test]
    fn a_press_starts_then_live_then_a_press_stops() {
        let mut m = Machine::default();
        assert_eq!(m.press("http://127.0.0.1:8889/a/whip"), Some(Job::Start { whip_url: "http://127.0.0.1:8889/a/whip".into() }));
        assert_eq!(*m.phase(), Phase::Starting);
        assert_eq!(m.press("x"), None, "a second press while starting asks nothing");
        let note = m.answer(started("s1", Some("http://127.0.0.1:8889/a/whep")), 0.0);
        assert_eq!(note.as_deref(), Some("Sharing: watch at http://127.0.0.1:8889/a/whep"));
        assert_eq!(*m.phase(), Phase::Live { id: "s1".into(), whep: Some("http://127.0.0.1:8889/a/whep".into()) });
        assert_eq!(m.phase().whep(), Some("http://127.0.0.1:8889/a/whep"));
        assert_eq!(m.press("x"), Some(Job::Stop { id: "s1".into() }));
        assert!(m.phase().busy() && m.phase().whep().is_some(), "the URL stays while stopping");
        assert_eq!(m.press("x"), None, "a second press while stopping asks nothing");
        assert_eq!(m.answer(Answer::Stopped(Ok(json!({"deleted": true}))), 1.0).as_deref(), Some("Stopped sharing"));
        assert_eq!(*m.phase(), Phase::Idle);
    }

    #[test]
    fn a_start_that_fails_says_why_and_a_press_tries_again() {
        let mut m = Machine::default();
        m.press("u");
        let note = m.answer(Answer::Started(Err("no H.264 encoder here; build with --features openh264\nmore".into())), 0.0);
        assert_eq!(note.as_deref(), Some("Can't share: no H.264 encoder here; build with --features openh264"));
        assert_eq!(*m.phase(), Phase::Failed("no H.264 encoder here; build with --features openh264".into()));
        assert_eq!(m.press("u"), Some(Job::Start { whip_url: "u".into() }), "failed is pressable");
        m.answer(Answer::Started(Err("refused".into())), 0.0);
        m.dismiss();
        assert_eq!(*m.phase(), Phase::Idle);
    }

    #[test]
    fn a_live_stream_renews_its_lease_every_period_one_at_a_time() {
        let mut m = Machine::default();
        assert_eq!(m.due(100.0), None, "idle renews nothing");
        m.press("u");
        m.answer(started("s1", None), 0.0);
        assert_eq!(m.due(1.0), None, "just started");
        assert_eq!(m.wake_in(1.0), Some(RENEW.as_secs_f64() - 1.0));
        assert_eq!(m.due(10.0), Some(Job::Renew { id: "s1".into() }));
        assert_eq!(m.due(25.0), None, "one renewal out at a time");
        assert_eq!(m.answer(Answer::Status(Ok(json!({"state": "running", "whep_url": "w"}))), 11.0), None);
        assert_eq!(m.phase().whep(), Some("w"), "the status's URL");
        assert_eq!(m.due(15.0), None);
        assert_eq!(m.due(20.0), Some(Job::Renew { id: "s1".into() }));
    }

    #[test]
    fn a_stream_that_ended_by_itself_is_a_failure_with_its_reason() {
        let mut m = Machine::default();
        m.press("u");
        m.answer(started("s1", Some("w")), 0.0);
        m.due(10.0);
        let note = m.answer(Answer::Status(Ok(json!({"state": "ended", "reason": "the device shut down"}))), 10.0);
        assert_eq!(note.as_deref(), Some("Sharing ended: the device shut down"));
        assert_eq!(*m.phase(), Phase::Failed("The stream ended: the device shut down".into()));
        assert_eq!(m.due(30.0), None, "nothing to renew");
        // A lapsed lease: the API no longer knows it.
        let mut m = Machine::default();
        m.press("u");
        m.answer(started("s1", Some("w")), 0.0);
        m.due(10.0);
        m.answer(Answer::Status(Err("no stream `s1` (it was stopped, or its lease lapsed)".into())), 10.0);
        assert!(matches!(m.phase(), Phase::Failed(w) if w.contains("lease lapsed")), "{:?}", m.phase());
    }

    #[test]
    fn a_renewal_landing_while_stopping_changes_nothing_and_a_failed_stop_still_ends() {
        let mut m = Machine::default();
        m.press("u");
        m.answer(started("s1", Some("w")), 0.0);
        m.due(10.0);
        m.press("u");
        assert_eq!(m.answer(Answer::Status(Ok(json!({"state": "ended", "reason": "stopped"}))), 10.0), None);
        assert!(matches!(m.phase(), Phase::Stopping { .. }));
        let note = m.answer(Answer::Stopped(Err("no stream `s1`".into())), 10.0);
        assert_eq!(note.as_deref(), Some("Stopped sharing (no stream `s1`)"));
        assert_eq!(*m.phase(), Phase::Idle);
        // Answers that come for no call out are dropped.
        assert_eq!(m.answer(started("s2", None), 11.0), None);
        assert_eq!(*m.phase(), Phase::Idle);
    }

    #[test]
    fn a_start_without_a_whep_url_says_so() {
        let mut m = Machine::default();
        m.press("http://127.0.0.1:8889/live");
        let note = m.answer(started("s1", None), 0.0);
        assert!(note.is_some_and(|n| n.contains("no /whip path")));
        assert_eq!(m.phase().whep(), None);
    }

    #[test]
    fn jobs_are_the_stream_methods_for_the_device() {
        assert_eq!(Job::Start { whip_url: "u".into() }.call("A1"), ("stream_start", json!({"device": "A1", "whip_url": "u"})));
        assert_eq!(Job::Renew { id: "s".into() }.call("A1"), ("stream_status", json!({"device": "A1", "stream_id": "s"})));
        assert_eq!(Job::Stop { id: "s".into() }.call("A1"), ("stream_stop", json!({"device": "A1", "stream_id": "s"})));
    }

    #[test]
    fn the_whip_url_is_a_path_per_device_on_this_hosts_mediamtx_unless_named() {
        assert_eq!(path_segment("iPhone 17 Pro"), "iphone-17-pro");
        assert_eq!(path_segment("Pixel_9_API_36"), "pixel-9-api-36");
        assert_eq!(path_segment("  --  "), "device");
        assert_eq!(path_segment("Apple Watch (46mm)"), "apple-watch-46mm");
        assert_eq!(whip_url(None, "iPhone 17 Pro"), "http://127.0.0.1:8889/iphone-17-pro/whip");
        assert_eq!(whip_url(Some(" "), "a"), "http://127.0.0.1:8889/a/whip", "blank is unset");
        assert_eq!(whip_url(Some("http://10.0.0.2:8889/lab-{device}/whip"), "Pixel 9"), "http://10.0.0.2:8889/lab-pixel-9/whip");
        assert_eq!(whip_url(Some("http://127.0.0.1:8889/one/whip"), "Pixel 9"), "http://127.0.0.1:8889/one/whip");
    }

    // ----- the worker, against a fake API ------------------------------------------------------------

    static CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());
    static SERIAL: Mutex<()> = Mutex::new(());
    /// What the fake's `stream_status` says the stream is.
    static ENDED: Mutex<bool> = Mutex::new(false);

    fn serial() -> MutexGuard<'static, ()> {
        let g = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        CALLS.lock().unwrap_or_else(PoisonError::into_inner).clear();
        *ENDED.lock().unwrap_or_else(PoisonError::into_inner) = false;
        g
    }

    fn calls() -> Vec<(String, Value)> {
        CALLS.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn fake(_: &mut sim_api::Session, method: &str, p: &Value) -> Result<Value, String> {
        CALLS.lock().unwrap_or_else(PoisonError::into_inner).push((method.to_owned(), p.clone()));
        let whep = p["whip_url"].as_str().and_then(sim_core::whep::whep_url);
        match method {
            "stream_start" if p["device"] == "broken" => Err("device `broken` isn't booted".into()),
            "stream_start" => Ok(json!({"stream_id": "stream-1", "whep_url": whep, "lease_ttl_s": 30})),
            "stream_status" if *ENDED.lock().unwrap_or_else(PoisonError::into_inner) => {
                Ok(json!({"stream_id": p["stream_id"], "state": "ended", "reason": "the WHIP peer disconnected"}))
            }
            "stream_status" => Ok(json!({"stream_id": p["stream_id"], "state": "running", "whep_url": "http://127.0.0.1:8889/a/whep"})),
            "stream_stop" => Ok(json!({"stream_id": p["stream_id"], "state": "ended", "deleted": true})),
            _ => Err(format!("unexpected {method}")),
        }
    }

    fn share() -> Share {
        let mut s = Share::default();
        s.start_with(Arc::new(|| {}), fake);
        s
    }

    fn until(s: &mut Share, t: f64, what: &str, done: impl Fn(&Share) -> bool) {
        let start = Instant::now();
        while !done(s) {
            assert!(start.elapsed() < Duration::from_secs(5), "{what}");
            std::thread::sleep(Duration::from_millis(5));
            s.drain(t);
        }
    }

    #[test]
    fn the_worker_starts_renews_and_stops_through_the_api() {
        let _g = serial();
        let mut s = share();
        s.toggle("A1", "http://127.0.0.1:8889/a/whip");
        s.toggle("A1", "http://127.0.0.1:8889/a/whip");
        until(&mut s, 0.0, "started", |s| !s.phase("A1").busy());
        assert_eq!(calls(), [("stream_start".to_owned(), json!({"device": "A1", "whip_url": "http://127.0.0.1:8889/a/whip"}))]);
        assert_eq!(s.phase("A1").whep(), Some("http://127.0.0.1:8889/a/whep"));
        assert_eq!(s.take_note().as_deref(), Some("Sharing: watch at http://127.0.0.1:8889/a/whep"));
        assert_eq!(s.phase("B2"), Phase::Idle, "another device's control is its own");
        // The renewal: asked of the device's own stream, at the period.
        let mut m = s.devices.remove("A1").expect("A1");
        let job = m.due(RENEW.as_secs_f64()).expect("due");
        s.devices.insert("A1".into(), m);
        s.submit("A1", job);
        until(&mut s, 10.0, "renewed", |_| calls().len() == 2);
        assert_eq!(calls()[1], ("stream_status".to_owned(), json!({"device": "A1", "stream_id": "stream-1"})));
        s.toggle("A1", "unused");
        until(&mut s, 11.0, "stopped", |s| s.phase("A1") == Phase::Idle);
        assert_eq!(calls().last().cloned(), Some(("stream_stop".to_owned(), json!({"device": "A1", "stream_id": "stream-1"}))));
        assert_eq!(s.take_note().as_deref(), Some("Stopped sharing"));
    }

    #[test]
    fn the_worker_reports_a_refused_start_and_a_stream_that_ended() {
        let _g = serial();
        let mut s = share();
        s.toggle("broken", "u");
        until(&mut s, 0.0, "refused", |s| matches!(s.phase("broken"), Phase::Failed(_)));
        assert_eq!(s.take_note().as_deref(), Some("Can't share: device `broken` isn't booted"));
        s.toggle("A1", "http://127.0.0.1:8889/a/whip");
        until(&mut s, 0.0, "started", |s| matches!(s.phase("A1"), Phase::Live { .. }));
        *ENDED.lock().unwrap_or_else(PoisonError::into_inner) = true;
        let mut m = s.devices.remove("A1").expect("A1");
        let job = m.due(RENEW.as_secs_f64()).expect("due");
        s.devices.insert("A1".into(), m);
        s.submit("A1", job);
        until(&mut s, 10.0, "ended", |s| matches!(s.phase("A1"), Phase::Failed(_)));
        assert_eq!(s.phase("A1"), Phase::Failed("The stream ended: the WHIP peer disconnected".into()));
    }

    /// Held while the fake's `stream_start` for `slow` runs: the test's gate for a hung WHIP server.
    static GATE: Mutex<()> = Mutex::new(());

    fn gated(session: &mut sim_api::Session, method: &str, p: &Value) -> Result<Value, String> {
        if method == "stream_start" && p["device"] == "slow" {
            drop(GATE.lock().unwrap_or_else(PoisonError::into_inner));
        }
        fake(session, method, p)
    }

    #[test]
    fn two_devices_share_independently_and_a_slow_start_never_holds_up_a_renewal() {
        let _g = serial();
        let mut s = Share::default();
        s.start_with(Arc::new(|| {}), gated);
        s.toggle("A1", "http://127.0.0.1:8889/a/whip");
        until(&mut s, 0.0, "A live", |s| matches!(s.phase("A1"), Phase::Live { .. }));
        // B's start hangs on the gate; A's lease renews meanwhile.
        let hold = GATE.lock().unwrap_or_else(PoisonError::into_inner);
        s.toggle("slow", "http://127.0.0.1:8889/b/whip");
        assert_eq!(s.phase("slow"), Phase::Starting);
        let mut m = s.devices.remove("A1").expect("A1");
        let job = m.due(RENEW.as_secs_f64()).expect("due");
        s.devices.insert("A1".into(), m);
        s.submit("A1", job);
        until(&mut s, 10.0, "A renewed while B starts", |_| calls().iter().any(|(m, p)| m == "stream_status" && p["device"] == "A1"));
        assert_eq!(s.phase("slow"), Phase::Starting, "B is still starting");
        assert!(matches!(s.phase("A1"), Phase::Live { .. }), "A kept its stream");
        drop(hold);
        until(&mut s, 11.0, "B live", |s| matches!(s.phase("slow"), Phase::Live { .. }));
        assert!(matches!(s.phase("A1"), Phase::Live { .. }));
    }

    #[test]
    fn without_an_api_thread_a_press_fails_and_says_so() {
        let mut s = Share::default();
        s.toggle("A1", "u");
        assert!(matches!(s.phase("A1"), Phase::Failed(_)));
        assert_eq!(s.take_note().as_deref(), Some("Can't share: the API thread isn't running"));
    }

    // ----- the window ----------------------------------------------------------------------------------

    fn window(name: &str) -> Runtime<State> {
        let scene = SCENES.iter().find(|(n, _)| *n == name).unwrap_or_else(|| panic!("no scene {name}")).1;
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::view::view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.on_key = Some(crate::on_key);
        for _ in 0..12 {
            rt.frame(1.0 / 60.0);
        }
        rt
    }

    fn info(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
    }

    #[test]
    fn a_live_share_shows_its_state_url_copy_and_stop_over_the_stage_on_both_platforms() {
        for (name, url) in [
            ("share-live-ios", SCENE_WHEP),
            ("share-live-ios-light", SCENE_WHEP),
            ("share-live-android", "http://127.0.0.1:8889/pixel-9/whep"),
            ("share-live-android-light", "http://127.0.0.1:8889/pixel-9/whep"),
        ] {
            let rt = window(name);
            assert_eq!(info(&rt, STATE_KEY).and_then(|e| e.text).as_deref(), Some("Live"), "{name}");
            assert_eq!(info(&rt, URL_KEY).and_then(|e| e.text).as_deref(), Some(url), "{name}");
            assert!(info(&rt, COPY_KEY).is_some() && info(&rt, STOP_KEY).is_some(), "{name}");
            let button = info(&rt, BUTTON_KEY).unwrap_or_else(|| panic!("{name}: the toolbar's Share"));
            assert_eq!(button.label.as_deref(), Some("Stop sharing"), "{name}");
            let stage = info(&rt, "stage-area").expect("the stage");
            let plate = info(&rt, PLATE_KEY).expect("the plate");
            let bar = info(&rt, crate::record::BAR_KEY).expect("the record bar");
            let (mid, center) = (stage.rect[0] + stage.rect[2] / 2.0, plate.rect[0] + plate.rect[2] / 2.0);
            assert!((center - mid).abs() <= 1.5, "{name}: centered: {center} of {mid}");
            assert!(plate.rect[1] + plate.rect[3] <= bar.rect[1], "{name}: above the record bar");
            assert!(plate.rect[0] >= stage.rect[0] && plate.rect[0] + plate.rect[2] <= stage.rect[0] + stage.rect[2] + 0.5, "{name}");
        }
    }

    #[test]
    fn starting_and_failed_show_their_own_and_idle_shows_no_plate() {
        let rt = window("share-starting-ios");
        assert_eq!(info(&rt, STATE_KEY).and_then(|e| e.text).as_deref(), Some("Starting…"));
        assert_eq!(info(&rt, BUTTON_KEY).and_then(|e| e.label).as_deref(), Some("Starting the stream"));
        let rt = window("share-failed-ios");
        assert_eq!(info(&rt, STATE_KEY).and_then(|e| e.text).as_deref(), Some("Can't share"));
        assert!(info(&rt, DISMISS_KEY).is_some() && info(&rt, COPY_KEY).is_none());
        let mut s = crate::init();
        crate::demo(&mut s);
        let mut rt = Runtime::new(s, crate::view::view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(info(&rt, PLATE_KEY).is_none(), "idle: no plate");
        assert_eq!(info(&rt, BUTTON_KEY).and_then(|e| e.label).as_deref(), Some(button_label(&Phase::Idle)));
    }

    #[test]
    fn share_is_dimmed_with_its_reason_when_no_screen_is_showing_and_a_press_says_so() {
        let mut s = crate::init();
        crate::demo(&mut s);
        s.live = None;
        s.screen = None;
        s.offline_screen = false;
        assert!(!s.showing_screen());
        let udid = s.selected.clone().expect("a selected device");
        let (_, why) = toolbar(&s, &udid);
        assert_eq!(why.as_deref(), Some("Share: no screen is showing for this device"));
        let mut rt = Runtime::new(s, crate::view::view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let button = info(&rt, BUTTON_KEY).expect("the Share button stays on the toolbar");
        assert_eq!(button.help.as_deref(), Some("Share: no screen is showing for this device"));
        apply_main(&mut rt.state, Op::Toggle, &mut Tx::default());
        assert_eq!(rt.state.share.phase(&udid), Phase::Idle);
        assert!(rt.state.status.as_deref().is_some_and(|s| s.contains("no screen is showing")));
    }

    #[test]
    fn copy_puts_the_whep_url_on_the_clipboard_and_stop_asks_for_the_stop() {
        let mut rt = window("share-live-ios");
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        let press = |rt: &mut Runtime<State>, key: &str| {
            let e = info(rt, key).unwrap_or_else(|| panic!("{key}"));
            let (x, y) = (e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
        };
        press(&mut rt, COPY_KEY);
        assert_eq!(clipboard.content().map(|c| c.text().to_owned()).as_deref(), Some(SCENE_WHEP));
        assert_eq!(rt.state.status.as_deref(), Some(format!("Copied {SCENE_WHEP}").as_str()));
        rt.poll = None;
        press(&mut rt, STOP_KEY);
        assert!(rt.state.actions.contains(&Action::Share(Op::Toggle)), "{:?}", rt.state.actions);
    }

    #[test]
    fn share_is_a_tool_on_both_platforms_and_none_without_a_device() {
        use sim_core::platform::Platform;
        for p in [Platform::Ios, Platform::Android] {
            let ctx = Context { platform: Some(p), facts: Default::default(), boot_injected: false };
            let ids: Vec<String> = tools(&ctx).into_iter().map(|t| t.id).collect();
            assert_eq!(ids, ["share:toggle", "share:copy"], "{p:?}");
        }
        let none = Context { platform: None, facts: Default::default(), boot_injected: false };
        assert!(tools(&none).is_empty());
    }
}
