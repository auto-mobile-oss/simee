//! The record button, the ring indicator and the per-device ring setting (#1053; design:
//! docs/design/record-playback.md section 7). Everything here is the API's: `record_start` and
//! `record_stop` for a take, `record_ring` for the always-on ring, `record_save` to keep what the
//! ring holds, and `record_status {device}` to read both. This module only asks and draws.
//!
//! - **The button**, a circle at the bottom center of the stage: a press starts a take on the
//!   device on the stage (`lease_s: 0`, so a take of the desktop's own lasts until it is stopped),
//!   and another stops it, with the elapsed time beside it while it runs. A start that fails (no
//!   encoder, a quota) puts the API's reason on the status line. ⌘⇧R presses it (⌘⌥R is
//!   View > Resources).
//! - **The ring dot** beside it, while the device's ring is armed: its fill against its memory
//!   budget in the tooltip and as the dot's tone, and a press saves the ring as a recording.
//! - **The setting**, "Keep the last 60 s", per device and persisted
//!   ([`crate::settings::Settings::keep_ring`]), off by default: while it is on and the device is
//!   booted, the desktop arms the device's ring ([`Rec::sync_rings`]), the desktop being the
//!   long-lived process a ring needs. It is a palette entry and a Tools pane entry; the dot is
//!   where it shows.
//!
//! Both overlays read `record_status` on a thread of their own (the window never waits for the
//! API) when they appear and after each call, and once a [`POLL`] while a take runs or the ring is
//! kept, which is when something on screen changes by itself. An idle button leaves a still
//! window asleep, and a hidden window, or one with no screen, reads nothing. The status is read by
//! `device`, which never renews a take's lease. The same overlay is in the main window (flat or
//! 3D) and in each pop-out, on every platform and form factor with a display.

use std::collections::BTreeSet;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::tok::{radius, type_};
use rune::{Color, El, Icon, Tx, icon, row, text};
use serde_json::{Value, json};
use sim_core::frames::Jank;

use crate::debug::{Call, Queue, bytes};
use crate::icons;
use crate::registry::Context;
use crate::tools::Tool;
use crate::{Action, State};

/// How often the status is read while a take runs or the ring is kept, and so the most it redraws.
pub const POLL: Duration = Duration::from_secs(1);
/// The seconds the ring keeps when the setting arms it.
pub const KEEP_S: u64 = 60;
/// The setting's name, in the palette and the Tools pane.
pub const KEEP_LABEL: &str = "Keep the last 60 s";
/// Its inset from the stage's bottom edge, in points.
pub const INSET: f32 = 12.0;
/// The bar over the stage's bottom center.
pub const BAR_KEY: &str = "record-bar";
/// The record and stop button.
pub const BUTTON_KEY: &str = "record-button";
/// The elapsed time beside the button.
pub const TIME_KEY: &str = "record-time";
/// The ring dot.
pub const RING_KEY: &str = "record-ring";
/// The Tools pane's section for the three tools.
const SECTION: &str = "capture";

/// What a press asks of the recorder, for the device on the stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Starts a take, or stops the one running.
    Toggle,
    /// Saves what the ring holds as a recording.
    Save,
    /// Turns "Keep the last 60 s" on or off for the device.
    KeepRing,
}

/// A running take, as `record_status` says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Take {
    pub id: String,
    /// Time on the recording clock, in nanoseconds.
    pub t_ns: u64,
}

/// An armed ring, as `record_status` says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingState {
    pub seconds: u64,
    /// Its memory budget and what it holds, in bytes.
    pub bytes: u64,
    pub fill: u64,
}

impl RingState {
    /// How much of the budget is used, 0 to 1.
    pub fn used(&self) -> f64 {
        if self.bytes == 0 { 0.0 } else { (self.fill as f64 / self.bytes as f64).clamp(0.0, 1.0) }
    }
}

/// What a device's recorder is doing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub take: Option<Take>,
    pub ring: Option<RingState>,
}

impl Status {
    /// Reads `record_status {device}`'s answer: `{ring: "off" | {armed, seconds, bytes, fill, …},
    /// takes: [{id, state, t_ns, …}]}`. A finalizing take is over.
    pub fn parse(v: &Value) -> Status {
        let take = v["takes"]
            .as_array()
            .and_then(|t| t.iter().find(|t| t["state"] == "recording"))
            .and_then(|t| Some(Take { id: t["id"].as_str()?.to_owned(), t_ns: t["t_ns"].as_u64().unwrap_or(0) }));
        let r = &v["ring"];
        let ring = (r["armed"] == true).then(|| RingState {
            seconds: r["seconds"].as_u64().unwrap_or(0),
            bytes: r["bytes"].as_u64().unwrap_or(0),
            fill: r["fill"].as_u64().unwrap_or(0),
        });
        Status { take, ring }
    }
}

/// A call that finished, and its answer.
enum Done {
    Status(Result<Value, String>),
    Started(Result<Value, String>),
    Stopped(Result<Value, String>),
    Saved(Result<Value, String>),
    /// `record_ring` set to `seconds` (0 disarms).
    Ring(u64, Result<Value, String>),
}

type Results = Arc<Mutex<Vec<(String, Done)>>>;
/// What a job is for, the API method and its parameters (with the device in them).
type Job = (String, &'static str, Value);

/// The thread that calls the API for a window.
struct Worker {
    jobs: Sender<Job>,
    results: Results,
}

/// One window's recorder: what it last read of its device, the calls out, and the line to say.
#[derive(Default)]
pub struct Rec {
    worker: Option<Worker>,
    /// The device the status below is of.
    device: Option<String>,
    status: Status,
    /// The poll clock at the last read; `None` when one is due now.
    polled_at: Option<f64>,
    read_pending: bool,
    starting: bool,
    stopping: bool,
    saving: bool,
    /// A headless scene's fixed state, never read from the API.
    fixed: Option<Fixed>,
    /// The ring changes this window made and is waiting on, and the devices it has armed.
    ring_pending: BTreeSet<String>,
    armed: BTreeSet<String>,
    /// Devices whose arming failed: not retried until the setting or the device changes.
    ring_failed: BTreeSet<String>,
    /// What to say on the status line, taken by the window's poll.
    note: Option<String>,
}

/// A headless scene's recorder.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fixed {
    pub status: Status,
    pub saving: bool,
    pub starting: bool,
}

impl Rec {
    /// Starts the API thread (not in headless scenes).
    pub fn start(&mut self, waker: rune::Waker) {
        self.start_with(waker, sim_api::call_method);
    }

    pub(crate) fn start_with(&mut self, waker: rune::Waker, call: Call) {
        let (jobs, rx) = channel::<Job>();
        let results: Results = Arc::default();
        let out = results.clone();
        let spawned = std::thread::Builder::new().name("simee-record".into()).spawn(move || {
            let mut session = sim_api::Session::default();
            for (kind, method, params) in rx {
                let device = params["device"].as_str().unwrap_or_default().to_owned();
                let result = call(&mut session, method, &params);
                let done = match kind.as_str() {
                    "status" => Done::Status(result),
                    "start" => Done::Started(result),
                    "stop" => Done::Stopped(result),
                    "save" => Done::Saved(result),
                    _ => Done::Ring(params["seconds"].as_u64().unwrap_or(0), result),
                };
                if let Ok(mut r) = out.lock() {
                    r.push((device, done));
                }
                waker();
            }
        });
        if spawned.is_ok() {
            self.worker = Some(Worker { jobs, results });
        }
    }

    fn submit(&self, kind: &str, method: &'static str, device: &str, mut params: Value) -> bool {
        params["device"] = json!(device);
        self.worker.as_ref().is_some_and(|w| w.jobs.send((kind.to_owned(), method, params)).is_ok())
    }

    /// A headless scene's recorder in a fixed state.
    pub fn fixed(f: Fixed) -> Rec {
        Rec { fixed: Some(f), ..Rec::default() }
    }

    /// Sets a headless scene's state.
    pub fn set_fixed(&mut self, f: Fixed) {
        self.fixed = Some(f);
    }

    /// What the device's recorder last said.
    pub fn status(&self) -> &Status {
        self.fixed.as_ref().map_or(&self.status, |f| &f.status)
    }

    pub fn recording(&self) -> bool {
        self.status().take.is_some()
    }

    pub fn saving(&self) -> bool {
        self.fixed.as_ref().map_or(self.saving, |f| f.saving)
    }

    pub(crate) fn starting(&self) -> bool {
        self.fixed.as_ref().map_or(self.starting, |f| f.starting)
    }

    /// Whether a read is asked for and not yet answered.
    pub fn reading(&self) -> bool {
        self.read_pending
    }

    /// Whether the window has read, or is about to read, a device's status: its overlay shows.
    pub fn polling(&self) -> bool {
        self.polled_at.is_some()
    }

    /// The line the last call left for the status line, once.
    pub fn take_note(&mut self) -> Option<String> {
        self.note.take()
    }

    /// One window poll at `t` (seconds). With `device` and `on` (an overlay is shown, the window
    /// visible) it reads the status when the overlay appears, after each call, and once a
    /// [`POLL`] while something on screen moves by itself (a take's time, a kept ring, `keeping`
    /// being the setting); otherwise it lets go of what it read and asks for nothing. Returns
    /// whether what is drawn changed.
    pub fn poll(&mut self, on: bool, device: Option<&str>, keeping: bool, t: f64, tx: &mut Tx) -> bool {
        let mut changed = self.drain();
        let device = device.filter(|_| on);
        if self.device.as_deref() != device {
            self.device = device.map(str::to_owned);
            changed |= std::mem::take(&mut self.status) != Status::default();
            (self.polled_at, self.read_pending) = (None, false);
            (self.starting, self.stopping, self.saving) = (false, false, false);
        }
        let Some(device) = self.device.clone() else { return changed };
        if self.fixed.is_some() {
            return changed;
        }
        let live = self.status.take.is_some() || self.status.ring.is_some() || keeping;
        let due = match self.polled_at {
            None => true,
            Some(at) => live && t - at >= POLL.as_secs_f64() - 1e-3,
        };
        if due {
            self.polled_at = Some(t);
            if !self.read_pending && self.submit("status", "record_status", &device, json!({})) {
                self.read_pending = true;
            }
        }
        if live {
            let since = self.polled_at.map_or(0.0, |at| t - at);
            tx.wake_after(Duration::from_secs_f64((POLL.as_secs_f64() - since).max(0.0)));
        }
        changed
    }

    /// Applies finished calls; returns whether the overlay changed.
    fn drain(&mut self) -> bool {
        let Some(w) = &self.worker else { return false };
        let done: Vec<_> = w.results.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default();
        let changed = !done.is_empty();
        for (device, d) in done {
            let ours = self.device.as_deref() == Some(device.as_str());
            match d {
                Done::Status(r) => {
                    self.read_pending = false;
                    if ours && let Ok(v) = r {
                        self.status = Status::parse(&v);
                    }
                }
                // Another device's start says nothing about this one's: leave `starting` and the
                // take alone (switching devices already cleared them).
                Done::Started(_) if !ours => {}
                Done::Started(r) => {
                    if ours {
                        self.starting = false;
                    }
                    match r {
                        Ok(v) => {
                            let id = v["id"].as_str().unwrap_or_default().to_owned();
                            self.status.take = Some(Take { id, t_ns: 0 });
                            self.polled_at = None;
                        }
                        Err(e) if ours => self.note = Some(format!("Can't record: {}", reason(&e))),
                        Err(_) => {}
                    }
                }
                Done::Stopped(r) => {
                    self.stopping = false;
                    self.status.take = None;
                    self.polled_at = None;
                    self.note = Some(match r {
                        Ok(v) => format!("Recording saved: {}", v["id"].as_str().unwrap_or("done")),
                        Err(e) => format!("Can't stop the recording: {}", reason(&e)),
                    });
                }
                Done::Saved(r) => {
                    self.saving = false;
                    self.note = Some(match r {
                        Ok(v) => format!("Saved the last {KEEP_S} s as {}", v["id"].as_str().unwrap_or("a recording")),
                        Err(e) => format!("Can't save the ring: {}", reason(&e)),
                    });
                }
                Done::Ring(seconds, r) => {
                    self.ring_pending.remove(&device);
                    match (seconds > 0, r) {
                        (true, Ok(_)) => {
                            self.armed.insert(device);
                            self.polled_at = None;
                        }
                        (true, Err(e)) => {
                            self.note = Some(format!("Can't keep the last {KEEP_S} s: {}", reason(&e)));
                            self.ring_failed.insert(device);
                        }
                        (false, _) => {
                            self.armed.remove(&device);
                            self.polled_at = None;
                        }
                    }
                }
            }
        }
        changed
    }

    /// A press on the button, for `device`: starts a take, or stops the one running. A call
    /// already out is not asked twice.
    pub fn toggle(&mut self, device: &str) {
        if self.starting() || self.stopping {
            return;
        }
        match self.status().take.clone() {
            Some(take) if self.fixed.is_none() => {
                self.stopping = self.submit("stop", "record_stop", device, json!({"id": take.id}));
            }
            None if self.fixed.is_none() => {
                // The desktop's own take lasts until it is stopped: no lease to renew.
                self.starting = self.submit("start", "record_start", device, json!({"lease_s": 0}));
                if !self.starting {
                    self.note = Some("Can't record: the recorder isn't running".into());
                }
            }
            _ => {}
        }
    }

    /// A press on the ring dot, for `device`: saves what the ring holds.
    pub fn save(&mut self, device: &str) {
        if self.saving() || self.fixed.is_some() {
            return;
        }
        if self.status.ring.is_none() {
            self.note = Some("Nothing to save: the ring is off".into());
            return;
        }
        self.saving = self.submit("save", "record_save", device, json!({"label": "desktop"}));
    }

    /// Arms the rings of `want` that are booted, and disarms those no longer wanted: the setting
    /// "Keep the last 60 s" made true. Called by the one window that owns the settings, every poll.
    pub fn sync_rings(&mut self, want: &BTreeSet<String>, booted: &BTreeSet<String>) {
        self.ring_failed.retain(|d| want.contains(d) && booted.contains(d));
        // A device that stopped took its ring with it.
        self.armed.retain(|d| booted.contains(d));
        for d in want.intersection(booted) {
            if !self.armed.contains(d) && !self.ring_pending.contains(d) && !self.ring_failed.contains(d) {
                self.set_ring(d, KEEP_S);
            }
        }
        let off: Vec<String> = self.armed.iter().filter(|d| !want.contains(*d)).cloned().collect();
        for d in off {
            if !self.ring_pending.contains(&d) {
                self.set_ring(&d, 0);
            }
        }
    }

    fn set_ring(&mut self, device: &str, seconds: u64) {
        if self.submit("ring", "record_ring", device, json!({"seconds": seconds})) {
            self.ring_pending.insert(device.to_owned());
        }
    }

    /// The devices this window has armed.
    pub fn armed(&self) -> &BTreeSet<String> {
        &self.armed
    }
}

/// An API error's first line, for the status line.
fn reason(e: &str) -> String {
    let first = e.split('\n').next().unwrap_or(e).trim();
    first.chars().take(160).collect()
}

/// `m:ss` for nanoseconds on the recording clock.
pub fn elapsed(t_ns: u64) -> String {
    let s = t_ns / 1_000_000_000;
    format!("{}:{:02}", s / 60, s % 60)
}

/// The ring dot's tone: green while there is room, amber past three quarters of its budget (it is
/// evicting the oldest next), red when it is full.
pub fn ring_tone(r: &RingState) -> Color {
    crate::hud::jank_color(Some(match r.used() {
        u if u >= 0.98 => Jank::Bad,
        u if u >= 0.75 => Jank::Some,
        _ => Jank::Smooth,
    }))
}

/// The ring dot's tooltip.
pub fn ring_help(r: &RingState, saving: bool) -> String {
    let held = format!("{} of {}", bytes(r.fill), bytes(r.bytes));
    if saving {
        format!("Saving the last {} s… ({held})", r.seconds)
    } else {
        format!("Keeping the last {} s: {held}. Press to save it", r.seconds)
    }
}

/// What the overlay shows: the button's state, the ring's, and whether any is drawn.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub recording: Option<Take>,
    pub busy: bool,
    pub ring: Option<RingState>,
    pub keeping: bool,
    pub saving: bool,
}

impl View {
    pub fn of(rec: &Rec, keeping: bool) -> View {
        View {
            recording: rec.status().take.clone(),
            busy: rec.starting() || rec.stopping,
            ring: rec.status().ring,
            keeping,
            saving: rec.saving(),
        }
    }
}

/// The record button's label and tooltip.
pub fn button_label(v: &View) -> &'static str {
    match (&v.recording, v.busy) {
        (Some(_), true) => "Stopping the recording",
        (Some(_), false) => "Stop recording (⌘⇧R)",
        (None, true) => "Starting the recording",
        (None, false) => "Record (⌘⇧R)",
    }
}

const BUTTON: f32 = 30.0;
/// The room the elapsed time takes, as `m:ss` in the mono caption (`62:05` still fits).
const TIME_W: f32 = 44.0;
const GAP: f32 = 6.0;
const PAD: f32 = 6.0;

/// The bar's width: its controls and what they are spaced by. Fixed, so the bar can be put at
/// the stage's center without being as wide as the stage (a wider bar would take the presses
/// meant for the device under it).
pub fn bar_width(v: &View) -> f32 {
    let buttons = 1 + usize::from(v.ring.is_some() || v.keeping);
    let time = v.recording.is_some();
    let items = buttons + usize::from(time);
    2.0 * PAD + buttons as f32 * BUTTON + if time { TIME_W } else { 0.0 } + (items - 1) as f32 * GAP
}

/// The widest the bar gets (ring dot, button and elapsed time): what a neighbor leaves room for.
pub fn bar_max_width() -> f32 {
    2.0 * PAD + 2.0 * BUTTON + TIME_W + 2.0 * GAP
}

/// The overlay: the ring dot, the record button and the elapsed time, in a plate at the stage's
/// bottom center (`room` is the stage's width as the last layout gave it). It is drawn the same
/// on a light or a dark window: white on a dark translucent plate, over any screen.
pub fn overlay<S: Queue>(v: &View, room: Option<f32>) -> El {
    overlay_at::<S>(v, room, INSET)
}

/// [`overlay`] with its inset from the stage's bottom edge given.
fn overlay_at<S: Queue>(v: &View, room: Option<f32>, bottom: f32) -> El {
    let white = Color::WHITE;
    let red = crate::hud::jank_color(Some(Jank::Bad));
    let width = bar_width(v);
    let left = room.map_or(0.0, |r| ((r - width) / 2.0).floor().max(0.0));
    let mut bar = row()
        .key(BAR_KEY)
        .pin(Some(left), None, None, Some(bottom))
        .w(width)
        .gap(GAP)
        .px(PAD)
        .py(5.0)
        .center_y()
        .radius(radius::LG)
        .fill(Color::BLACK.alpha(0.55));
    if let Some(r) = v.ring {
        let tone = if v.saving { crate::hud::jank_color(Some(Jank::Some)) } else { ring_tone(&r) };
        let help = ring_help(&r, v.saving);
        bar = bar.child(
            row()
                .key(RING_KEY)
                .role("button")
                .label(help.clone())
                .help(help)
                .size(BUTTON, BUTTON)
                .center()
                .radius(BUTTON / 2.0)
                .hover(white.alpha(0.16))
                .disabled(v.saving)
                .on_press(|s: &mut S| s.queue(Action::Record(Op::Save)))
                .child(icon(&icons::RING, 20.0).color(tone)),
        );
    } else if v.keeping {
        // Asked for, not armed: the device isn't running yet, or the ring is arming.
        let help = format!("{KEEP_LABEL}: waiting for the ring");
        bar = bar.child(
            row()
                .key(RING_KEY)
                .label(help.clone())
                .help(help)
                .size(BUTTON, BUTTON)
                .center()
                .child(icon(&icons::RING, 20.0).color(white.alpha(0.45))),
        );
    }
    let label = button_label(v);
    let glyph: &'static Icon = if v.recording.is_some() { &icons::STOP } else { &icons::RECORD_DOT };
    bar = bar.child(
        row()
            .key(BUTTON_KEY)
            .role("button")
            .label(label)
            .help(label)
            .size(BUTTON, BUTTON)
            .center()
            .radius(BUTTON / 2.0)
            .hover(white.alpha(0.16))
            .disabled(v.busy)
            .on_press(|s: &mut S| s.queue(Action::Record(Op::Toggle)))
            .child(icon(glyph, 20.0).color(if v.busy { red.alpha(0.5) } else { red })),
    );
    if let Some(take) = &v.recording {
        bar = bar.child(text(elapsed(take.t_ns)).key(TIME_KEY).font(type_::MONO_CAPTION).color(white).w(TIME_W));
    }
    bar
}

/// Whether the overlay is on the stage: a screen is shown, and it isn't the media view.
pub fn shown(s: &State) -> bool {
    s.showing_screen() && !s.media
}

// ----- the main window --------------------------------------------------------------------------

/// The device on the main window's stage, when it isn't out in a window of its own.
fn stage_device(s: &State) -> Option<String> {
    let udid = s.selected.clone()?;
    (!s.popouts.is_open(&udid)).then_some(udid)
}

/// The main window's poll: reads the status while its overlay shows, applies the setting to the
/// devices it names (pop-outs' changes too), and passes what the calls said to the status line.
/// Returns whether the view needs rebuilding.
pub fn poll_main(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    let flips = std::mem::take(&mut s.popouts.hub.borrow_mut().keep_rings);
    for (udid, on) in flips {
        set_keep(s, &udid, on);
    }
    let want: BTreeSet<String> = s.prefs.current.keep_ring.iter().filter(|(_, on)| **on).map(|(u, _)| u.clone()).collect();
    // Pop-outs read it every poll, for whichever device their focused pane shows.
    s.popouts.hub.borrow_mut().kept.clone_from(&want);
    let booted: BTreeSet<String> = if s.offline {
        BTreeSet::new()
    } else {
        s.devices.iter().filter(|d| d.state == sim_core::device::DeviceState::Booted).map(|d| d.udid.clone()).collect()
    };
    s.rec.sync_rings(&want, &booted);
    s.popouts.hub.borrow_mut().kept.clone_from(&want);
    let device = stage_device(s);
    let keep = device.as_deref().is_some_and(|u| keeping(s, u));
    let on = s.visible && shown(s);
    let mut changed = s.rec.poll(on, device.as_deref(), keep, t, tx);
    if let Some(note) = s.rec.take_note() {
        s.status = Some(note);
        changed = true;
    }
    changed
}

/// The setting for `udid`, on or off, kept in the settings.
pub fn set_keep(s: &mut State, udid: &str, on: bool) {
    if on {
        s.prefs.current.keep_ring.insert(udid.to_owned(), true);
    } else {
        s.prefs.current.keep_ring.remove(udid);
    }
}

/// Whether the device keeps its last [`KEEP_S`] seconds.
pub fn keeping(s: &State, udid: &str) -> bool {
    s.prefs.current.keep_ring.get(udid).copied().unwrap_or(false)
}

/// A press or key in the main window.
pub fn apply_main(s: &mut State, op: Op) {
    let Some(udid) = stage_device(s) else { return };
    match op {
        Op::Toggle => s.rec.toggle(&udid),
        Op::Save => s.rec.save(&udid),
        Op::KeepRing => {
            let on = !keeping(s, &udid);
            set_keep(s, &udid, on);
            s.status = Some(if on { format!("{KEEP_LABEL}: on") } else { format!("{KEEP_LABEL}: off") });
        }
    }
}

/// The main window's overlay, over a screen it shows; `room` is the stage's width.
pub fn main_overlay(s: &State, room: Option<f32>) -> Option<El> {
    let udid = stage_device(s)?;
    // Clear of a foldable's hinge controls along the bottom (#1485), as the HUD is (#1466).
    let bottom = if s.media { INSET } else { INSET.max(crate::scene::hud_bottom(s)) };
    shown(s).then(|| overlay_at::<State>(&View::of(&s.rec, keeping(s, &udid)), room, bottom))
}

/// ⌘⇧R: the record button's press (⌘⌥R is View > Resources).
pub fn is_key(k: &rune::KeyEvent) -> bool {
    k.key == rune::Key::Command('r') && k.mods.cmd && k.mods.shift && !k.mods.alt
}

// ----- input reported to the recorder ---------------------------------------------------------------

/// The `args` of a touch's `input` event: where, and which phase of the gesture.
pub fn touch_args(x: f32, y: f32, phase: sim_core::gesture::Phase) -> Value {
    json!({"x": x.round(), "y": y.round(), "phase": format!("{phase:?}").to_lowercase()})
}

/// Tells the recorder of `device` (when something records it) of one touch phase the window sent
/// by itself, without the API: a take's events track would otherwise miss what a person did by
/// hand (#1041). Cheap when nothing records.
pub fn note_touch(device: &str, x: f32, y: f32, phase: sim_core::gesture::Phase) {
    sim_api::note_input(device, "touch", touch_args(x, y, phase), sim_hostclock::mono_ns(), 0);
}

/// Tells the recorder of `device` of a key or button the window sent by itself.
pub fn note_key(device: &str, name: &str) {
    sim_api::note_input(device, "key", json!({"key": name}), sim_hostclock::mono_ns(), 0);
}

/// Tells the recorder of `device` of a hardware button the window sent by itself: once per press.
/// A release (the second call of every press) is the same key, not another.
#[cfg(any(target_os = "macos", test))]
pub fn note_button(device: &str, name: &str, direction: sim_core::hid::Direction) {
    if reports(direction) {
        note_key(device, name);
    }
}

/// Whether a button's `direction` is reported to the recorder: the press only.
#[cfg(any(target_os = "macos", test))]
fn reports(direction: sim_core::hid::Direction) -> bool {
    direction == sim_core::hid::Direction::Down
}

// ----- the palette and the Tools pane ------------------------------------------------------------

/// The Recording tools: Record, Save last 60 s and Keep the last 60 s, in the Screen, streaming
/// and logs section, on both platforms.
pub fn tools(ctx: &Context) -> Vec<Tool> {
    if ctx.platform.is_none() {
        return Vec::new();
    }
    let tool = |id: &str, label: &str, about: &str, glyph: &'static Icon, op: Op| {
        let mut t = Tool::new(format!("record:{id}"), format!("tool-record-{id}"), label).about(about).section(SECTION, glyph);
        t.does = crate::tools::Does::Act(Action::Record(op));
        t
    };
    vec![
        tool("toggle", "Record", "Start a recording of the screen, or stop the one running (⌘⇧R)", &icons::RECORD_DOT, Op::Toggle),
        tool("save", "Save last 60 s", "Save what the device's ring holds as a recording", &icons::RING, Op::Save),
        tool("keep", KEEP_LABEL, "Keep the device's last 60 s in memory, for Save last 60 s", &icons::RING, Op::KeepRing),
    ]
}

// ----- headless scenes -------------------------------------------------------------------------------

/// What a scene shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Case {
    /// The button alone.
    Idle,
    /// A take running, 1:23 in.
    Recording,
    /// The ring armed, a third of its budget used.
    Ring,
    /// The ring being saved.
    Saving,
}

/// The ring a scene holds: 60 s, 16 of 48 MiB.
pub fn scene_ring() -> RingState {
    RingState { seconds: KEEP_S, bytes: 48 << 20, fill: 16 << 20 }
}

/// A scene's recorder in `case`.
pub fn scene_state(s: &mut State, case: Case) {
    let take = (case == Case::Recording).then(|| Take { id: "20261201-101500-a1".into(), t_ns: 83_000_000_000 });
    let ring = matches!(case, Case::Ring | Case::Saving).then(scene_ring);
    if let Some(udid) = s.selected.clone() {
        set_keep(s, &udid, ring.is_some());
    }
    s.rec.set_fixed(Fixed { status: Status { take, ring }, saving: case == Case::Saving, starting: false });
}

macro_rules! scenes {
    ($($name:literal, $light:literal, $platform:ident, $case:ident;)*) => {
        /// `--scene record-<state>-<kind>` (and `-light`): each state on an iPhone, a Pixel, an
        /// Apple Watch and a Google TV.
        pub static SCENES: &[(&str, fn(&mut State))] = &[$(($name, |s| {
            crate::$platform(s);
            s.dark = !$light;
            scene_state(s, Case::$case);
        }),)*];
    };
}

scenes! {
    "record-idle-ios", false, demo, Idle;
    "record-recording-ios", false, demo, Recording;
    "record-ring-ios", false, demo, Ring;
    "record-saving-ios", false, demo, Saving;
    "record-idle-ios-light", true, demo, Idle;
    "record-recording-ios-light", true, demo, Recording;
    "record-ring-ios-light", true, demo, Ring;
    "record-saving-ios-light", true, demo, Saving;
    "record-idle-android", false, android_scene, Idle;
    "record-recording-android", false, android_scene, Recording;
    "record-ring-android", false, android_scene, Ring;
    "record-saving-android", false, android_scene, Saving;
    "record-idle-android-light", true, android_scene, Idle;
    "record-recording-android-light", true, android_scene, Recording;
    "record-ring-android-light", true, android_scene, Ring;
    "record-saving-android-light", true, android_scene, Saving;
    "record-idle-watch", false, apple_watch_scene, Idle;
    "record-recording-watch", false, apple_watch_scene, Recording;
    "record-ring-watch", false, apple_watch_scene, Ring;
    "record-saving-watch", false, apple_watch_scene, Saving;
    "record-idle-watch-light", true, apple_watch_scene, Idle;
    "record-recording-watch-light", true, apple_watch_scene, Recording;
    "record-ring-watch-light", true, apple_watch_scene, Ring;
    "record-saving-watch-light", true, apple_watch_scene, Saving;
    "record-idle-tv", false, tv_scene, Idle;
    "record-recording-tv", false, tv_scene, Recording;
    "record-ring-tv", false, tv_scene, Ring;
    "record-saving-tv", false, tv_scene, Saving;
    "record-idle-tv-light", true, tv_scene, Idle;
    "record-recording-tv-light", true, tv_scene, Recording;
    "record-ring-tv-light", true, tv_scene, Ring;
    "record-saving-tv-light", true, tv_scene, Saving;
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use rune::{Env, Mods, Runtime};
    use sim_core::platform::Platform;

    use super::*;

    /// The calls a fake API took, in order. Tests that use it hold [`serial`].
    static CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());
    static SERIAL: Mutex<()> = Mutex::new(());
    /// What the fake's `record_start` answers (an error message, or the id).
    static START: Mutex<Option<Result<&'static str, &'static str>>> = Mutex::new(None);
    /// Whether the fake's `record_status` says the device is idle.
    static IDLE: Mutex<bool> = Mutex::new(false);

    fn serial() -> MutexGuard<'static, ()> {
        let g = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        CALLS.lock().unwrap_or_else(PoisonError::into_inner).clear();
        *START.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *IDLE.lock().unwrap_or_else(PoisonError::into_inner) = false;
        g
    }

    fn calls() -> Vec<(String, Value)> {
        CALLS.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn methods() -> Vec<String> {
        calls().into_iter().map(|(m, _)| m).collect()
    }

    fn fake(_: &mut sim_api::Session, method: &str, p: &Value) -> Result<Value, String> {
        CALLS.lock().unwrap_or_else(PoisonError::into_inner).push((method.to_owned(), p.clone()));
        match method {
            "record_start" => match START.lock().unwrap_or_else(PoisonError::into_inner).unwrap_or(Ok("take-1")) {
                Ok(id) => Ok(json!({"id": id, "state": "recording"})),
                Err(e) => Err(e.to_owned()),
            },
            "record_stop" => Ok(json!({"id": p["id"], "state": "complete"})),
            "record_save" => Ok(json!({"id": "saved-1"})),
            "record_ring" => Ok(json!({"armed": p["seconds"].as_u64().unwrap_or(0) > 0})),
            "record_status" if *IDLE.lock().unwrap_or_else(PoisonError::into_inner) => Ok(json!({"ring": "off", "takes": []})),
            "record_status" => Ok(json!({
                "ring": {"armed": true, "seconds": 60, "bytes": 100, "fill": 80},
                "takes": [{"id": "take-1", "state": "recording", "t_ns": 5_000_000_000u64}],
            })),
            _ => Err(format!("unexpected {method}")),
        }
    }

    fn started() -> Rec {
        let mut r = Rec::default();
        r.start_with(Arc::new(|| {}), fake);
        r.device = Some("A1".to_owned());
        r
    }

    /// Drains `rec` as a window would until `done` holds.
    fn until(rec: &mut Rec, what: &str, done: impl Fn(&Rec) -> bool) {
        let start = Instant::now();
        while !done(rec) {
            assert!(start.elapsed() < Duration::from_secs(5), "{what}");
            std::thread::sleep(Duration::from_millis(5));
            rec.drain();
        }
    }

    // ----- what the API says -------------------------------------------------------------------

    #[test]
    fn the_status_is_a_take_and_a_ring_or_neither() {
        let off = Status::parse(&json!({"ring": "off", "takes": []}));
        assert_eq!(off, Status::default());
        let both = Status::parse(&json!({
            "ring": {"armed": true, "seconds": 60, "bytes": 48, "fill": 12},
            "takes": [{"id": "a", "state": "finalizing", "t_ns": 9}, {"id": "b", "state": "recording", "t_ns": 2_000_000_000u64}],
        }));
        assert_eq!(both.take, Some(Take { id: "b".into(), t_ns: 2_000_000_000 }), "a take that is finalizing is over");
        assert_eq!(both.ring, Some(RingState { seconds: 60, bytes: 48, fill: 12 }));
        let disarmed = Status::parse(&json!({"ring": {"armed": false}, "takes": []}));
        assert_eq!(disarmed.ring, None);
        assert_eq!(Status::parse(&json!(null)), Status::default(), "nothing readable is nothing running");
    }

    #[test]
    fn the_ring_dot_tone_follows_the_budget_and_the_time_is_minutes_and_seconds() {
        let ring = |fill| RingState { seconds: 60, bytes: 100, fill };
        let [g, a, r] = [10, 80, 100].map(|f| ring_tone(&ring(f)));
        assert!(g.g > g.r && a.r > a.b && r.r > r.g, "{g:?} {a:?} {r:?}");
        assert!(g != a && a != r);
        assert_eq!(RingState { seconds: 60, bytes: 0, fill: 5 }.used(), 0.0, "no budget is no ratio");
        assert_eq!((elapsed(0), elapsed(83_000_000_000), elapsed(3_725_000_000_000)), ("0:00".into(), "1:23".into(), "62:05".into()));
        assert_eq!(ring_help(&ring(25), false), format!("Keeping the last 60 s: {} of {}. Press to save it", bytes(25), bytes(100)));
        assert!(ring_help(&ring(1), true).starts_with("Saving the last 60 s"));
    }

    #[test]
    fn the_bar_is_as_wide_as_its_controls() {
        let v = |recording: bool, ring: bool| View {
            recording: recording.then(|| Take { id: "a".into(), t_ns: 0 }),
            busy: false,
            ring: ring.then(scene_ring),
            keeping: false,
            saving: false,
        };
        assert_eq!(bar_width(&v(false, false)), 2.0 * PAD + BUTTON);
        assert_eq!(bar_width(&v(false, true)), 2.0 * PAD + 2.0 * BUTTON + GAP);
        assert_eq!(bar_width(&v(true, true)), 2.0 * PAD + 2.0 * BUTTON + TIME_W + 2.0 * GAP);
    }

    // ----- the calls ------------------------------------------------------------------------

    #[test]
    fn a_press_starts_a_take_without_a_lease_and_the_next_stops_it() {
        let _g = serial();
        let mut rec = started();
        rec.device = Some("A1".into());
        rec.toggle("A1");
        assert!(rec.starting, "pressing twice asks once");
        rec.toggle("A1");
        until(&mut rec, "the start finished", |r| !r.starting);
        assert_eq!(methods(), ["record_start"]);
        assert_eq!(calls()[0].1, json!({"device": "A1", "lease_s": 0}), "its own take has no lease to renew");
        assert_eq!(rec.status().take.as_ref().map(|t| t.id.as_str()), Some("take-1"));
        rec.toggle("A1");
        until(&mut rec, "the stop finished", |r| !r.stopping);
        assert_eq!(calls()[1], ("record_stop".to_owned(), json!({"device": "A1", "id": "take-1"})));
        assert!(!rec.recording());
        assert_eq!(rec.take_note().as_deref(), Some("Recording saved: take-1"));
    }

    /// A take started for one device that finishes after focus moved to another (a split
    /// pop-out): the other device's button keeps its own state, and its stop names no take.
    #[test]
    fn another_devices_start_leaves_this_devices_button_alone() {
        let _g = serial();
        let mut rec = started();
        rec.device = Some("B2".into());
        rec.starting = true;
        let results = rec.worker.as_ref().unwrap().results.clone();
        results.lock().unwrap().push(("A1".into(), Done::Started(Ok(json!({"id": "take-A"})))));
        rec.drain();
        assert!(rec.starting, "B2's own start is still on its way");
        assert!(!rec.recording(), "A1's take isn't B2's");
        results.lock().unwrap().push(("B2".into(), Done::Started(Ok(json!({"id": "take-B"})))));
        rec.drain();
        assert!(!rec.starting);
        assert_eq!(rec.status().take.as_ref().map(|t| t.id.as_str()), Some("take-B"));
    }

    #[test]
    fn a_start_that_fails_says_why_and_leaves_the_button_idle() {
        let _g = serial();
        *START.lock().unwrap_or_else(PoisonError::into_inner) = Some(Err("no H.264 encoder here; build with --features openh264"));
        let mut rec = started();
        rec.device = Some("A1".into());
        rec.toggle("A1");
        until(&mut rec, "the start finished", |r| !r.starting);
        assert!(!rec.recording());
        assert_eq!(rec.take_note().as_deref(), Some("Can't record: no H.264 encoder here; build with --features openh264"));
        assert_eq!(rec.take_note(), None, "said once");
        assert!(!View::of(&rec, false).busy);
    }

    #[test]
    fn the_ring_dot_saves_what_the_ring_holds_and_says_what_it_saved() {
        let _g = serial();
        let mut rec = started();
        rec.save("A1");
        assert_eq!(rec.take_note().as_deref(), Some("Nothing to save: the ring is off"));
        assert!(methods().is_empty(), "no call for a ring that isn't there");
        rec.status.ring = Some(scene_ring());
        rec.save("A1");
        assert!(rec.saving());
        until(&mut rec, "the save finished", |r| !r.saving());
        assert_eq!(calls()[0], ("record_save".to_owned(), json!({"device": "A1", "label": "desktop"})));
        assert_eq!(rec.take_note().as_deref(), Some("Saved the last 60 s as saved-1"));
    }

    #[test]
    fn the_setting_arms_booted_devices_once_and_disarms_what_it_no_longer_names() {
        let _g = serial();
        let mut rec = started();
        let set = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<BTreeSet<String>>();
        // A shut-down device isn't armed; a booted one is, once.
        rec.sync_rings(&set(&["A1", "B2"]), &set(&["A1"]));
        rec.sync_rings(&set(&["A1", "B2"]), &set(&["A1"]));
        until(&mut rec, "armed", |r| r.armed().contains("A1"));
        assert_eq!(calls(), [("record_ring".to_owned(), json!({"device": "A1", "seconds": 60}))]);
        rec.sync_rings(&set(&["A1", "B2"]), &set(&["A1"]));
        assert_eq!(methods().len(), 1, "asked once");
        // B2 boots: armed. The setting turned off for A1: disarmed.
        rec.sync_rings(&set(&["B2"]), &set(&["A1", "B2"]));
        until(&mut rec, "swapped", |r| r.armed().contains("B2") && !r.armed().contains("A1"));
        let got = calls();
        assert!(got.contains(&("record_ring".to_owned(), json!({"device": "B2", "seconds": 60}))));
        assert!(got.contains(&("record_ring".to_owned(), json!({"device": "A1", "seconds": 0}))));
        // A device that stopped lost its ring: armed again when it boots.
        rec.sync_rings(&set(&["B2"]), &set(&["A1"]));
        assert!(rec.armed().is_empty());
        rec.sync_rings(&set(&["B2"]), &set(&["A1", "B2"]));
        until(&mut rec, "armed again", |r| r.armed().contains("B2"));
    }

    // ----- the windows ------------------------------------------------------------------------

    fn window(scene: fn(&mut State), size: (f32, f32)) -> Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::view::view, size, Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.on_key = Some(crate::on_key);
        rt.frame(0.0);
        rt
    }

    fn run(rt: &mut Runtime<State>, secs: f64) {
        for _ in 0..(secs * 60.0) as usize {
            rt.frame(1.0 / 60.0);
        }
    }

    fn info(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
    }

    fn scene(name: &str) -> fn(&mut State) {
        SCENES.iter().find(|(n, _)| *n == name).unwrap_or_else(|| panic!("no scene {name}")).1
    }

    #[test]
    fn every_scene_draws_its_state_on_every_form_factor_in_both_themes() {
        for kind in ["ios", "android", "watch", "tv"] {
            for light in ["", "-light"] {
                for (state, ring, time) in
                    [("idle", false, None), ("recording", false, Some("1:23")), ("ring", true, None), ("saving", true, None)]
                {
                    let name = format!("record-{state}-{kind}{light}");
                    let mut rt = window(scene(&name), (1240.0, 870.0));
                    run(&mut rt, 0.2);
                    let button = info(&rt, BUTTON_KEY).unwrap_or_else(|| panic!("{name}: the button"));
                    assert_eq!(
                        button.label.as_deref().is_some_and(|l| l.starts_with("Stop")),
                        state == "recording",
                        "{name}: stop while recording"
                    );
                    assert_eq!(info(&rt, RING_KEY).is_some(), ring, "{name}: the ring dot");
                    assert_eq!(info(&rt, TIME_KEY).and_then(|e| e.text).as_deref(), time, "{name}: the elapsed time");
                    assert_eq!(rt.state.dark, light.is_empty(), "{name}");
                    let stage = info(&rt, "stage-area").expect("the stage");
                    let bar = info(&rt, BAR_KEY).expect("the bar");
                    let (mid, center) = (stage.rect[0] + stage.rect[2] / 2.0, bar.rect[0] + bar.rect[2] / 2.0);
                    assert!((center - mid).abs() <= 1.5, "{name}: bottom center: {center} of {mid}");
                    assert!(bar.rect[1] + bar.rect[3] <= stage.rect[1] + stage.rect[3] + 0.5, "{name}: inside the stage");
                    assert!(bar.rect[1] > stage.rect[1] + stage.rect[3] / 2.0, "{name}: in its lower half");
                    assert!(button.rect[2] >= 28.0 && button.rect[3] >= 28.0, "{name}: a target a pointer can hit");
                }
            }
        }
    }

    #[test]
    fn the_ring_dot_tells_its_budget_and_saving_says_so() {
        let rt = window(scene("record-ring-android"), (1240.0, 870.0));
        let tip = info(&rt, RING_KEY).and_then(|e| e.label).expect("a label");
        assert_eq!(tip, ring_help(&scene_ring(), false));
        assert!(tip.contains(&bytes(16 << 20)) && tip.contains(&bytes(48 << 20)), "{tip}");
        let saving = window(scene("record-saving-android"), (1240.0, 870.0));
        assert!(info(&saving, RING_KEY).and_then(|e| e.label).is_some_and(|l| l.starts_with("Saving")));
    }

    #[test]
    fn a_press_on_the_button_asks_for_a_take_and_a_press_beside_it_reaches_the_device() {
        let mut rt = window(scene("record-idle-android"), (1240.0, 870.0));
        run(&mut rt, 0.2);
        let button = info(&rt, BUTTON_KEY).expect("the button");
        let (x, y) = (button.rect[0] + button.rect[2] / 2.0, button.rect[1] + button.rect[3] / 2.0);
        let picked = rt.element_at_with(x, y, rune::Pick::new().interactive(true)).expect("the button takes the press");
        assert_eq!(picked.key(), Some(BUTTON_KEY));
        // Beside the bar, on the same line, is the device's.
        let bar = info(&rt, BAR_KEY).expect("the bar");
        let beside = (bar.rect[0] - 20.0, y);
        let under = rt.element_at_with(beside.0, beside.1, rune::Pick::new().interactive(true)).expect("something takes it");
        assert_eq!(under.key(), Some("device-screen"), "the bar takes no press outside itself");
        rt.poll = None;
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.actions.contains(&Action::Record(Op::Toggle)), "{:?}", rt.state.actions);
    }

    #[test]
    fn command_shift_r_is_the_buttons_press_and_other_chords_are_not() {
        let key = |c: char, mods: Mods| rune::KeyEvent { key: rune::Key::Command(c), mods };
        let cmd_shift = Mods { cmd: true, shift: true, ..Mods::default() };
        let cmd_alt = Mods { cmd: true, alt: true, ..Mods::default() };
        assert!(is_key(&key('r', cmd_shift)));
        assert!(!is_key(&key('r', cmd_alt)), "⌘⌥R is View > Resources");
        assert!(!is_key(&key('r', Mods { cmd: true, ..Mods::default() })));
        assert!(!is_key(&key('f', cmd_shift)));
        let mut rt = window(scene("record-idle-ios"), (1240.0, 870.0));
        rt.poll = None;
        rt.key(key('r', cmd_shift));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.actions.contains(&Action::Record(Op::Toggle)));
        rt.state.actions.clear();
        rt.key(key('r', cmd_alt));
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.actions.contains(&Action::Record(Op::Toggle)), "Resources keeps its chord");
    }

    #[test]
    fn nothing_reads_the_status_while_no_overlay_shows() {
        // A window with no screen (the empty stage) draws no overlay and reads nothing.
        let mut rt = window(crate::empty, (1240.0, 870.0));
        run(&mut rt, 2.5);
        assert!(info(&rt, BUTTON_KEY).is_none());
        assert!(!rt.state.rec.polling() && !rt.state.rec.reading());
        // Hidden, a window with a screen lets go of what it read.
        let mut rt = window(crate::demo, (1240.0, 870.0));
        run(&mut rt, 1.2);
        assert!(rt.state.rec.polling(), "shown: it reads");
        rt.update(|s, tx| crate::on_visibility(s, false, tx));
        run(&mut rt, 1.2);
        assert!(!rt.state.rec.polling(), "hidden: it asks for nothing");
        rt.update(|s, tx| crate::on_visibility(s, true, tx));
        run(&mut rt, 1.2);
        assert!(rt.state.rec.polling(), "and resumes on show");
    }

    #[test]
    fn a_running_take_is_read_once_a_second_by_device_and_never_renews_a_lease() {
        let _g = serial();
        let mut rt = window(crate::demo, (1240.0, 870.0));
        rt.update(|s, _| {
            s.rec.start_with(Arc::new(|| {}), fake);
            s.rec.polled_at = None;
        });
        run(&mut rt, 3.2);
        let reads: Vec<_> = calls().into_iter().filter(|(m, _)| m == "record_status").collect();
        assert!((3..=5).contains(&reads.len()), "about one a second: {}", reads.len());
        for (_, p) in &reads {
            assert!(p.get("lease_token").is_none() && p.get("id").is_none(), "by device only: {p}");
            assert_eq!(p["device"], json!(rt.state.selected));
        }
        let t = rt.state.rec.status().take.clone();
        assert_eq!(t, Some(Take { id: "take-1".into(), t_ns: 5_000_000_000 }), "what the API said is what is drawn");
        assert_eq!(info(&rt, TIME_KEY).and_then(|e| e.text).as_deref(), Some("0:05"));
        assert!(info(&rt, RING_KEY).is_some(), "and the ring it says is armed");
    }

    #[test]
    fn an_idle_button_reads_once_and_leaves_a_still_window_asleep() {
        let _g = serial();
        *IDLE.lock().unwrap_or_else(PoisonError::into_inner) = true;
        let mut rt = window(crate::demo, (1240.0, 870.0));
        rt.update(|s, _| {
            s.rec.start_with(Arc::new(|| {}), fake);
            s.rec.polled_at = None;
        });
        run(&mut rt, 4.0);
        assert_eq!(methods(), ["record_status"], "once, when the overlay appeared");
        assert!(info(&rt, BUTTON_KEY).is_some());
        // A press reads again after the call, and a take then keeps the clock ticking.
        *IDLE.lock().unwrap_or_else(PoisonError::into_inner) = false;
        let udid = rt.state.selected.clone().expect("a device");
        rt.update(|s, _| s.rec.toggle(&udid));
        run(&mut rt, 2.5);
        assert!(methods().contains(&"record_start".to_owned()));
        assert!(methods().iter().filter(|m| *m == "record_status").count() >= 2, "{:?}", methods());
    }

    // ----- the setting -------------------------------------------------------------------------

    #[test]
    fn keep_the_last_60_s_is_per_device_off_by_default_and_persisted() {
        let mut rt = window(crate::demo, (1240.0, 870.0));
        let udid = rt.state.selected.clone().expect("a device");
        assert!(!keeping(&rt.state, &udid), "off by default");
        rt.state.actions.push(Action::Record(Op::KeepRing));
        run(&mut rt, 0.2);
        assert!(keeping(&rt.state, &udid));
        assert_eq!(rt.state.status.as_deref(), Some("Keep the last 60 s: on"));
        assert!(!keeping(&rt.state, "another-device"), "per device");
        let saved = serde_json::to_string(&rt.state.prefs.current).expect("settings");
        let back: crate::settings::Settings = serde_json::from_str(&saved).expect("read back");
        assert_eq!(back.keep_ring.get(&udid), Some(&true), "a relaunch reads it back");
        let old: crate::settings::Settings = serde_json::from_str("{}").expect("an older file");
        assert!(old.keep_ring.is_empty(), "a file from before it has none");
        rt.state.actions.push(Action::Record(Op::KeepRing));
        run(&mut rt, 0.2);
        assert!(!keeping(&rt.state, &udid) && rt.state.prefs.current.keep_ring.is_empty(), "off removes it");
        let mut gone = back;
        gone.prune_popouts(|_| false);
        assert!(gone.keep_ring.is_empty(), "a device that is gone takes its setting with it");
    }

    #[test]
    fn the_palette_and_the_tools_pane_have_record_save_and_keep_on_both_platforms() {
        for platform in [Platform::Ios, Platform::Android] {
            let ctx = Context { platform: Some(platform), ..Context::default() };
            let all = crate::registry::Registry::standard().tools(&ctx);
            let ours: Vec<&Tool> = all.iter().filter(|t| t.id.starts_with("record:")).collect();
            let labels: Vec<&str> = ours.iter().map(|t| t.label.as_str()).collect();
            assert_eq!(labels, ["Record", "Save last 60 s", "Keep the last 60 s"], "{platform:?}");
            assert!(ours.iter().all(|t| t.runnable() && t.listed && t.why_not.is_none()));
            let save = ours.iter().find(|t| t.id == "record:save").expect("save");
            assert_eq!(save.does, crate::tools::Does::Act(Action::Record(Op::Save)), "the same action as the dot's press");
        }
        assert!(tools(&Context::default()).is_empty(), "no device, no tools");
    }

    // ----- input the window sends by hand ------------------------------------------------------

    #[test]
    fn a_touch_is_reported_as_where_and_which_phase() {
        use sim_core::gesture::Phase;
        assert_eq!(touch_args(10.4, 20.6, Phase::Down), json!({"x": 10.0, "y": 21.0, "phase": "down"}));
        assert_eq!(touch_args(0.0, 0.0, Phase::Up)["phase"], "up");
        // With nothing recording the device, noting input is a no-op.
        note_touch("A1", 1.0, 2.0, Phase::Down);
        note_key("A1", "home");
    }

    #[test]
    fn a_button_is_reported_once_per_press_not_again_on_its_release() {
        use sim_core::hid::Direction;
        assert!(reports(Direction::Down));
        assert!(!reports(Direction::Up));
        note_button("A1", "home", Direction::Up);
    }

    #[test]
    fn a_take_started_for_another_device_is_not_this_devices() {
        let mut r = Rec::default();
        r.start_with(Arc::new(|| {}), fake);
        r.device = Some("A1".into());
        r.starting = true;
        let w = r.worker.as_ref().expect("a worker");
        w.results.lock().expect("lock").push(("B2".into(), Done::Started(Ok(json!({"id": "x"})))));
        r.drain();
        assert!(r.starting && r.status.take.is_none(), "B2's take isn't A1's, and A1's start is still in flight");
        let w = r.worker.as_ref().expect("a worker");
        w.results.lock().expect("lock").push(("A1".into(), Done::Started(Ok(json!({"id": "y"})))));
        r.drain();
        assert!(!r.starting);
        assert_eq!(r.status.take.map(|t| t.id), Some("y".into()), "its own is");
    }
}
