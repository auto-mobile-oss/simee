//! Resource mode (#276, #701): what the host has left and what each running device costs, in the
//! left pane's device list. Host gauges (busy CPU, load per core, memory pressure, swap, disk,
//! thermal state and the admission verdict) come from the API's `host` and sit above the list
//! ([`host_summary`]); each running device's row gains four sparklines of the last minute (CPU,
//! memory, network and energy, [`row_cells`]) from `devices_usage`, each in a fixed slot with no
//! number in the row, so nothing moves as values change (the value is in the slot's tooltip).
//! The list's sort control adds CPU, memory and energy while the mode is on
//! ([`crate::list::extra_keys`]). A row's click does what it always does: shows the device. A
//! running device's row also has Stop the stream (while one runs) and Shut down.
//!
//! ⌘⌥R, View > Resources or the Resources toggle pinned at the bottom of the device list (#602)
//! turns the mode on and off (showing the list if it was hidden). It is not one of the right
//! sidebar's panes, and the right panel never shows it (#662, #701). Its state persists in
//! [`crate::settings`].
//!
//! Idle cost is near zero: the mode samples at most once every [`INTERVAL`] and only while it
//! shows (the list visible, the window on screen); off, it asks for no sample and no wake. The
//! API reads the host sampler the window's API server already runs (`sim_host::global`), on a
//! worker thread of its own, so the UI never waits. A sample that changes nothing on screen
//! (values are rounded to what the mode shows) draws no frame.
//!
//! The sampler reports no per-device network traffic yet (the always-on monitors, #666, will):
//! until it does, the network slot is there, empty, and its tooltip says why.

use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, El, Shape, Tx, canvas, col, el, row, text};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_api::Session;

use crate::panes::{Cause, Side, Target};
use crate::{Action, State, icons};

/// Seconds between samples while the panel shows.
pub const INTERVAL: f64 = 1.0;

/// Samples a sparkline keeps: the last minute at [`INTERVAL`].
pub const HISTORY: usize = 60;

/// A gap this long between two samples (the panel was hidden) starts the sparklines afresh, so
/// they never join two minutes that weren't next to each other.
const GAP: f64 = 3.0 * INTERVAL;

/// The mode's saved settings. (Files from before #701 also have the old panel's `sort`; the
/// list's own sort replaced it, and the field is ignored.)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// Resource mode is on.
    pub visible: bool,
}

// ----- data -------------------------------------------------------------------------------------

/// The host, rounded to what the gauges show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Host {
    pub cpus: usize,
    /// Busy CPU over the last second, percent of one core (`cpus * 100` is every core busy).
    pub cpu_pct: Option<f64>,
    pub load_one: Option<f64>,
    /// `normal`, `warning` or `critical`.
    pub memory_level: Option<String>,
    pub memory_free_pct: Option<f64>,
    pub swap_used: u64,
    pub swap_total: u64,
    pub disk_free: Option<u64>,
    pub disk_total: Option<u64>,
    /// `nominal`, `fair`, `serious` or `critical`.
    pub thermal: Option<String>,
    /// `admit`, `hold` or `backoff`.
    pub verdict: Option<String>,
}

/// One running device, rounded to what its row shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    /// A simulator's UDID or an AVD's name (what the API and the window's list call it).
    pub id: String,
    pub name: String,
    /// `ios` or `android`.
    pub platform: String,
    /// CPU over the last second, percent of one core.
    pub cpu_pct: Option<f64>,
    /// Physical footprint (resident where the host reports none).
    pub memory: u64,
    pub read_per_s: Option<f64>,
    pub write_per_s: Option<f64>,
    pub energy_w: Option<f64>,
    /// Network traffic in and out, bytes per second: `None` until the sampler reports it (#666).
    pub net_per_s: Option<f64>,
    /// The device's running stream (`stream_id`), if one runs in this process.
    pub stream: Option<String>,
}

/// One sample: the host and the running devices.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    pub host: Host,
    pub rows: Vec<Row>,
    /// Why per-device usage is unavailable on this host.
    pub unavailable: Option<String>,
}

fn round(v: Option<f64>, step: f64) -> Option<f64> {
    v.filter(|v| v.is_finite()).map(|v| (v / step).round() * step)
}

/// Bytes rounded to the MiB.
fn mib(v: u64) -> u64 {
    (v + (1 << 19)) >> 20 << 20
}

fn opt_u64(v: &Value) -> Option<u64> {
    v.as_u64()
}

fn opt_str(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}

/// A sample from the API's `host`, `devices_usage` and `streams` answers.
pub fn reading(host: &Value, usage: &Value, streams: &Value) -> Reading {
    let snap = &host["snapshot"];
    let mem = &snap["memory"];
    let cpus = snap["cpus"].as_u64().or_else(|| usage["host"]["cpus"].as_u64()).unwrap_or(0) as usize;
    let h = Host {
        cpus,
        cpu_pct: round(usage["host"]["cpu_pct"]["1s"].as_f64(), 1.0),
        load_one: round(snap["load"]["one"].as_f64(), 0.01),
        memory_level: opt_str(&mem["level"]),
        memory_free_pct: round(mem["free_percent"].as_f64(), 1.0),
        swap_used: mem["swap_used_bytes"].as_u64().map_or(0, mib),
        swap_total: mem["swap_total_bytes"].as_u64().map_or(0, mib),
        disk_free: opt_u64(&snap["disk"]["free_bytes"]).map(mib),
        disk_total: opt_u64(&snap["disk"]["total_bytes"]).map(mib),
        thermal: opt_str(&host["thermal_state"]),
        verdict: opt_str(&host["verdict"]["verdict"]),
    };
    let live: Vec<(&str, &str)> = streams
        .as_array()
        .map(|a| {
            a.iter().filter(|s| s["state"] != "ended").filter_map(|s| Some((s["device"].as_str()?, s["stream_id"].as_str()?))).collect()
        })
        .unwrap_or_default();
    let rows = usage["devices"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|d| {
                    let id = d["id"].as_str()?.to_owned();
                    let footprint = d["footprint_bytes"].as_u64().unwrap_or(0);
                    let memory = if footprint > 0 { footprint } else { d["resident_bytes"].as_u64().unwrap_or(0) };
                    let stream = live.iter().find(|(dev, _)| dev.eq_ignore_ascii_case(&id)).map(|(_, s)| (*s).to_owned());
                    Some(Row {
                        name: d["name"].as_str().unwrap_or(&id).to_owned(),
                        platform: d["platform"].as_str().unwrap_or("").to_owned(),
                        cpu_pct: round(d["cpu_pct"]["1s"].as_f64(), 0.1),
                        memory: mib(memory),
                        read_per_s: round(d["disk_read_bytes_per_s"]["1s"].as_f64(), 1024.0),
                        write_per_s: round(d["disk_write_bytes_per_s"]["1s"].as_f64(), 1024.0),
                        energy_w: round(d["energy_w"]["1s"].as_f64(), 0.1),
                        net_per_s: None,
                        stream,
                        id,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let unavailable = (usage["available"] == false).then(|| usage["reason"].as_str().unwrap_or("unavailable").to_owned());
    Reading { host: h, rows, unavailable }
}

/// The last [`HISTORY`] values of one series, in a fixed ring: no allocation per sample.
#[derive(Clone, Debug, PartialEq)]
pub struct Spark {
    buf: [f32; HISTORY],
    len: usize,
    /// Where the next value goes.
    head: usize,
}

impl Default for Spark {
    fn default() -> Self {
        Spark { buf: [0.0; HISTORY], len: 0, head: 0 }
    }
}

impl Spark {
    /// Adds `v`, dropping the oldest once full. Returns whether the line changed: a full ring of
    /// the same value stays the same line.
    pub fn push(&mut self, v: f32) -> bool {
        let same = self.len == HISTORY && self.buf.iter().all(|&x| x.to_bits() == v.to_bits());
        self.buf[self.head] = v;
        self.head = (self.head + 1) % HISTORY;
        self.len = (self.len + 1).min(HISTORY);
        !same
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// The values, oldest first.
    pub fn values(&self) -> impl Iterator<Item = f32> + '_ {
        let start = (self.head + HISTORY - self.len) % HISTORY;
        (0..self.len).map(move |i| self.buf[(start + i) % HISTORY])
    }

    /// The newest value.
    pub fn last(&self) -> Option<f32> {
        (self.len > 0).then(|| self.buf[(self.head + HISTORY - 1) % HISTORY])
    }

    /// The mean over what it holds: what the resource sorts rank on, so a one-second spike
    /// doesn't reorder the list.
    pub fn mean(&self) -> Option<f32> {
        (self.len > 0).then(|| self.values().sum::<f32>() / self.len as f32)
    }
}

/// A device's four sparklines, one per [`Metric`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    /// Percent of one core.
    pub cpu: Spark,
    /// MiB.
    pub memory: Spark,
    /// KiB per second, in and out; empty while the sampler reports none.
    pub network: Spark,
    /// Watts; empty where the host reports none.
    pub energy: Spark,
}

impl History {
    pub fn of(&self, m: Metric) -> &Spark {
        match m {
            Metric::Cpu => &self.cpu,
            Metric::Memory => &self.memory,
            Metric::Network => &self.network,
            Metric::Energy => &self.energy,
        }
    }
}

/// What a row's sparklines show, in their order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    Cpu,
    Memory,
    Network,
    Energy,
}

impl Metric {
    pub const ALL: [Metric; 4] = [Metric::Cpu, Metric::Memory, Metric::Network, Metric::Energy];

    pub fn id(self) -> &'static str {
        match self {
            Metric::Cpu => "cpu",
            Metric::Memory => "memory",
            Metric::Network => "network",
            Metric::Energy => "energy",
        }
    }

    /// What it is, in tooltips and to assistive tech.
    pub fn label(self) -> &'static str {
        match self {
            Metric::Cpu => "CPU",
            Metric::Memory => "Memory",
            Metric::Network => "Network",
            Metric::Energy => "Energy",
        }
    }

    /// The column's heading, short enough for a quarter of the narrowest list.
    pub fn heading(self) -> &'static str {
        match self {
            Metric::Cpu => "CPU",
            Metric::Memory => "Mem",
            Metric::Network => "Net",
            Metric::Energy => "Energy",
        }
    }

    /// The scale: the least range a line spans, and whether it starts from 0 (memory moves
    /// little against its size, so its line starts from its own lowest value).
    fn scale(self) -> (f32, bool) {
        match self {
            Metric::Cpu => (10.0, true),
            Metric::Memory => (64.0, false),
            Metric::Network => (64.0, true),
            Metric::Energy => (1.0, true),
        }
    }

    fn color(self) -> Color {
        tok::accent(
            match self {
                Metric::Cpu => 0,
                Metric::Memory => 1,
                Metric::Network => 5,
                Metric::Energy => 3,
            },
            true,
        )
    }

    /// A value as the tooltip says it.
    fn say(self, v: f32) -> String {
        match self {
            Metric::Cpu => format!("{v:.1}% of a core"),
            Metric::Memory => bytes((v as u64) << 20),
            Metric::Network => rate(Some(f64::from(v) * 1024.0)),
            Metric::Energy => format!("{v:.1} W"),
        }
    }
}

/// When to sample: at most once every [`INTERVAL`], one at a time, only while showing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pacer {
    asked: Option<f64>,
    in_flight: bool,
}

impl Pacer {
    pub fn due(&self, now: f64, showing: bool) -> bool {
        showing && !self.in_flight && self.asked.is_none_or(|a| now - a >= INTERVAL)
    }

    pub fn ask(&mut self, now: f64) {
        self.asked = Some(now);
        self.in_flight = true;
    }

    pub fn landed(&mut self) {
        self.in_flight = false;
    }

    /// The next sample is due at once (after a quick action, so the gauges follow it).
    pub fn hurry(&mut self) {
        self.asked = None;
    }

    #[cfg(test)]
    pub fn in_flight(&self) -> bool {
        self.in_flight
    }

    /// Seconds until the next sample is due, for a wake; `None` while hidden or waiting on one
    /// (the worker wakes the window when it lands).
    pub fn wake_in(&self, now: f64, showing: bool) -> Option<f64> {
        if !showing || self.in_flight {
            return None;
        }
        Some(self.asked.map_or(0.0, |a| (a + INTERVAL - now).max(0.0)))
    }
}

// ----- the worker -------------------------------------------------------------------------------

/// Work for the panel's API thread.
#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    Sample,
    /// Shut down a device the window doesn't show (the shown one goes through [`Action::Shutdown`]).
    Shutdown {
        device: String,
        platform: String,
        name: String,
    },
    StopStream {
        stream: String,
        name: String,
    },
}

impl Job {
    /// The API calls the job makes, in order.
    pub fn calls(&self) -> Vec<(&'static str, Value)> {
        match self {
            Job::Sample => vec![("host", json!({})), ("devices_usage", json!({})), ("streams", json!({}))],
            Job::Shutdown { device, platform, .. } => vec![("shutdown", json!({"device": device, "platform": platform}))],
            Job::StopStream { stream, .. } => vec![("stream_stop", json!({"stream_id": stream}))],
        }
    }
}

/// What a finished job hands back.
#[derive(Debug)]
enum Outcome {
    Sample(Result<Reading, String>),
    /// A quick action's status line, whether it worked, and the device it shut down (or tried to).
    Done(String, bool, Option<String>),
}

/// The API, as the panel calls it (a stand-in in tests).
pub type Call = fn(&mut Session, &str, &Value) -> Result<Value, String>;

fn run(call: Call, session: &mut Session, job: &Job) -> Outcome {
    if let Job::Shutdown { device, .. } = job {
        // A pop-out lets go only after this works: restore its keyboard layout first (#1244).
        crate::keyboard_follow::restore_before_stop(device);
    }
    let mut answers = job.calls().into_iter().map(|(method, params)| call(session, method, &params));
    match job {
        Job::Sample => {
            let host = answers.next().unwrap_or_else(|| Err("no answer".into()));
            let usage = answers.next().unwrap_or_else(|| Err("no answer".into()));
            let streams = answers.next().and_then(Result::ok).unwrap_or(Value::Null);
            Outcome::Sample(host.map(|h| {
                let mut r = reading(&h, usage.as_ref().unwrap_or(&Value::Null), &streams);
                if let Err(e) = usage {
                    r.unavailable = Some(e);
                }
                r
            }))
        }
        Job::Shutdown { name, device, .. } => match answers.next() {
            Some(Ok(_)) => Outcome::Done(format!("{name}: shut down"), true, Some(device.clone())),
            Some(Err(e)) => Outcome::Done(format!("shut down {name}: {e}"), false, Some(device.clone())),
            None => Outcome::Done(format!("shut down {name}: no answer"), false, Some(device.clone())),
        },
        Job::StopStream { name, .. } => match answers.next() {
            Some(Ok(_)) => Outcome::Done(format!("{name}: stream stopped"), true, None),
            Some(Err(e)) => Outcome::Done(format!("stop {name}'s stream: {e}"), false, None),
            None => Outcome::Done(format!("stop {name}'s stream: no answer"), false, None),
        },
    }
}

struct Worker {
    jobs: mpsc::Sender<Job>,
    results: Arc<Mutex<Vec<Outcome>>>,
}

impl Worker {
    fn spawn(call: Call, waker: rune::Waker) -> Option<Worker> {
        let (tx, rx) = mpsc::channel::<Job>();
        let results: Arc<Mutex<Vec<Outcome>>> = Arc::default();
        let out = results.clone();
        let spawned = std::thread::Builder::new().name("simee-resources".into()).spawn(move || {
            let mut session = Session::default();
            for job in rx {
                let outcome = run(call, &mut session, &job);
                if let Ok(mut r) = out.lock() {
                    r.push(outcome);
                }
                waker();
            }
        });
        spawned.ok().map(|_| Worker { jobs: tx, results })
    }
}

/// What one [`Resources::tick`] did.
#[derive(Debug, Default, PartialEq)]
pub struct Tick {
    /// Something on screen changed.
    pub changed: bool,
    /// Status lines from quick actions.
    pub status: Vec<String>,
    /// A quick action worked: the device list should be scanned again.
    pub rescan: bool,
    /// Devices the API shut down.
    pub stopped: Vec<String>,
    /// Devices whose shutdown failed: the next scan says what they are.
    pub refused: Vec<String>,
    /// Seconds until the next sample is due.
    pub wake: Option<f64>,
}

/// The panel's state: the last sample, the sparklines, and its line to the API.
pub struct Resources {
    pub reading: Option<Reading>,
    pub history: HashMap<String, History>,
    /// Why the last sample failed.
    pub error: Option<String>,
    /// Quick actions waiting for `poll`.
    pub queued: Vec<Job>,
    pacer: Pacer,
    landed_at: Option<f64>,
    call: Call,
    /// Set by `setup` in a live window: headless scenes and tests never start the thread.
    waker: Option<rune::Waker>,
    worker: Option<Worker>,
    /// The window lists a scope's devices only ([`crate::scope`]); set by `connect`.
    pub scoped: bool,
    /// The pointer is over the device list: its order holds still ([`Resources::reorder`]).
    pub hover: bool,
    /// What the resource sorts rank on: each device's means as of the last [`Resources::reorder`].
    means: HashMap<String, [Option<f32>; 4]>,
    ordered_at: Option<f64>,
    /// `rank_now` ranked: the next `reorder` only takes its clock as the ranking's time.
    ranked_now: bool,
    /// "Other running" lists every device, not the busiest few.
    pub others_open: bool,
}

/// A mean at the precision the sorts rank on: devices within a step of each other tie, and the
/// name orders them, so two close devices don't trade places at every ranking.
fn coarse(m: Metric, v: f32) -> f32 {
    let step = match m {
        Metric::Cpu => 5.0,
        Metric::Memory => 64.0,
        Metric::Network => 16.0,
        Metric::Energy => 0.25,
    };
    (v / step).round() * step
}

/// Seconds the resource sorts keep their order before ranking again.
pub const REORDER_EVERY: f64 = 5.0;

impl Default for Resources {
    fn default() -> Self {
        Self::with_call(sim_api::call_method)
    }
}

impl Resources {
    pub fn with_call(call: Call) -> Self {
        Resources {
            reading: None,
            history: HashMap::new(),
            error: None,
            queued: Vec::new(),
            pacer: Pacer::default(),
            landed_at: None,
            call,
            waker: None,
            worker: None,
            scoped: false,
            hover: false,
            means: HashMap::new(),
            ordered_at: None,
            ranked_now: false,
            others_open: false,
        }
    }

    /// Ranks the devices again from the minute's means when the order is due: every
    /// [`REORDER_EVERY`] seconds, and never while the pointer is over the list (a row moving
    /// under it would send the click to another device); the first ranking still goes through.
    /// Between rankings the sorts read the frozen means, so two devices with close means don't
    /// swap on every sample. Returns whether the order's input changed.
    pub fn reorder(&mut self, now: f64) -> bool {
        if std::mem::take(&mut self.ranked_now) {
            self.ordered_at = Some(now);
            return false;
        }
        if self.hover && !self.means.is_empty() {
            return false;
        }
        // A device the ranking doesn't know (just booted) or has dropped ranks without waiting.
        let same = self.means.len() == self.history.len() && self.history.keys().all(|id| self.means.contains_key(id));
        if same && self.ordered_at.is_some_and(|at| now - at < REORDER_EVERY) {
            return false;
        }
        self.ordered_at = Some(now);
        self.rank()
    }

    /// Ranks now, whatever the pointer or the clock say: choosing a sort shows its order at once.
    pub fn rank_now(&mut self) -> bool {
        self.ordered_at = None;
        self.ranked_now = true;
        self.rank()
    }

    fn rank(&mut self) -> bool {
        let fresh: HashMap<String, [Option<f32>; 4]> =
            self.history.iter().map(|(id, h)| (id.clone(), Metric::ALL.map(|m| h.of(m).mean().map(|v| coarse(m, v))))).collect();
        std::mem::replace(&mut self.means, fresh) != self.means
    }

    /// The mean `reorder` last saw for `metric` of the device `id`.
    pub fn mean(&self, id: &str, metric: Metric) -> Option<f32> {
        self.means.get(id)?[metric as usize]
    }

    /// Lets the panel reach the API; its thread starts at the first sample, so a panel never
    /// shown never starts one.
    pub fn connect(&mut self, waker: rune::Waker) {
        self.waker = Some(waker);
        // A scope that can't be read lists nothing, so it limits the panel too.
        self.scoped = match crate::scope::Scope::from_env() {
            Ok(scope) => scope.is_scoped(),
            Err(_) => true,
        };
    }

    /// Keeps the sample's rows for the devices in `listed` (the window's scoped list): the panel
    /// shows, and can stop or shut down, nothing outside the scope (#554). Returns whether a row
    /// went.
    pub fn retain_listed(&mut self, listed: &[&str]) -> bool {
        let Some(r) = self.reading.as_mut().filter(|_| self.scoped) else { return false };
        let before = r.rows.len();
        r.rows.retain(|row| listed.contains(&row.id.as_str()));
        r.rows.len() != before
    }

    fn send(&mut self, job: Job) -> bool {
        if self.worker.is_none()
            && let Some(waker) = self.waker.clone()
        {
            self.worker = Worker::spawn(self.call, waker);
        }
        self.worker.as_ref().is_some_and(|w| w.jobs.send(job).is_ok())
    }

    /// Applies a sample that landed at `now`. Returns whether anything shown changed.
    pub fn apply(&mut self, now: f64, r: Reading) -> bool {
        let mut changed = self.error.take().is_some();
        if self.landed_at.is_some_and(|at| now - at > GAP) {
            self.history.clear();
        }
        self.landed_at = Some(now);
        let before = self.history.len();
        self.history.retain(|id, _| r.rows.iter().any(|row| &row.id == id));
        changed |= self.history.len() != before;
        for row in &r.rows {
            let h = self.history.entry(row.id.clone()).or_default();
            changed |= h.cpu.push(row.cpu_pct.unwrap_or(0.0) as f32);
            changed |= h.memory.push((row.memory >> 20) as f32);
            // A series the host doesn't report stays empty rather than a flat zero.
            if let Some(net) = row.net_per_s {
                changed |= h.network.push((net / 1024.0) as f32);
            }
            if let Some(w) = row.energy_w {
                changed |= h.energy.push(w as f32);
            }
        }
        changed |= self.reading.as_ref() != Some(&r);
        self.reading = Some(r);
        changed
    }

    /// One poll at `now`: applies what the worker finished, sends queued actions, and asks for a
    /// sample when one is due and the panel is `showing`.
    pub fn tick(&mut self, now: f64, showing: bool) -> Tick {
        let mut tick = Tick::default();
        let done: Vec<Outcome> = match &self.worker {
            Some(w) => w.results.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default(),
            None => Vec::new(),
        };
        for outcome in done {
            match outcome {
                Outcome::Sample(Ok(r)) => {
                    self.pacer.landed();
                    tick.changed |= self.apply(now, r);
                }
                Outcome::Sample(Err(e)) => {
                    self.pacer.landed();
                    tick.changed |= self.error.as_ref() != Some(&e);
                    self.error = Some(e);
                }
                Outcome::Done(line, ok, device) => {
                    tick.status.push(line);
                    if ok { &mut tick.stopped } else { &mut tick.refused }.extend(device);
                    tick.rescan |= ok;
                    self.pacer.hurry();
                }
            }
        }
        for job in std::mem::take(&mut self.queued) {
            if !self.send(job) {
                tick.status.push("resources: no API in this window".into());
            }
        }
        if self.pacer.due(now, showing) && self.send(Job::Sample) {
            self.pacer.ask(now);
        }
        if self.worker.is_some() {
            tick.wake = self.pacer.wake_in(now, showing);
        }
        tick
    }
}

/// Whether resource mode is on (whether or not the list shows).
pub fn mode(s: &State) -> bool {
    s.prefs.current.resources.visible
}

/// Whether resource mode is on screen: on, in a visible list, in a visible window.
pub fn showing(s: &State) -> bool {
    s.visible && crate::panes::ViewItem::Resources.on(s)
}

/// Every poll: the mode's samples and quick actions. Returns whether the window should redraw.
pub fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    let show = showing(s);
    let tick = s.resources.tick(t, show);
    let listed: Vec<&str> = s.devices.iter().map(|d| d.udid.as_str()).collect();
    let trimmed = s.resources.retain_listed(&listed);
    if !show {
        s.resources.hover = false;
    }
    let reordered = mode(s) && s.resources.reorder(t);
    let changed = trimmed || reordered || tick.changed || !tick.status.is_empty();
    if let Some(line) = tick.status.into_iter().last() {
        s.status = Some(line);
    }
    // A device that's out in its own window lets go of its connection once its shutdown worked;
    // every view shows it down at once (#1462).
    for udid in &tick.stopped {
        s.popouts.hub.borrow_mut().stop(udid);
        s.stop_finished(udid, true);
    }
    for udid in &tick.refused {
        s.stop_finished(udid, false);
    }
    if tick.rescan {
        s.rescan();
    }
    if let Some(secs) = tick.wake {
        tx.wake_after(Duration::from_secs_f64(secs));
    }
    changed
}

/// ⌘⌥R, the View menu's Resources and the device list's Resources toggle: turns resource mode on
/// (and shows the list, if hidden), or off when it's on screen. It changes nothing else, and
/// nothing else changes it (#561): a scan, a boot or a selection leaves it as it is, and the
/// right panel keeps whatever it shows.
pub fn toggle(s: &mut State, cause: Cause) {
    let on_screen = crate::panes::ViewItem::Resources.on(s);
    crate::panes::set(s, Target::Resources, !on_screen, cause);
    if !on_screen {
        crate::panes::show(s, Side::Sidebar, cause);
    }
}

// ----- view -------------------------------------------------------------------------------------

fn green() -> Color {
    tok::accent(4, true)
}

fn orange() -> Color {
    tok::accent(3, true)
}

fn red() -> Color {
    tok::accent(2, true)
}

/// The color of a level, a thermal state or a verdict, mildest first.
fn severity(word: &str) -> Color {
    match word {
        "normal" | "nominal" | "admit" => green(),
        "warning" | "fair" | "serious" | "hold" => orange(),
        _ => red(),
    }
}

/// `n` bytes as the mode shows them.
pub fn bytes(n: u64) -> String {
    const GB: f64 = (1u64 << 30) as f64;
    const MB: f64 = (1u64 << 20) as f64;
    let n = n as f64;
    if n >= 100.0 * GB {
        format!("{:.0} GB", n / GB)
    } else if n >= GB {
        format!("{:.1} GB", n / GB)
    } else {
        format!("{:.0} MB", n / MB)
    }
}

fn rate(per_s: Option<f64>) -> String {
    match per_s {
        Some(v) if v >= 1024.0 * 1024.0 => format!("{:.1} MB/s", v / (1024.0 * 1024.0)),
        Some(v) if v >= 1024.0 => format!("{:.0} KB/s", v / 1024.0),
        Some(_) => "<1 KB/s".into(),
        None => "–".into(),
    }
}

fn pct(v: Option<f64>) -> String {
    v.map_or_else(|| "–".into(), |v| format!("{v:.0}%"))
}

/// A horizontal bar `frac` full.
fn bar(frac: f64, color: Color, t: Theme) -> El {
    let frac = if frac.is_finite() { frac.clamp(0.0, 1.0) as f32 } else { 0.0 };
    row().h(6.0).radius(3.0).fill(t.control_off).child(el().h(6.0).radius(3.0).fill(color).grow(frac)).child(el().h(6.0).grow(1.0 - frac))
}

/// A gauge line: its label, its meter and its value, each in a fixed slot so a new value never
/// moves the others.
fn gauge(key: &str, label: &str, frac: Option<f64>, color: Color, value: String, t: Theme) -> El {
    let meter = match frac {
        Some(f) => bar(f, color, t).grow(1.0),
        None => el().grow(1.0),
    };
    row()
        .key(format!("gauge-{key}"))
        .w_full()
        .h(20.0)
        .gap(6.0)
        .center_y()
        .child(text(label.to_string()).font(type_::LABEL).color(t.text_secondary).w(50.0))
        .child(meter)
        .child(text(value).key(format!("gauge-{key}-value")).font(type_::MONO_CAPTION).color(t.text).w(76.0).truncate())
}

/// A colored dot and a word.
fn chip(key: &str, word: &str, t: Theme) -> El {
    row()
        .key(key.to_string())
        .gap(5.0)
        .center_y()
        .child(el().size(8.0, 8.0).radius(4.0).fill(severity(word)))
        .child(text(word.to_string()).font(type_::LABEL).color(t.text))
}

fn host_gauges(h: &Host, t: Theme) -> El {
    let cores = h.cpus.max(1) as f64;
    let mut c = col().key("host-gauges").w_full().gap(1.0);
    c = c.child(
        gauge("cpu", "CPU", h.cpu_pct.map(|p| p / (cores * 100.0)), tok::accent(0, true), pct(h.cpu_pct.map(|p| p / cores)), t)
            .help(format!("Busy CPU over the last second, across {} cores", h.cpus)),
    );
    let per_core = h.load_one.map(|l| l / cores);
    let load_color = match per_core {
        Some(p) if p >= 1.0 => red(),
        Some(p) if p >= 0.7 => orange(),
        _ => green(),
    };
    let load = h.load_one.map_or_else(|| "–".into(), |l| format!("{l:.2}"));
    let load_help =
        per_core.map_or_else(|| "Load average over a minute".into(), |p| format!("Load average over a minute: {p:.2} per core"));
    c = c.child(gauge("load", "Load", per_core, load_color, load, t).help(load_help));
    let level = h.memory_level.as_deref().unwrap_or("normal");
    let memory = h.memory_free_pct.map_or_else(|| "–".into(), |f| format!("{f:.0}% free"));
    let memory_help = format!("Memory pressure: {}", h.memory_level.as_deref().unwrap_or("unknown"));
    c = c.child(gauge("memory", "Memory", h.memory_free_pct.map(|f| 1.0 - f / 100.0), severity(level), memory, t).help(memory_help));
    let swap = if h.swap_total == 0 { "none".into() } else { bytes(h.swap_used) };
    let swap_frac = (h.swap_total > 0).then(|| h.swap_used as f64 / h.swap_total as f64);
    let swap_help =
        if h.swap_total == 0 { "No swap".into() } else { format!("{} of {} swap used", bytes(h.swap_used), bytes(h.swap_total)) };
    c = c.child(gauge("swap", "Swap", swap_frac, tok::accent(1, true), swap, t).help(swap_help));
    let disk_frac = match (h.disk_free, h.disk_total) {
        (Some(f), Some(total)) if total > 0 => Some(1.0 - f as f64 / total as f64),
        _ => None,
    };
    let disk_color = match disk_frac {
        Some(f) if f >= 0.95 => red(),
        Some(f) if f >= 0.85 => orange(),
        _ => tok::accent(5, true),
    };
    let disk = h.disk_free.map_or_else(|| "–".into(), |f| format!("{} free", bytes(f)));
    c = c.child(gauge("disk", "Disk", disk_frac, disk_color, disk, t));
    let state = |key: &str, label: &str, word: Option<&str>| {
        let value = match word {
            Some(w) => chip(&format!("{key}-value"), w, t),
            None => text("–").font(type_::MONO_CAPTION).color(t.text_secondary),
        };
        row()
            .key(key.to_string())
            .gap(6.0)
            .center_y()
            .child(text(label.to_string()).font(type_::LABEL).color(t.text_secondary))
            .child(value)
    };
    c.child(row().w_full().h(20.0).gap(12.0).center_y().child(state("gauge-thermal", "Thermal", h.thermal.as_deref())).child(state(
        "gauge-admission",
        "Admission",
        h.verdict.as_deref(),
    )))
}

/// Space between a row's sparkline slots.
const CELL_GAP: f32 = 6.0;

/// The inset of the slots' line (and of the column headings) from the list's edges.
const CELL_INSET: f32 = 8.0;

/// A sparkline slot's height.
const CELL_H: f32 = 14.0;

/// A sparkline slot's width: a quarter of the list's width (as the left pane is now) less the
/// gaps, so the four fill the line at any width and line up with the headings.
fn cell_w(s: &State) -> f32 {
    let inner = crate::panes::shown_width(s, crate::panes::Side::Sidebar) - 24.0 - 2.0 * CELL_INSET;
    ((inner - 3.0 * CELL_GAP) / 4.0).floor().max(16.0)
}

/// A sparkline of `spark`, `w` by `h`, scaled to its own range: from 0 or from its lowest value,
/// across at least `span`, the newest value at the right edge and a minute across.
fn sparkline(key: String, spark: Option<&Spark>, (w, h): (f32, f32), (span, from_zero): (f32, bool), color: Color, t: Theme) -> El {
    let base = el().key(key.clone()).size(w, h).radius(radius::SM).fill(t.hover);
    let Some(spark) = spark.filter(|s| s.len() > 0) else { return base };
    let lo = if from_zero { 0.0 } else { spark.values().fold(f32::INFINITY, f32::min) };
    let hi = spark.values().fold(lo + span, f32::max);
    let n = spark.len();
    let x0 = (HISTORY - n) as f32;
    let y = |v: f32| 1.0 + (h - 2.0) * (1.0 - ((v - lo) / (hi - lo)).clamp(0.0, 1.0));
    let mut points: Vec<[f32; 2]> = spark.values().enumerate().map(|(i, v)| [(x0 + i as f32) * w / (HISTORY - 1) as f32, y(v)]).collect();
    if points.len() == 1 {
        let [_, py] = points[0];
        points.insert(0, [w - 4.0, py]);
    }
    canvas(Shape::new().view_box(w, h).stroke(points, 1.25, color)).key(key).size(w, h).radius(radius::SM).fill(t.hover)
}

/// The sample row for the device `udid` lists, if it is running and sampled.
pub fn sample<'a>(s: &'a State, udid: &str) -> Option<&'a Row> {
    s.resources.reading.as_ref()?.rows.iter().find(|r| r.id.eq_ignore_ascii_case(udid))
}

/// The device's sparklines, if it is sampled.
pub fn history<'a>(s: &'a State, udid: &str) -> Option<&'a History> {
    s.resources.history.get(&sample(s, udid)?.id)
}

/// The key of `metric`'s slot for `udid`: `resource-spark-cpu:pixel_9`.
pub fn spark_key(metric: Metric, udid: &str) -> String {
    crate::view::row_key(&format!("resource-spark-{}", metric.id()), udid)
}

/// What a slot's tooltip says: the metric, its latest value and the minute's mean, or why
/// there's no line.
fn spark_help(m: Metric, spark: Option<&Spark>) -> String {
    match spark.and_then(|s| Some((s.last()?, s.mean()?))) {
        Some((now, mean)) => format!("{}: {} now, {} over the last minute", m.label(), m.say(now), m.say(mean)),
        None if m == Metric::Network => "Network: not sampled per device yet (#666)".into(),
        None if m == Metric::Energy => "Energy: not reported for this device on this host".into(),
        None => format!("{}: no sample yet", m.label()),
    }
}

/// A running device's line under its name in resource mode: its four sparklines (CPU, memory,
/// network, energy) in fixed slots under the [`host_summary`]'s headings, no numbers. `None`
/// outside the mode and for a device that isn't running, whose row stays one line.
pub fn row_cells(s: &State, d: &sim_core::device::DeviceInfo, t: Theme) -> Option<El> {
    if !mode(s) || (!crate::list::up(s, d) && sample(s, &d.udid).is_none()) {
        return None;
    }
    Some(cells(s, &d.udid, t))
}

/// The four sparklines of the device `udid`, in their slots.
fn cells(s: &State, udid: &str, t: Theme) -> El {
    let history = history(s, udid);
    let w = cell_w(s);
    let mut line = row()
        .key(crate::view::row_key("resource-cells", udid))
        .w_full()
        .h(CELL_H + 4.0)
        .pl(CELL_INSET)
        .pr(CELL_INSET)
        .gap(CELL_GAP)
        .center_y();
    for m in Metric::ALL {
        let spark = history.map(|h| h.of(m));
        line = line.child(
            sparkline(spark_key(m, udid), spark, (w, CELL_H), m.scale(), m.color(), t)
                .role("img")
                .label(m.label())
                .help(spark_help(m, spark)),
        );
    }
    line
}

/// A small icon button for a row's line.
fn row_button(key: String, glyph: &'static rune::Icon, label: &str, t: Theme, on: impl Fn(&mut State) + 'static) -> El {
    row()
        .key(key)
        .role("button")
        .label(label.to_owned())
        .help(label.to_owned())
        .size(20.0, 20.0)
        .center()
        .radius(radius::SM)
        .hover(t.hover)
        .on_press(on)
        .child(rune::icon(glyph, 12.0).color(t.text_secondary))
}

/// A running device's quick actions in resource mode, on its name's line: Stop the stream while
/// one runs, and Shut down.
pub fn row_actions(s: &State, d: &sim_core::device::DeviceInfo, t: Theme) -> Vec<El> {
    let Some(r) = sample(s, &d.udid).filter(|_| mode(s)) else { return Vec::new() };
    let name = crate::list::display_name(d);
    let mut out = Vec::new();
    if let Some(stream) = r.stream.clone() {
        let name = name.clone();
        out.push(row_button(
            crate::view::row_key("resource-stream", &d.udid),
            &icons::RECORD,
            "Stop the stream",
            t,
            move |s: &mut State| s.resources.queued.push(Job::StopStream { stream: stream.clone(), name: name.clone() }),
        ));
    }
    let (udid, platform) = (d.udid.clone(), r.platform.clone());
    out.push(row_button(crate::view::row_key("resource-shutdown", &d.udid), &icons::POWER, "Shut down", t, move |s: &mut State| {
        crate::palette::confirm(s, &crate::tools::shut_down_row(&udid, &platform, &name))
    }));
    out
}

/// A row's Shut down. The device the window shows shuts down as the toolbar's button does, so its
/// screen and connection close with it; any other goes through the API. One out in its own window
/// lets go of its connection when the API says it shut down (see `poll`), so no frame of it
/// outlives the shutdown; if the call fails it keeps the connection and the error shows.
pub fn shut_down(s: &mut State, udid: &str, platform: &str, name: &str) {
    if !s.popouts.is_open(udid) && s.selected.as_deref() == Some(udid) && s.showing_screen() {
        s.actions.push(Action::Shutdown);
    } else {
        s.resources.queued.push(Job::Shutdown { device: udid.to_owned(), platform: platform.to_owned(), name: name.to_owned() });
        s.stop_started(udid);
    }
}

/// The running devices the list doesn't show (stock emulators, other device sets): a heading, then
/// each one's name, latest CPU and memory and its four sparklines, as a listed row has.
fn other_running(s: &State, rows: &[Row], t: Theme) -> Vec<El> {
    let others: Vec<&Row> = rows.iter().filter(|row| !s.devices.iter().any(|d| d.udid.eq_ignore_ascii_case(&row.id))).collect();
    if others.is_empty() {
        return Vec::new();
    }
    let mut out = vec![text("OTHER RUNNING").key("resources-unlisted").font(type_::SECTION).color(t.text_secondary).pt(4.0)];
    let mut others = others;
    others.sort_by(|a, b| b.cpu_pct.unwrap_or(0.0).total_cmp(&a.cpu_pct.unwrap_or(0.0)).then_with(|| a.id.cmp(&b.id)));
    let open = s.resources.others_open;
    let hidden = if open { 0 } else { others.len().saturating_sub(OTHERS_SHOWN) };
    let mut list = col().key("resources-others").w_full();
    for row_ in others.into_iter().take(if open { usize::MAX } else { OTHERS_SHOWN }) {
        let name = crate::list::resource_name(s, &row_.id, &row_.name, &row_.platform);
        let h = history(s, &row_.id);
        let now = |m: Metric| h.and_then(|h| h.of(m).last()).map(|v| m.say(v));
        let values = [now(Metric::Cpu), now(Metric::Memory)].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        list = list.child(
            col()
                .key(crate::view::row_key("resource-other", &row_.id))
                .w_full()
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .pl(CELL_INSET)
                        .pr(CELL_INSET)
                        .child(text(name).font(type_::BODY).color(t.text).grow(1.0).min_w(0.0).truncate())
                        .child(
                            text(values)
                                .key(crate::view::row_key("resource-other-values", &row_.id))
                                .font(type_::LABEL)
                                .color(t.text_secondary),
                        ),
                )
                .child(cells(s, &row_.id, t)),
        );
    }
    // Open, a long list scrolls in a box of its own: the device list under it keeps its room.
    out.push(if open { list.scroll(rune::ScrollSpec { stick_bottom: false }).max_h(OTHERS_OPEN_H) } else { list });
    if open || hidden > 0 {
        let (label, key) =
            if open { ("Show fewer".to_owned(), "resources-others-fewer") } else { (format!("{hidden} more"), "resources-others-more") };
        out.push(
            row()
                .key(key)
                .role("button")
                .label(label.clone())
                .h(20.0)
                .px(CELL_INSET)
                .center_y()
                .radius(radius::SM)
                .hover(t.hover)
                .on_press(|s: &mut State| s.resources.others_open = !s.resources.others_open)
                .child(text(label).font(type_::LABEL).color(t.text_secondary)),
        );
    }
    out
}

/// How many of the other running devices the summary lists until they're expanded: the busiest.
const OTHERS_SHOWN: usize = 3;

/// The tallest the expanded list of other running devices gets before it scrolls.
const OTHERS_OPEN_H: f32 = 160.0;

/// Resource mode's head of the list, under the search field: its title and the admission
/// verdict, the host gauges, what's running that the list doesn't show, and the headings of the
/// rows' sparkline slots. `None` while the mode is off.
pub fn host_summary(s: &State, t: Theme) -> Option<El> {
    if !mode(s) {
        return None;
    }
    let mut title = row().w_full().gap(8.0).center_y().child(text("RESOURCES").font(type_::SECTION).color(t.text_secondary).grow(1.0));
    if let Some(v) = s.resources.reading.as_ref().and_then(|r| r.host.verdict.as_deref()) {
        title = title.child(chip("resources-verdict", v, t));
    }
    let mut c = col().key("resources-host").w_full().gap(4.0).child(title);
    match &s.resources.reading {
        None => {
            let line = s.resources.error.clone().unwrap_or_else(|| "Sampling…".into());
            c = c.child(text(line).key("resources-empty").font(type_::LABEL).color(t.text_secondary).wrap());
        }
        Some(r) => {
            c = c.child(host_gauges(&r.host, t));
            c = c.children(other_running(s, &r.rows, t));
            if let Some(why) = &r.unavailable {
                c = c.child(
                    text(format!("Per-device usage: {why}")).key("resources-no-devices").font(type_::LABEL).color(t.text_secondary).wrap(),
                );
            }
            if let Some(e) = &s.resources.error {
                c = c.child(text(e.clone()).font(type_::LABEL).color(t.text_secondary).wrap());
            }
        }
    }
    let w = cell_w(s);
    let mut columns = row().key("resource-columns").w_full().pl(CELL_INSET).pr(CELL_INSET).gap(CELL_GAP).center_y();
    for m in Metric::ALL {
        columns = columns.child(
            text(m.heading())
                .key(format!("resource-column-{}", m.id()))
                .help(m.label())
                .font(type_::LABEL)
                .color(t.text_secondary)
                .w(w)
                .truncate(),
        );
    }
    Some(c.child(columns).pb(2.0))
}

// ----- scenes -----------------------------------------------------------------------------------

/// A minute of made-up samples: a wave around `mid`, `swing` either way.
fn wave(mid: f32, swing: f32, phase: f32) -> Spark {
    let mut s = Spark::default();
    for i in 0..HISTORY {
        let x = i as f32 / 6.0 + phase;
        s.push((mid + swing * (x.sin() * 0.7 + (x * 2.3).cos() * 0.3)).max(0.0).round());
    }
    s
}

/// Fixed data for the headless `resources` scene: a busy host, two devices from the demo list
/// (one streaming) and one stock emulator the window doesn't list.
pub fn demo_reading() -> Reading {
    const GB: u64 = 1 << 30;
    Reading {
        host: Host {
            cpus: 10,
            cpu_pct: Some(382.0),
            load_one: Some(4.21),
            memory_level: Some("warning".into()),
            memory_free_pct: Some(22.0),
            swap_used: 3 * GB / 2,
            swap_total: 4 * GB,
            disk_free: Some(182 * GB),
            disk_total: Some(994 * GB),
            thermal: Some("fair".into()),
            verdict: Some("hold".into()),
        },
        rows: vec![
            Row {
                id: "A1".into(),
                name: "iPhone 17".into(),
                platform: "ios".into(),
                cpu_pct: Some(31.7),
                memory: 1434 << 20,
                read_per_s: Some(0.0),
                write_per_s: Some(48.0 * 1024.0),
                energy_w: Some(1.4),
                net_per_s: None,
                stream: Some("stream-1".into()),
            },
            Row {
                id: "pixel_9".into(),
                name: "pixel_9".into(),
                platform: "android".into(),
                cpu_pct: Some(61.2),
                memory: 2150 << 20,
                read_per_s: Some(1.5 * 1024.0 * 1024.0),
                write_per_s: Some(0.0),
                energy_w: None,
                net_per_s: None,
                stream: None,
            },
            Row {
                id: "qemu-system-aar pid 4182".into(),
                name: "qemu-system-aar pid 4182".into(),
                platform: "android".into(),
                cpu_pct: Some(12.4),
                memory: 3010 << 20,
                read_per_s: Some(0.0),
                write_per_s: Some(0.0),
                energy_w: None,
                net_per_s: None,
                stream: None,
            },
        ],
        unavailable: None,
    }
}

/// The headless `resources` scene: the demo in resource mode, showing made-up samples.
pub fn scene(s: &mut State) {
    crate::demo(s);
    s.prefs.current.resources.visible = true;
    let r = demo_reading();
    for (i, row) in r.rows.iter().enumerate() {
        let cpu = row.cpu_pct.unwrap_or(0.0) as f32;
        let mem = (row.memory >> 20) as f32;
        let phase = i as f32 * 1.7;
        let energy = row.energy_w.map_or_else(Spark::default, |w| wave(w as f32 * 10.0, w as f32 * 4.0, phase));
        // Tenths of a watt in the wave, watts in the line.
        let mut watts = Spark::default();
        for v in energy.values() {
            watts.push(v / 10.0);
        }
        s.resources.history.insert(
            row.id.clone(),
            History { cpu: wave(cpu, cpu * 0.35, phase), memory: wave(mem, mem * 0.04, phase), network: Spark::default(), energy: watts },
        );
    }
    s.resources.reading = Some(r);
}

/// The same, the list sorted by memory.
pub fn memory_scene(s: &mut State) {
    scene(s);
    crate::list::set_sort(s, "memory");
}

/// Resource mode's headless scenes (#701).
pub static SCENES: &[crate::Scene] = &[("resources", scene), ("resources-memory", memory_scene)];

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    fn row(id: &str, cpu: Option<f64>, memory_mib: u64) -> Row {
        Row { id: id.into(), name: id.into(), platform: "ios".into(), cpu_pct: cpu, memory: memory_mib << 20, ..Row::default() }
    }

    #[test]
    fn history_keeps_four_series_and_leaves_unreported_ones_empty() {
        let mut r = Resources::with_call(counting_call);
        let mut reading = Reading { rows: vec![row("a", Some(12.0), 900), row("b", Some(3.0), 100)], ..Reading::default() };
        reading.rows[0].energy_w = Some(2.5);
        reading.rows[0].net_per_s = Some(4096.0);
        r.apply(0.0, reading.clone());
        reading.rows[0].cpu_pct = Some(20.0);
        r.apply(1.0, reading);
        let a = &r.history["a"];
        assert_eq!(a.cpu.values().collect::<Vec<_>>(), [12.0, 20.0]);
        assert_eq!(a.memory.last(), Some(900.0));
        assert_eq!(a.network.last(), Some(4.0), "KiB per second");
        assert_eq!(a.energy.values().collect::<Vec<_>>(), [2.5, 2.5]);
        assert_eq!(a.cpu.mean(), Some(16.0));
        let b = &r.history["b"];
        assert_eq!((b.network.len(), b.energy.len()), (0, 0), "nothing reported: no line, not a flat zero");
        for m in Metric::ALL {
            assert!(a.of(m).len() > 0, "{m:?}");
        }
        assert_eq!(Spark::default().mean(), None);
        assert_eq!(Spark::default().last(), None);
    }

    #[test]
    fn tooltips_say_the_value_or_why_there_is_none() {
        let mut cpu = Spark::default();
        cpu.push(10.0);
        cpu.push(20.0);
        assert_eq!(spark_help(Metric::Cpu, Some(&cpu)), "CPU: 20.0% of a core now, 15.0% of a core over the last minute");
        assert!(spark_help(Metric::Network, Some(&Spark::default())).contains("not sampled per device yet"));
        assert!(spark_help(Metric::Energy, None).contains("not reported"));
        assert_eq!(spark_help(Metric::Memory, None), "Memory: no sample yet");
    }

    #[test]
    fn the_sparkline_ring_keeps_the_last_minute() {
        let mut s = Spark::default();
        assert_eq!(s.len(), 0);
        assert!(s.push(1.0));
        assert_eq!(s.values().collect::<Vec<_>>(), [1.0]);
        for i in 2..=70 {
            assert!(s.push(i as f32));
        }
        assert_eq!(s.len(), HISTORY);
        let v: Vec<f32> = s.values().collect();
        assert_eq!(v.first(), Some(&11.0), "the oldest ten went");
        assert_eq!(v.last(), Some(&70.0));
        assert!(v.windows(2).all(|w| w[1] == w[0] + 1.0), "oldest first, in order");
        // A full ring of one value doesn't change when that value comes again.
        let mut flat = Spark::default();
        for _ in 0..HISTORY {
            assert!(flat.push(5.0));
        }
        assert!(!flat.push(5.0), "the same line: no redraw");
        assert!(flat.push(6.0));
    }

    #[test]
    fn readings_come_from_the_api_answers() {
        let host = json!({
            "snapshot": {"cpus": 8, "load": {"one": 2.004, "five": 1.0, "fifteen": 1.0},
                "memory": {"level": "warning", "free_percent": 21.6, "total_bytes": 17_179_869_184u64,
                    "swap_used_bytes": 1_073_741_824u64, "swap_total_bytes": 2_147_483_648u64},
                "disk": {"free_bytes": 107_374_182_400u64, "total_bytes": 536_870_912_000u64}},
            "thermal_state": "nominal",
            "verdict": {"verdict": "hold"}
        });
        let usage = json!({
            "available": true,
            "host": {"cpus": 8, "cpu_pct": {"1s": 240.4, "1m": 200.0}},
            "devices": [
                {"id": "PIXEL", "name": "Pixel 9", "platform": "android", "kind": "emu", "cpu_pct": {"1s": 90.04, "1m": 80.0},
                 "resident_bytes": 2_000_000_000u64, "footprint_bytes": 0, "disk_read_bytes_per_s": {"1s": 2048.0}, "disk_write_bytes_per_s": {"1s": null}},
                {"id": "U1", "platform": "ios", "kind": "simulator", "cpu_pct": {"1s": null}, "resident_bytes": 5, "footprint_bytes": 1_048_576u64}
            ]
        });
        let streams = json!([
            {"stream_id": "stream-2", "device": "pixel", "state": "running"},
            {"stream_id": "stream-1", "device": "U1", "state": "ended"}
        ]);
        let r = reading(&host, &usage, &streams);
        assert_eq!(r.host.cpus, 8);
        assert_eq!(r.host.cpu_pct, Some(240.0));
        assert_eq!(r.host.load_one, Some(2.0));
        assert_eq!(r.host.memory_level.as_deref(), Some("warning"));
        assert_eq!((r.host.swap_used, r.host.swap_total), (1 << 30, 2 << 30));
        assert_eq!(r.host.thermal.as_deref(), Some("nominal"));
        assert_eq!(r.host.verdict.as_deref(), Some("hold"));
        assert_eq!(r.rows.len(), 2);
        assert_eq!((r.rows[0].name.as_str(), r.rows[0].cpu_pct), ("Pixel 9", Some(90.0)));
        assert_eq!(r.rows[0].memory, mib(2_000_000_000), "resident when there's no footprint");
        assert_eq!(r.rows[0].stream.as_deref(), Some("stream-2"), "an AVD's stream, matched without case");
        assert_eq!((r.rows[1].name.as_str(), r.rows[1].cpu_pct, r.rows[1].memory), ("U1", None, 1 << 20));
        assert_eq!(r.rows[1].stream, None, "an ended stream has nothing to stop");
        assert_eq!(r.unavailable, None);
        let none = reading(&host, &json!({"available": false, "reason": "not on this host", "devices": []}), &Value::Null);
        assert_eq!(none.unavailable.as_deref(), Some("not on this host"));
    }

    #[test]
    fn the_pacer_asks_once_a_second_and_never_while_hidden() {
        let mut p = Pacer::default();
        assert!(!p.due(0.0, false), "hidden: nothing");
        assert_eq!(p.wake_in(0.0, false), None, "hidden: no wake");
        assert!(p.due(0.0, true));
        p.ask(0.0);
        assert!(!p.due(5.0, true), "one at a time");
        assert_eq!(p.wake_in(0.2, true), None, "the worker wakes the window when it lands");
        p.landed();
        assert!(!p.due(0.5, true));
        assert_eq!(p.wake_in(0.25, true), Some(0.75));
        assert!(p.due(1.0, true));
        assert!(!p.due(1.0, false));
        p.hurry();
        assert!(p.due(0.1, true), "after a quick action, at once");
    }

    static SAMPLES: AtomicUsize = AtomicUsize::new(0);

    /// A stand-in API: counts `host` calls and answers with an empty host.
    fn counting_call(_: &mut Session, method: &str, _: &Value) -> Result<Value, String> {
        if method == "host" {
            SAMPLES.fetch_add(1, Ordering::SeqCst);
        }
        Ok(json!({"devices": []}))
    }

    /// Ticks at `now` until the sample in flight (if any) has landed.
    fn settle(r: &mut Resources, now: f64, showing: bool) -> Tick {
        let start = Instant::now();
        let mut tick = r.tick(now, showing);
        while r.pacer.in_flight() {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the sample landed");
            std::thread::sleep(std::time::Duration::from_millis(1));
            let t = r.tick(now, showing);
            tick.changed |= t.changed;
            tick.status.extend(t.status);
            tick.rescan |= t.rescan;
            tick.wake = t.wake;
        }
        tick
    }

    #[test]
    fn sampling_stops_while_hidden() {
        let mut r = Resources::with_call(counting_call);
        // No waker (headless): never a thread, never a sample, never a wake.
        assert_eq!(r.tick(0.0, true), Tick::default());
        assert!(r.worker.is_none());
        r.connect(Arc::new(|| {}));
        // Hidden from the start: the thread doesn't even start.
        for i in 0..20 {
            assert_eq!(settle(&mut r, f64::from(i) * 0.25, false).wake, None);
        }
        assert!(r.worker.is_none(), "a panel never shown starts no thread");
        assert_eq!(SAMPLES.load(Ordering::SeqCst), 0);
        // Shown for ten seconds of a fake clock, polled four times a second: one sample a second.
        let mut t = 10.0;
        while t < 20.0 {
            settle(&mut r, t, true);
            t += 0.25;
        }
        let shown = SAMPLES.load(Ordering::SeqCst);
        assert_eq!(shown, 10, "once a second");
        assert!(r.reading.is_some());
        // Hidden for ten seconds: no sample and no wake, however often it's polled.
        while t < 30.0 {
            assert_eq!(settle(&mut r, t, false).wake, None);
            t += 0.25;
        }
        assert_eq!(SAMPLES.load(Ordering::SeqCst), shown, "nothing sampled while hidden");
        // Shown again: a sample at once, and the sparklines start afresh after the gap.
        settle(&mut r, t, true);
        assert_eq!(SAMPLES.load(Ordering::SeqCst), shown + 1);
        assert_eq!(settle(&mut r, t + 0.25, true).wake, Some(0.75));
    }

    static CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());

    /// A stand-in API that records quick actions and fails one device's shutdown.
    fn recording_call(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        if matches!(method, "shutdown" | "stream_stop") {
            CALLS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), p.clone()));
        }
        if method == "shutdown" && p["device"] == "stuck" {
            return Err("device busy".into());
        }
        Ok(json!({}))
    }

    #[test]
    fn quick_actions_reach_the_api() {
        let mut r = Resources::with_call(recording_call);
        r.connect(Arc::new(|| {}));
        r.queued.push(Job::Shutdown { device: "pixel_9".into(), platform: "android".into(), name: "Pixel 9".into() });
        r.queued.push(Job::StopStream { stream: "stream-1".into(), name: "iPhone 17".into() });
        r.queued.push(Job::Shutdown { device: "stuck".into(), platform: "ios".into(), name: "Stuck".into() });
        // Hidden: the actions still go, no sample does.
        let start = Instant::now();
        let mut status = Vec::new();
        let mut rescan = false;
        while status.len() < 3 {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "every action answered");
            let t = r.tick(0.0, false);
            status.extend(t.status);
            rescan |= t.rescan;
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(status, ["Pixel 9: shut down", "iPhone 17: stream stopped", "shut down Stuck: device busy"]);
        assert!(rescan, "a device stopped: the list is scanned again");
        let calls = CALLS.lock().expect("calls").clone();
        assert_eq!(
            calls,
            [
                ("shutdown".to_owned(), json!({"device": "pixel_9", "platform": "android"})),
                ("stream_stop".to_owned(), json!({"stream_id": "stream-1"})),
                ("shutdown".to_owned(), json!({"device": "stuck", "platform": "ios"})),
            ]
        );
        assert!(r.pacer.due(0.0, true), "the gauges follow at once");
        // Without a line to the API the actions say so.
        let mut offline = Resources::with_call(recording_call);
        offline.queued.push(Job::Sample);
        assert_eq!(offline.tick(0.0, true).status, ["resources: no API in this window"]);
    }

    /// A scoped window's panel lists (and so can stop or shut down) only devices the window lists,
    /// not every running device on the host (#554); an unscoped one lists them all.
    #[test]
    fn a_scoped_panel_shows_only_listed_devices() {
        let mut r = Resources::with_call(counting_call);
        r.apply(0.0, demo_reading());
        let ids =
            |r: &Resources| r.reading.as_ref().map(|x| x.rows.iter().map(|row| row.id.clone()).collect::<Vec<_>>()).unwrap_or_default();
        assert!(!r.retain_listed(&["A1"]), "unscoped: every row stays");
        assert_eq!(ids(&r), ["A1", "pixel_9", "qemu-system-aar pid 4182"]);
        r.scoped = true;
        assert!(r.retain_listed(&["pixel_9"]));
        assert_eq!(ids(&r), ["pixel_9"]);
        assert!(!r.retain_listed(&["pixel_9"]), "nothing more to drop");
    }

    #[test]
    fn a_sample_that_changes_nothing_draws_nothing() {
        let mut r = Resources::with_call(counting_call);
        let reading = demo_reading();
        assert!(r.apply(0.0, reading.clone()));
        for i in 1..HISTORY {
            assert!(r.apply(i as f64, reading.clone()), "the sparklines still fill");
        }
        assert!(!r.apply(HISTORY as f64, reading.clone()), "full and flat: the same frame");
        let mut busier = reading.clone();
        busier.rows[0].cpu_pct = Some(80.0);
        assert!(r.apply(HISTORY as f64 + 1.0, busier));
        // A device that stopped loses its sparkline; a gap starts them afresh.
        let mut fewer = reading.clone();
        fewer.rows.truncate(1);
        assert!(r.apply(HISTORY as f64 + 2.0, fewer));
        assert_eq!(r.history.len(), 1);
        assert!(r.apply(HISTORY as f64 + 60.0, reading));
        assert!(r.history.values().all(|h| h.cpu.len() == 1), "after the gap, one point each");
    }

    #[test]
    fn prefs_persist_in_the_settings() {
        let s = crate::settings::parse(r#"{"version": 1, "resources": {"visible": true}}"#).expect("parses");
        assert_eq!(s.resources, Prefs { visible: true });
        let old = crate::settings::parse(r#"{"version": 1, "resources": {"visible": true, "sort": "memory"}}"#).expect("parses");
        assert_eq!(old.resources, Prefs { visible: true }, "the old panel's sort is ignored");
        assert_eq!(crate::settings::parse("{}").expect("parses").resources, Prefs::default(), "an older file: off");
        let mut settings = crate::settings::Settings::default();
        settings.resources.visible = true;
        let text = serde_json::to_string(&settings).expect("json");
        assert!(crate::settings::parse(&text).expect("round trip").resources.visible);
    }

    mod window {
        use super::super::*;
        use rune::{Env, Key, KeyEvent, Mods, Runtime};

        fn runtime(scene: fn(&mut State)) -> Runtime<State> {
            let mut s = crate::init();
            scene(&mut s);
            let mut rt = Runtime::new(s, crate::view::view, (1240.0, 870.0), Env::new(true, 2.0));
            rt.on_key = Some(crate::on_key);
            rt.frame(0.0);
            rt
        }

        fn press(rt: &mut Runtime<State>, key: &str) {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
        }

        /// The rows' keys, top to bottom.
        fn order(rt: &Runtime<State>) -> Vec<String> {
            let mut rows: Vec<(f32, String)> =
                rt.elements().into_iter().filter_map(|e| Some((e.target[1], e.key?.strip_prefix("device-row:")?.to_owned()))).collect();
            rows.sort_by(|a, b| a.0.total_cmp(&b.0));
            rows.into_iter().map(|(_, k)| k).collect()
        }

        fn rect(rt: &Runtime<State>, key: &str) -> [f32; 4] {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.target)
                .unwrap_or_else(|| panic!("{key} is laid out"))
        }

        #[test]
        fn resource_mode_is_the_left_pane_with_four_sparklines_per_running_row() {
            let rt = runtime(scene);
            let list = rect(&rt, "sidebar");
            for key in [
                "resources-host",
                "gauge-cpu",
                "gauge-load",
                "gauge-memory",
                "gauge-swap",
                "gauge-disk",
                "gauge-thermal",
                "gauge-admission",
                "resources-verdict",
            ] {
                let r = rect(&rt, key);
                assert!(r[0] >= list[0] && r[0] + r[2] <= list[0] + list[2] + 0.5, "{key} is in the left pane");
            }
            assert!(rt.find("resources-panel").is_none() && rt.find("pane-host").is_some(), "the right panel keeps its panes (#701)");
            assert!(rt.find("resources-unlisted").is_some(), "the stock emulator the list doesn't show is counted");
            for udid in ["A1", "pixel_9"] {
                let mut slots = Vec::new();
                for m in Metric::ALL {
                    let r = rect(&rt, &spark_key(m, udid));
                    slots.push(r);
                    let heading = rect(&rt, &format!("resource-column-{}", m.id()));
                    assert!((heading[0] - r[0]).abs() < 0.5 && (heading[2] - r[2]).abs() < 0.5, "{m:?} lines up with its heading");
                }
                assert!(slots.windows(2).all(|w| w[0][1] == w[1][1] && w[0][0] < w[1][0]), "one line, in order");
                let row = rect(&rt, &format!("device-row:{udid}"));
                assert!(slots.iter().all(|r| r[1] >= row[1] && r[1] + r[3] <= row[1] + row[3] + 0.5), "in its row");
            }
            assert!(rt.find("resource-shutdown:pixel_9").is_some());
            assert!(rt.find("resource-stream:A1").is_some() && rt.find("resource-stream:pixel_9").is_none(), "no stream, no stop");
            // A shut-down device's row stays one line.
            let off = rt.state.devices.iter().find(|d| !crate::list::up(&rt.state, d)).map(|d| d.udid.clone()).expect("a shut-down device");
            assert!(rt.find(&spark_key(Metric::Cpu, &off)).is_none());
            assert!(rt.find(&format!("resource-shutdown:{off}")).is_none());
        }

        #[test]
        fn new_samples_change_no_text_and_move_no_slot() {
            let mut rt = runtime(scene);
            let texts = |rt: &Runtime<State>, udid: &str| {
                let row = rect(rt, &format!("device-row:{udid}"));
                let mut v: Vec<(String, [f32; 4])> = rt
                    .elements()
                    .into_iter()
                    .filter(|e| e.target[1] >= row[1] && e.target[1] < row[1] + row[3])
                    .filter(|e| e.key.as_deref().is_some_and(|k| k.contains(udid)))
                    .map(|e| (e.key.clone().unwrap_or_default(), e.target))
                    .collect();
                v.sort_by(|a, b| a.0.cmp(&b.0));
                v
            };
            let before = texts(&rt, "pixel_9");
            let mut r = demo_reading();
            r.rows[1].cpu_pct = Some(5.0);
            r.rows[1].memory = 4000 << 20;
            rt.update(|s, _| {
                s.resources.apply(1.0, r);
            });
            rt.frame(1.0 / 60.0);
            assert_eq!(texts(&rt, "pixel_9"), before, "the same elements in the same places");
        }

        #[test]
        fn resource_sorts_join_the_menu_and_rank_by_the_minute() {
            let mut rt = runtime(scene);
            let ids = |rt: &Runtime<State>| crate::list::keys(&rt.state).into_iter().map(|k| k.id).collect::<Vec<_>>();
            assert_eq!(ids(&rt), ["recent", "name", "os", "platform", "cpu", "memory", "energy"]);
            assert_eq!(crate::list::sort(&rt.state).id, "recent", "most recently focused stays the default");
            rt.update(|s, _| crate::list::set_sort(s, "cpu"));
            rt.frame(1.0 / 60.0);
            let order_cpu = order(&rt);
            let pos = |o: &[String], id: &str| o.iter().position(|k| k == id).expect("listed");
            assert!(pos(&order_cpu, "pixel_9") < pos(&order_cpu, "A1"), "busier first: {order_cpu:?}");
            rt.update(|s, _| crate::list::set_sort(s, "energy"));
            rt.frame(1.0 / 60.0);
            let order_energy = order(&rt);
            assert!(pos(&order_energy, "A1") < pos(&order_energy, "pixel_9"), "a device with no energy line goes after: {order_energy:?}");
            // Off: the resource keys go from the menu and the list sorts as the default, until the mode is back.
            rt.update(|s, _| s.prefs.current.resources.visible = false);
            rt.frame(1.0 / 60.0);
            assert_eq!(ids(&rt), ["recent", "name", "os", "platform"]);
            assert_eq!(crate::list::sort(&rt.state).id, "recent");
            assert!(rt.find("resources-host").is_none() && rt.find(&spark_key(Metric::Cpu, "A1")).is_none());
            rt.update(|s, _| s.prefs.current.resources.visible = true);
            assert_eq!(crate::list::sort(&rt.state).id, "energy", "the choice is kept");
        }

        #[test]
        fn clicking_a_row_shows_its_device_and_row_buttons_act() {
            let mut rt = runtime(scene);
            press(&mut rt, &spark_key(Metric::Memory, "pixel_9"));
            assert_eq!(rt.state.actions, [Action::Select("pixel_9".into())], "the row's own click: the device in the canvas");
            rt.state.actions.clear();
            press(&mut rt, "resource-shutdown:pixel_9");
            assert!(rt.find("tool-confirm-sheet").is_some(), "asked first");
            assert!(rt.state.resources.queued.is_empty() && rt.state.actions.is_empty(), "nothing runs before the answer");
            press(&mut rt, "tool-confirm-cancel");
            assert!(rt.find("tool-confirm-sheet").is_none() && rt.state.actions.is_empty(), "Cancel runs nothing");
            press(&mut rt, "resource-shutdown:pixel_9");
            press(&mut rt, "tool-confirm-yes");
            let name = crate::list::display_name(rt.state.devices.iter().find(|d| d.udid == "pixel_9").expect("listed"));
            assert_eq!(rt.state.actions, [Action::ShutdownRow("pixel_9".into(), "android".into(), name)]);
            let Some(Action::ShutdownRow(udid, platform, name)) = rt.state.actions.pop() else { unreachable!() };
            shut_down(&mut rt.state, &udid, &platform, &name);
            assert_eq!(
                rt.state.resources.queued,
                [Job::Shutdown {
                    device: "pixel_9".into(),
                    platform: "android".into(),
                    name: crate::list::display_name(rt.state.devices.iter().find(|d| d.udid == "pixel_9").expect("listed"))
                }],
                "a device not on screen goes through the API"
            );
            press(&mut rt, "resource-stream:A1");
            assert!(matches!(rt.state.resources.queued.last(), Some(Job::StopStream { stream, .. }) if stream == "stream-1"));
        }

        /// A sample whose CPU for `a` and `b` is as given, the rest of the demo's rows as they are.
        fn swapped(a: f64, b: f64) -> Reading {
            let mut r = demo_reading();
            r.rows[0].cpu_pct = Some(a);
            r.rows[1].cpu_pct = Some(b);
            r
        }

        /// Feeds `r` as many samples (one per second from `from`) as a minute's history holds.
        fn feed(rt: &mut Runtime<State>, from: f64, r: &Reading) {
            for i in 0..HISTORY {
                rt.state.resources.apply(from + i as f64, r.clone());
            }
        }

        #[test]
        fn the_resource_order_holds_between_rankings_and_under_the_pointer() {
            let mut rt = runtime(scene);
            rt.update(|s, _| crate::list::set_sort(s, "cpu"));
            rt.update(|s, _| {
                s.resources.reorder(0.0);
            });
            // The list's virtual rows build their overscan over the frames after the first.
            for _ in 0..10 {
                rt.frame(1.0 / 60.0);
            }
            let before = order(&rt);
            let pos = |o: &[String], id: &str| o.iter().position(|k| k == id).expect("listed");
            assert!(pos(&before, "pixel_9") < pos(&before, "A1"), "pixel_9 is the busier: {before:?}");
            // A minute of A1 busier than pixel_9, sampled a second apart: not yet time to rank again.
            feed(&mut rt, 1.0, &swapped(90.0, 10.0));
            rt.update(|s, _| {
                s.resources.reorder(2.0);
            });
            rt.frame(1.0 / 60.0);
            assert_eq!(order(&rt), before, "rows stay where they are between rankings");
            // The pointer on the list holds it past the interval.
            rt.update(|s, _| s.resources.hover = true);
            rt.update(|s, _| {
                s.resources.reorder(60.0);
            });
            rt.frame(1.0 / 60.0);
            assert_eq!(order(&rt), before, "rows don't move under the pointer");
            // Off the list and past the interval: it ranks again.
            rt.update(|s, _| s.resources.hover = false);
            rt.update(|s, _| {
                s.resources.reorder(61.0);
            });
            rt.frame(1.0 / 60.0);
            let after = order(&rt);
            assert!(pos(&after, "A1") < pos(&after, "pixel_9"), "now A1 is the busier: {after:?}");
        }

        #[test]
        fn many_other_running_devices_are_capped_and_leave_the_list_its_room() {
            let mut rt = runtime(scene);
            let mut r = demo_reading();
            for i in 0..12 {
                let mut row = r.rows[2].clone();
                row.id = format!("stock-{i:02}");
                row.name = row.id.clone();
                row.cpu_pct = Some(f64::from(i));
                r.rows.push(row);
            }
            rt.update(|s, _| {
                s.resources.apply(1.0, r.clone());
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            let list_h = |rt: &Runtime<State>| rect(rt, "device-list")[3];
            let shown = |rt: &Runtime<State>| {
                rt.elements().iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("resource-other:"))).count()
            };
            assert_eq!(shown(&rt), 3, "the busiest three");
            assert!(rt.find(&crate::view::row_key("resource-other", "stock-11")).is_some(), "busiest first");
            assert!(rt.find("resources-others-more").is_some());
            let capped = list_h(&rt);
            assert!(capped > 150.0, "the device list keeps its room: {capped}");
            rt.update(|s, _| s.resources.others_open = true);
            rt.frame(1.0 / 60.0);
            assert!(shown(&rt) >= 3 && rt.find("resources-others-fewer").is_some(), "expanded");
            let open = rect(&rt, "resources-others");
            assert!(open[3] <= OTHERS_OPEN_H + 0.5, "expanded, it scrolls in its own box: {open:?}");
            assert!(list_h(&rt) > 100.0, "still room for the device list: {}", list_h(&rt));
            rt.update(|s, _| s.resources.others_open = false);
            rt.frame(1.0 / 60.0);
            assert!(rt.find("resources-others-more").is_some() && rt.find("resources-others-fewer").is_none(), "collapsed again");
        }

        #[test]
        fn close_means_tie_and_a_new_device_ranks_at_once() {
            let mut rs = Resources::with_call(sim_api::call_method);
            rs.apply(1.0, swapped(31.0, 32.0));
            rs.reorder(1.0);
            let a = rs.mean("A1", Metric::Cpu);
            assert_eq!(a, rs.mean("pixel_9", Metric::Cpu), "within a step they rank alike");
            rs.apply(2.0, swapped(31.0, 32.0));
            rs.history.insert("late".into(), History::default());
            assert!(rs.mean("late", Metric::Cpu).is_none());
            rs.reorder(2.0);
            assert!(rs.means.contains_key("late"), "a device not yet ranked doesn't wait the interval");
        }

        #[test]
        fn leaving_the_window_lets_the_order_move() {
            let mut rt = runtime(scene);
            let (x, y) = rt.find("device-list").expect("the list");
            rt.pointer_move(x + 4.0, y + 4.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.resources.hover);
            rt.pointer_leave();
            rt.frame(1.0 / 60.0);
            assert!(!rt.state.resources.hover);
        }

        #[test]
        fn the_pointer_over_the_list_holds_the_order() {
            let mut rt = runtime(scene);
            assert!(!rt.state.resources.hover);
            let (x, y) = rt.find("device-list").expect("the list");
            rt.pointer_move(x + 4.0, y + 4.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.resources.hover, "the pointer is over the list");
            rt.pointer_move(1200.0, 860.0);
            rt.frame(1.0 / 60.0);
            assert!(!rt.state.resources.hover, "and off it");
        }

        #[test]
        fn running_devices_the_list_does_not_show_keep_their_lines_and_values() {
            let mut rt = runtime(scene);
            feed(&mut rt, 1.0, &demo_reading());
            rt.frame(1.0 / 60.0);
            let id = "qemu-system-aar pid 4182";
            assert!(rt.find("resources-unlisted").is_some(), "the group has a heading");
            let key = crate::view::row_key("resource-other", id);
            assert!(rt.find(&key).is_some(), "its block");
            for m in Metric::ALL {
                assert!(rt.find(&spark_key(m, id)).is_some(), "{m:?}'s line");
            }
            let values = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(&crate::view::row_key("resource-other-values", id)));
            let text = values.and_then(|e| e.text).expect("its values");
            assert!(text.contains("12.4%") && text.contains("GB"), "latest CPU and memory: {text}");
        }

        #[test]
        fn the_toggle_and_shortcut_turn_resource_mode_on_and_off() {
            let mut rt = runtime(crate::demo);
            assert!(rt.find("pane-host").is_some() && rt.find("resources-host").is_none());
            press(&mut rt, "resources-toggle");
            assert!(crate::panes::ViewItem::Resources.on(&rt.state));
            assert!(rt.find("resources-host").is_some() && rt.find("resources-empty").is_some(), "no sample yet");
            assert!(rt.find("pane-host").is_some(), "the right panel is unchanged");
            let cmd_alt_r = KeyEvent { key: Key::Command('r'), mods: Mods { cmd: true, alt: true, ..Mods::default() } };
            rt.key(cmd_alt_r.clone());
            rt.frame(1.0 / 60.0);
            assert!(!crate::panes::ViewItem::Resources.on(&rt.state));
            assert!(rt.find("resources-host").is_none());
            // With the list hidden, ⌘⌥R brings it back in resource mode.
            rt.state.prefs.current.sidebar.visible = false;
            rt.key(cmd_alt_r);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.prefs.current.sidebar.visible && rt.find("resources-host").is_some());
            let mut s = crate::init();
            s.prefs.current.resources.visible = true;
            assert!(showing(&s));
            s.prefs.current.sidebar.visible = false;
            assert!(!showing(&s), "a hidden list samples nothing");
            s.prefs.current.sidebar.visible = true;
            s.prefs.current.inspector.visible = false;
            assert!(showing(&s), "the right panel has nothing to do with it");
            s.visible = false;
            assert!(!showing(&s), "a hidden window samples nothing");
        }
    }
}
