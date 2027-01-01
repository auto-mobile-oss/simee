//! The always-on ring (#1049; design: docs/design/record-playback.md section 4 and "Ownership"):
//! `record_ring` arms, resizes, reads and disarms a device's ring; `record_save` writes what it
//! holds as a new recording (`origin.kind: "ring_save"`).
//!
//! A ring is a recorder with the disk swapped for memory: a subscription to the device's shared
//! encoder ([`sim_encode::hub`]) at the recorder's defaults, cut into segments by the take's own
//! [`Cutter`], kept in a [`sim_recording::recording::ring::Ring`] with the events and flows fed to the
//! device. It has no lease and no id, runs in the device's recorder owner (a long-lived process:
//! a one-shot caller is refused rather than become an owner that exits and drops it), and is
//! gone when that process exits. Nothing arms one implicitly.
//!
//! A save clones the ring's segments (`Arc`s) and lines under its lock, mux the open segment
//! apart, and writes them without the lock while capture goes on. The saved recording's origin is
//! the oldest segment's start: the index and the tracks are written on that clock, while the
//! segments' own `tfdt` stay on the ring's, and `video.tfdt_base_ns` says how far apart they are.
//!
//! With `logs` the ring reads the device's log sources through the take's tap ([`super::logs`]):
//! their lines go in the ring's logs track each with its source's name at the end, which a save
//! strips as it writes each source's `logs/<source>.jsonl`. How the device is held is kept beside the
//! ring ([`super::device_state`]), so the state in force at a clip's start is still there.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::clock::{ClockMap, GuestClock, MonotonicPair, Snapshot};
use sim_core::device::DeviceState;
use sim_core::platform::Platform;
use sim_encode::hub::{RecvError, Sharing, SubscriberConfig, Subscription, Want};
use sim_encode::stream::AccessUnit;
use sim_recording::fmp4;
use sim_recording::recording::events::Event;
use sim_recording::recording::ring::{self, DEFAULT_BUDGET, MAX_SECONDS, MIN_BUDGET, MIN_SECONDS, Ring, Track};
use sim_recording::recording::track::{DiskSink, TrackSink};
use sim_recording::recording::{
    Clock as RecordingClock, Device, EventsTrack, LogTrack, NetworkTrack, Origin, OriginKind, PerfTrack, SEGMENT_NS, State, Transcode,
    Video, VideoState,
};

use super::device_state::{RingStates, Saved};
use super::logs::{self, LogSource, Tap};
use super::segments::{Cutter, name_pictures, write_saved};
use super::{
    BITRATE_FLOOR, CANCEL_POLL, CLOCK_SOURCE, MAX_LABEL, Newest, Options, Recorders, SCREEN_WAIT, Screen, TAKE_QUEUE, encoder_config, take,
};
use crate::params::{opt_bool, str_param};
use crate::stream::{Lookup, hub_opener, opt_int};
use crate::transcode::Preset;

/// How long the worker waits for a unit before looking at its stop flag and its clock.
const POLL: Duration = Duration::from_millis(50);

/// Why a one-shot caller can't arm a ring.
pub(super) const NEEDS_LONG_LIVED: &str = "a ring needs a long-lived process: run `simee serve` (the ring lives in memory in the device's recorder owner, and this call's process exits when it returns)";

/// What a ring is armed with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Settings {
    pub seconds: u64,
    pub bytes: u64,
    pub logs: bool,
}

/// What a ring has taken, for `record_ring`'s answer.
#[derive(Default)]
struct Progress {
    width: u32,
    height: u32,
    units: u64,
    keyframes: u64,
    dropped: u64,
    markers: u64,
    saves: u64,
    error: Option<String>,
    ended: bool,
}

/// The ring and the open segment, under one lock: a save takes both at one instant.
struct Held {
    ring: Ring,
    cutter: Option<Cutter>,
}

/// One device's ring.
pub(super) struct DeviceRing {
    pub device: String,
    name: String,
    platform: Platform,
    /// The ring's clock: nanoseconds from when it was armed.
    origin_mono_ns: u64,
    origin_unix_ns: u64,
    mono: fn() -> u64,
    fps: u32,
    max_size: Option<u32>,
    /// Whether its encoder feeds anyone else (a stream or a take joined it), or has (#1814).
    shared_encoder: Sharing,
    settings: Mutex<Settings>,
    held: Mutex<Held>,
    progress: Mutex<Progress>,
    stop: AtomicBool,
    worker: Mutex<Option<JoinHandle<()>>>,
    /// The log tap's sources while `logs` is on.
    logs: Mutex<Vec<Tap>>,
    /// Every log source the ring has read (`source`, `clock`), so a save names the files of lines
    /// it still holds from a source since stopped.
    log_sources: Mutex<Vec<(String, String)>>,
    /// What the ring says of its logs: a source that couldn't start, the warnings lines raised.
    log_notes: Mutex<Vec<String>>,
    /// What maps an Android guest's monotonic stamps: the adb pair read when logs started (#1043).
    guest: Mutex<GuestClock>,
    /// Set under `logs`'s lock when the worker has ended and stopped the sources: a source started
    /// after that (an arm or resize racing the worker's end) is stopped at once, never kept.
    logs_closed: AtomicBool,
    /// The device's screen as the ring began, `None` where it couldn't be read (#6420).
    screen: Mutex<Option<Screen>>,
    /// How the device is held (#6295), while the ring's worker runs.
    pub(super) device_state: Mutex<Option<RingStates>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn window(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

impl DeviceRing {
    fn now_ns(&self) -> u64 {
        (self.mono)().saturating_sub(self.origin_mono_ns)
    }

    pub fn settings(&self) -> Settings {
        *lock(&self.settings)
    }

    /// Bytes held now.
    pub fn resident(&self) -> u64 {
        lock(&self.held).ring.bytes()
    }

    fn resize(&self, settings: Settings) {
        *lock(&self.settings) = settings;
        lock(&self.held).ring.resize(window(settings.seconds), settings.bytes);
    }

    /// Starts reading `sources` into the ring (or says why there are none), their guest-stamped
    /// lines mapped through `pair` (read first; an error is a note, and such lines are then
    /// placed on arrival).
    fn start_logs(&self, pair: Result<Option<MonotonicPair>, String>, sources: Result<Vec<LogSource>, String>) {
        match pair {
            Ok(Some(pair)) => lock(&self.guest).monotonic_pair = Some(pair),
            Ok(None) => {}
            Err(e) => self.log_note(format!("error: guest clock: {e}")),
        }
        let sources = match sources {
            Ok(sources) => sources,
            Err(e) => return self.log_note(format!("error: logs: {e}")),
        };
        for source in sources {
            let (name, clock) = (source.name.clone(), source.clock.clone());
            match Tap::start(source, self.mono) {
                Ok(tap) => {
                    // Checked under the lock the worker's end closes them under: no tap outlives it.
                    let late = {
                        let mut logs = lock(&self.logs);
                        if self.logs_closed.load(Ordering::SeqCst) {
                            Some(tap)
                        } else {
                            logs.push(tap);
                            None
                        }
                    };
                    if let Some(mut tap) = late {
                        tap.stop(logs::STOP_WAIT);
                        continue;
                    }
                    let mut known = lock(&self.log_sources);
                    if !known.iter().any(|(n, _)| *n == name) {
                        known.push((name, clock));
                    }
                }
                Err(e) => self.log_note(format!("error: logs: {e}")),
            }
        }
    }

    fn start_device_state(&self, states: Option<RingStates>) {
        let refused = {
            let mut slot = lock(&self.device_state);
            // The worker sets this before it looks here: a reader that came after its end isn't kept.
            if self.logs_closed.load(Ordering::SeqCst) { states } else { std::mem::replace(&mut *slot, states) }
        };
        // Ends its source, so not under the lock.
        drop(refused);
    }

    fn log_note(&self, note: String) {
        let mut notes = lock(&self.log_notes);
        if !notes.contains(&note) {
            notes.push(note);
        }
    }

    /// Moves the lines the sources printed since the last drain into the ring.
    fn drain_logs(&self) {
        let taps = lock(&self.logs);
        if taps.is_empty() {
            return;
        }
        let wall = ClockMap::new(Snapshot { mono_ns: self.origin_mono_ns, unix_ns: self.origin_unix_ns });
        let guest = *lock(&self.guest);
        let mut held = lock(&self.held);
        for tap in taps.iter() {
            let mut sink = Tagged { ring: &mut held.ring, suffix: source_suffix(&tap.name) };
            for w in tap.drain(&mut sink, self.origin_mono_ns, &wall, &guest).warnings {
                self.log_note(w);
            }
        }
    }

    /// The worker's end: stops the log sources and closes the ring to new ones.
    fn close_logs(&self) {
        let taps: Vec<Tap> = {
            let mut logs = lock(&self.logs);
            self.logs_closed.store(true, Ordering::SeqCst);
            logs.drain(..).collect()
        };
        for mut tap in taps {
            tap.stop(logs::STOP_WAIT);
        }
    }

    /// Stops the log sources; the lines they left stay in the ring until they age out.
    fn stop_logs(&self) {
        let taps: Vec<Tap> = lock(&self.logs).drain(..).collect();
        for mut tap in taps {
            tap.stop(logs::STOP_WAIT);
        }
    }

    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn join(&self) {
        let handle = lock(&self.worker).take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }

    /// Adds a marker to the ring's events at its clock's now; that time.
    pub fn mark(&self, label: &str, src: &str) -> Result<u64, String> {
        let t = self.now_ns();
        let event = Event {
            t: i64::try_from(t).unwrap_or(i64::MAX),
            d_ns: None,
            track: "marker".into(),
            kind: "marker".into(),
            src: src.into(),
            args: json!({"label": label}),
            ok: None,
        };
        let line = sim_recording::recording::events::encode(&event).map_err(|e| e.to_string())?;
        lock(&self.held).ring.append(Track::Events, event.t, &line);
        lock(&self.progress).markers += 1;
        Ok(t)
    }

    /// Keeps a line fed to the device (`events` or `network`) at the ring's time for `mono_ns`.
    pub fn feed(&self, track: &str, mono_ns: u64, body: &Value) -> Result<(), String> {
        let at = |ns: u64| i64::try_from(i128::from(ns) - i128::from(self.origin_mono_ns)).unwrap_or(i64::MAX);
        let (track, t, head) = match track {
            "events" => {
                let t = at(mono_ns);
                (Track::Events, t, format!("{{\"t\":{t}"))
            }
            "network" => {
                let mut fields = body.as_object().cloned().ok_or("a flow is a JSON object")?;
                let dur = fields.remove("dur_ns").and_then(|d| d.as_u64()).unwrap_or(0);
                // Whether the proxy decrypted it sets a take's track kind; a ring save says `proxy`.
                fields.remove("inspected");
                let (t, end) = (at(mono_ns), at(mono_ns.saturating_add(dur)));
                if end < 0 {
                    return Ok(());
                }
                let line = take::splice(&format!("{{\"t\":{t},\"end\":{end}"), &Value::Object(fields))?;
                lock(&self.held).ring.append(Track::Network, end, line.as_bytes());
                return Ok(());
            }
            other => return Err(format!("track `{other}` isn't fed to recordings: `events` and `network` are")),
        };
        let line = take::splice(&head, body)?;
        lock(&self.held).ring.append(track, t, line.as_bytes());
        Ok(())
    }

    /// What `record_ring` says of it.
    pub fn status(&self) -> Value {
        let settings = self.settings();
        let (fill, span, segments, evicted, lines) = {
            let held = lock(&self.held);
            let lines: serde_json::Map<String, Value> =
                Track::ALL.iter().map(|t| (t.name().to_owned(), json!(held.ring.lines(*t)))).collect();
            (held.ring.bytes(), held.ring.span(), held.ring.segments(), held.ring.evicted(), lines)
        };
        let p = lock(&self.progress);
        let mut v = json!({
            "armed": !p.ended,
            "device": self.device,
            "name": self.name,
            "platform": self.platform,
            "seconds": settings.seconds,
            "bytes": settings.bytes,
            "logs": settings.logs,
            "fill": fill,
            "held_ns": span.map_or(0, |(t0, t1)| t1 - t0),
            "segments": segments,
            "evicted": evicted,
            "lines": lines,
            "saves": p.saves,
            "markers": p.markers,
            "owner": std::process::id(),
            "video": {
                "width": p.width,
                "height": p.height,
                "fps_max": self.fps,
                "max_size": self.max_size,
                "units": p.units,
                "keyframes": p.keyframes,
                "dropped": p.dropped,
                "shared_encoder": self.shared_encoder.is_shared(),
            },
        });
        let mut notes = lock(&self.log_notes).clone();
        if settings.logs && lock(&self.logs).is_empty() {
            notes.push("logs: no log source runs for this device, so the ring holds no log lines".to_owned());
        }
        if cfg!(target_os = "linux") {
            notes.push(LINUX_NOTE.to_owned());
        }
        if !notes.is_empty() {
            v["note"] = json!(notes.join("; "));
        }
        if let Some(e) = &p.error {
            v["error"] = json!(e);
        }
        v
    }

    /// The worker: takes units into the ring until stopped or the encoder ends.
    fn run(self: Arc<DeviceRing>, sub: Subscription, ready: SyncSender<Result<(), String>>) {
        let mut ready = Some(ready);
        let outcome = self.pump(&sub, &mut ready);
        self.close_logs();
        // Stopped without the lock: a save meanwhile doesn't wait for the source.
        let end = i64::try_from(self.now_ns()).unwrap_or(i64::MAX);
        let stop = lock(&self.device_state).as_mut().map(RingStates::take_stop);
        if let Some(note) = stop.and_then(|mut stop| stop.run()) {
            self.log_note(note);
        }
        if let Some(states) = lock(&self.device_state).as_mut() {
            states.close(end);
        }
        if let Err(e) = &outcome {
            lock(&self.progress).error = Some(e.clone());
        }
        if let Some(ready) = ready.take() {
            let _ = ready.send(Err(outcome.err().unwrap_or_else(|| "the ring ended before the encoder's first frame".into())));
        }
        lock(&self.progress).ended = true;
    }

    fn pump(&self, sub: &Subscription, ready: &mut Option<SyncSender<Result<(), String>>>) -> Result<(), String> {
        let mut timeline: Option<(Duration, u64)> = None;
        let mut last_tick = Instant::now();
        while !self.stop.load(Ordering::SeqCst) {
            match sub.recv_timeout(POLL) {
                Ok(unit) => self.unit(unit, &mut timeline, ready)?,
                Err(RecvError::Timeout) => {}
                Err(RecvError::Ended(why)) => return Err(format!("encoder_ended: {why}")),
            }
            if last_tick.elapsed() >= Duration::from_secs(1) {
                last_tick = Instant::now();
                lock(&self.progress).dropped = sub.dropped();
                self.drain_logs();
                let now = i64::try_from(self.now_ns()).unwrap_or(i64::MAX);
                lock(&self.held).ring.advance(now);
                if let Some(states) = lock(&self.device_state).as_mut() {
                    // The video reaches back up to a segment further than the window.
                    let window = window(self.settings().seconds) + 2 * Duration::from_nanos(SEGMENT_NS);
                    states.tick(now, i64::try_from(window.as_nanos()).unwrap_or(i64::MAX));
                }
            }
        }
        Ok(())
    }

    fn unit(
        &self,
        unit: Arc<AccessUnit>,
        timeline: &mut Option<(Duration, u64)>,
        ready: &mut Option<SyncSender<Result<(), String>>>,
    ) -> Result<(), String> {
        let t_ns = match timeline {
            Some((pts0, t0)) => *t0 + u64::try_from(unit.pts.saturating_sub(*pts0).as_nanos()).unwrap_or(u64::MAX),
            None => {
                if !unit.keyframe {
                    return Ok(());
                }
                let t = self.now_ns().saturating_sub(u64::try_from(unit.encode_time.as_nanos()).unwrap_or(0));
                *timeline = Some((unit.pts, t));
                t
            }
        };
        self.take_unit(unit, t_ns, ready)
    }

    /// Cuts a unit at `t_ns` on the ring's clock into the ring.
    fn take_unit(&self, unit: Arc<AccessUnit>, t_ns: u64, ready: &mut Option<SyncSender<Result<(), String>>>) -> Result<(), String> {
        {
            let mut p = lock(&self.progress);
            p.units += 1;
            p.keyframes += u64::from(unit.keyframe);
        }
        let mut held = lock(&self.held);
        if held.cutter.is_none() {
            let (cutter, (width, height)) = Cutter::new(&unit)?;
            held.cutter = Some(cutter);
            {
                let mut p = lock(&self.progress);
                p.width = width;
                p.height = height;
            }
            if let Some(ready) = ready.take() {
                let _ = ready.send(Ok(()));
            }
        }
        let cuts = match held.cutter.as_mut() {
            Some(cutter) => cutter.push(unit, t_ns)?,
            None => Vec::new(),
        };
        for cut in cuts {
            held.ring.push(cut.into_ring()).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

/// How a marker line says what it is.
const MARKER: &[u8] = b"\"track\":\"marker\"";

/// The measured cost a Linux ring adds, quoted from docs/streaming.md "Encode cost on Linux".
const LINUX_NOTE: &str = "on Linux each ringed device runs its own OpenH264 encode on the CPU: 68 % of a core at the ring's defaults (1280 cap, 30 fps) in docs/streaming.md \"Encode cost on Linux\" (a 4-vCPU Linux VM, 2026-11-27)";

/// `record_ring`'s parameters: `None` reads, `Some(None)` disarms, `Some(Some(_))` arms or resizes.
fn ring_params(p: &Value, current: Option<Settings>) -> Result<Option<Option<Settings>>, String> {
    let Some(seconds) = opt_int(p, "seconds")? else {
        if p.get("bytes").is_some_and(|b| !b.is_null()) || p.get("logs").is_some_and(|b| !b.is_null()) {
            return Err("give `seconds` with `bytes` or `logs`: `record_ring {device, seconds}` arms or resizes".into());
        }
        return Ok(None);
    };
    if seconds == 0 {
        return Ok(Some(None));
    }
    if !(MIN_SECONDS..=MAX_SECONDS).contains(&seconds) {
        return Err(format!("`seconds` is {MIN_SECONDS} to {MAX_SECONDS} (0 disarms the ring), not {seconds}"));
    }
    let bytes = opt_int(p, "bytes")?.or(current.map(|c| c.bytes)).unwrap_or(DEFAULT_BUDGET);
    if bytes < MIN_BUDGET {
        return Err(format!("`bytes` is at least {MIN_BUDGET} (1 MiB); the default is {DEFAULT_BUDGET} (48 MiB)"));
    }
    // Off unless asked: a ring's log sources (an `adb logcat` and a guest-pair `adb shell` per
    // Android device) have a cost no benchmark has measured yet (#1059).
    let logs = opt_bool(p, "logs")?.or(current.map(|c| c.logs)).unwrap_or(false);
    Ok(Some(Some(Settings { seconds, bytes, logs })))
}

/// Whether `record_ring` with `p` would arm a ring (and so needs an owner).
pub(super) fn arms(p: &Value) -> bool {
    matches!(opt_int(p, "seconds"), Ok(Some(n)) if n > 0)
}

fn off(device: &str) -> Value {
    json!({"armed": false, "device": device})
}

impl Recorders {
    pub(super) fn rings(&self) -> MutexGuard<'_, std::collections::HashMap<String, Arc<DeviceRing>>> {
        lock(&self.rings)
    }

    pub(super) fn ring_of(&self, device: &str) -> Option<Arc<DeviceRing>> {
        self.rings().get(device).cloned()
    }

    /// `record_ring` on this process's rings.
    pub(super) fn ring(&self, p: &Value, lookup: &mut Lookup<'_>) -> Result<Value, String> {
        let target = lookup(p, false)?;
        let existing = self.ring_of(&target.udid);
        match ring_params(p, existing.as_ref().map(|r| r.settings()))? {
            None => Ok(existing.map_or_else(|| off(&target.udid), |r| r.status())),
            Some(None) => {
                if let Some(r) = self.rings().remove(&target.udid) {
                    r.request_stop();
                    r.join();
                }
                self.release_if_idle(&target.udid);
                Ok(off(&target.udid))
            }
            Some(Some(settings)) => match existing {
                Some(r) if !lock(&r.progress).ended => {
                    let was = r.settings().logs;
                    r.resize(settings);
                    match (was, settings.logs) {
                        (false, true) => r.start_logs(self.guest_pair_for(&target.udid, target.platform), self.log_sources_for(&target)),
                        (true, false) => r.stop_logs(),
                        _ => {}
                    }
                    Ok(r.status())
                }
                _ => self.arm(target, settings),
            },
        }
    }

    fn arm(&self, target: crate::stream::Target, settings: Settings) -> Result<Value, String> {
        if !self.is_long_lived() {
            return Err(NEEDS_LONG_LIVED.into());
        }
        self.media.available()?;
        if target.state != DeviceState::Booted {
            return Err(format!("{} isn't booted ({:?}): boot it before arming its ring", target.name, target.state));
        }
        if target.platform == Platform::Ios && !cfg!(target_os = "macos") {
            return Err(format!("unsupported: {} is an iOS device, and iOS simulators run only on macOS", target.name));
        }
        // The recorder's defaults: what a take started after it shares.
        let options: Options = super::options(&json!({}))?;
        let subscriber = SubscriberConfig { keyframe_interval: Duration::from_secs(1), bitrate_floor: BITRATE_FLOOR, queue: TAKE_QUEUE };
        let open = hub_opener(self.media.clone(), target.clone(), encoder_config(&options));
        let want = Want { fps: Some(options.fps), max_size: Some(options.max_size) };
        let sub = match self.hubs.subscribe(&target.udid, &want, subscriber, open) {
            Ok(Ok(sub)) => sub,
            Ok(Err(unshared)) => {
                return Err(format!(
                    "{}: the device's encoder is in use at {} fps, {}; the ring records at 30 fps, max_size 1280: stop what uses it",
                    unshared.reason,
                    unshared.fps,
                    unshared.max_size.map_or("full size".to_owned(), |m| format!("max_size {m}")),
                ));
            }
            Err(e) => return Err(e.to_string()),
        };
        let config = sub.config().clone();
        let ring = Arc::new(DeviceRing {
            device: target.udid.clone(),
            name: target.name.clone(),
            platform: target.platform,
            origin_mono_ns: (self.mono)(),
            origin_unix_ns: (self.wall)(),
            mono: self.mono,
            fps: config.fps,
            max_size: config.max_size,
            shared_encoder: sub.sharing(),
            settings: Mutex::new(settings),
            held: Mutex::new(Held { ring: Ring::new(window(settings.seconds), settings.bytes), cutter: None }),
            progress: Mutex::default(),
            stop: AtomicBool::new(false),
            worker: Mutex::default(),
            logs: Mutex::default(),
            log_sources: Mutex::default(),
            log_notes: Mutex::default(),
            guest: Mutex::default(),
            logs_closed: AtomicBool::new(false),
            screen: Mutex::default(),
            device_state: Mutex::default(),
        });
        let screen = self.ask_screen(&target);
        self.rings().insert(target.udid.clone(), ring.clone());
        let (ready_tx, ready_rx) = sync_channel(1);
        let worker = ring.clone();
        match std::thread::Builder::new().name("simee-ring".into()).spawn(move || worker.run(sub, ready_tx)) {
            Ok(handle) => *lock(&ring.worker) = Some(handle),
            Err(e) => {
                self.rings().remove(&target.udid);
                return Err(format!("ring thread: {e}"));
            }
        }
        let deadline = Instant::now() + self.start_timeout;
        let outcome = loop {
            if crate::progress::call_canceled() {
                break Err("canceled: record_ring was canceled".to_owned());
            }
            match ready_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()).min(CANCEL_POLL)) {
                Ok(outcome) => break outcome,
                Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
                Err(_) => break Err(format!("no first IDR from the encoder within {} s", self.start_timeout.as_secs())),
            }
        };
        if let Err(e) = outcome {
            ring.request_stop();
            ring.join();
            self.rings().remove(&target.udid);
            return Err(e);
        }
        *lock(&ring.screen) = screen.recv_timeout(SCREEN_WAIT).ok().flatten();
        self.watch_rotations(&target);
        match self.device_state_ring(&target, ring.origin_mono_ns) {
            Ok(states) => ring.start_device_state(states),
            Err(e) => ring.log_note(e),
        }
        if settings.logs {
            ring.start_logs(self.guest_pair_for(&target.udid, target.platform), self.log_sources_for(&target));
        }
        Ok(ring.status())
    }

    /// `record_save`: the ring's last `seconds` (all of it by default) as a new recording.
    pub(super) fn save(&self, p: &Value, lookup: &mut Lookup<'_>) -> Result<Value, String> {
        let target = lookup(p, false)?;
        let ring = self.ring_of(&target.udid).ok_or_else(|| {
            format!("no ring is armed on {}: `record_ring {{device, seconds}}` arms one (a take is on disk already)", target.name)
        })?;
        let seconds = match opt_int(p, "seconds")? {
            None => None,
            Some(0) => return Err("`seconds` is at least 1 (leave it out for the whole ring)".into()),
            Some(n) => Some(Duration::from_secs(n)),
        };
        let label = str_param(p, "label");
        if let Some(l) = label
            && (l.trim().is_empty() || l.len() > MAX_LABEL)
        {
            return Err(format!("`label` is 1 to {MAX_LABEL} bytes of text"));
        }
        let keep = opt_bool(p, "keep")?.unwrap_or(false);
        self.make_room()?;
        // The lines the sources printed up to now are the clip's.
        ring.drain_logs();
        // Under the lock: the segments' `Arc`s, the lines and a copy of the open segment. No video byte moves.
        let (snapshot, open, size, now) = {
            let held = lock(&ring.held);
            let p = lock(&ring.progress);
            (held.ring.snapshot(seconds), held.cutter.as_ref().map(Cutter::open_run), (p.width, p.height), ring.now_ns())
        };
        let mut segments = snapshot.as_ref().map(|s| s.segments.clone()).unwrap_or_default();
        if let Some(open) = open {
            segments.extend(open.seal()?.into_iter().map(|c| c.into_ring()));
        }
        if segments.is_empty() {
            return Err(format!("the ring on {} holds no video yet: it is cut into segments as the encoder runs", target.name));
        }
        let tracks = snapshot.map(|s| s.tracks).unwrap_or_default();
        let log_sources = lock(&ring.log_sources).clone();
        let log_notes = lock(&ring.log_notes).clone();
        // From the first sample's `tfdt`, as `write_save` places the clip's origin.
        let from = fmp4::tick_floor_ns(segments.first().map_or(0, |s| s.t_ns), fmp4::TIMESCALE);
        let signed = |ns: u64| i64::try_from(ns).unwrap_or(i64::MAX);
        let states = lock(&ring.device_state).as_ref().map(|s| s.saved(signed(from), signed(now)));
        let taken = Taken { segments, tracks, size, now_ns: now, log_sources, log_notes, states };
        let saved = self.write_save(&ring, &taken, label, keep)?;
        lock(&ring.progress).saves += 1;
        Ok(saved)
    }

    fn write_save(&self, ring: &DeviceRing, taken: &Taken, label: Option<&str>, keep: bool) -> Result<Value, String> {
        let Taken { segments, tracks, size: (width, height), now_ns, log_sources, log_notes, states } = taken;
        let (width, height, now_ns) = (*width, *height, *now_ns);
        let t0 = segments.first().map_or(0, |s| s.t_ns);
        // The first sample's `tfdt`, read back: it maps to exactly 0 on the saved clock.
        let base = fmp4::tick_floor_ns(t0, fmp4::TIMESCALE);
        let clock = RecordingClock::start(CLOCK_SOURCE, ring.origin_mono_ns + base, ring.origin_unix_ns + base);
        let device = Device {
            id: ring.device.clone(),
            name: ring.name.clone(),
            platform: Some(ring.platform),
            form_factor: None,
            sub_platform: None,
            runtime: None,
            screen: lock(&ring.screen).clone(),
            displays: states.as_ref().map(|s| s.displays.clone()).unwrap_or_default(),
            ..Default::default()
        };
        let origin = Origin { kind: OriginKind::RingSave, reason: label.map(str::to_owned), ..Default::default() };
        let (recording, live) = self.store.create_with(device, origin, clock, take::hold_live).map_err(|e| format!("recording: {e}"))?;
        let (id, dir) = (recording.manifest.id.clone(), recording.dir.clone());
        let written = (|| -> Result<Value, String> {
            let video = write_saved(&dir, segments, base)?;
            // Rows up to the save, on the ring's clock: an event after the last frame is still the clip's.
            let until = i64::try_from(now_ns).unwrap_or(i64::MAX);
            let origin_ns = i64::try_from(base).unwrap_or(i64::MAX);
            let mut counts = [0u64; 4];
            let mut markers = 0;
            let mut log_tracks = Vec::new();
            for (track, lines) in tracks {
                let file = match track {
                    Track::Events => "events.jsonl",
                    Track::Network => "network/flows.jsonl",
                    Track::Perf => "perf/samples.jsonl",
                    Track::Logs => {
                        log_tracks = write_logs(&dir, lines, log_sources, origin_ns, until)?;
                        continue;
                    }
                };
                let rebased: Vec<(i64, Vec<u8>)> = lines.iter().filter_map(|(_, line)| ring::rebase_line(line, origin_ns, until)).collect();
                if rebased.is_empty() && *track != Track::Events {
                    continue;
                }
                let mut sink = DiskSink::open(&dir.join(file)).map_err(|e| format!("{file}: {e}"))?;
                for (t, line) in &rebased {
                    if *track == Track::Events && line.windows(MARKER.len()).any(|w| w == MARKER) {
                        markers += 1;
                    }
                    sink.append(*t, line);
                }
                sink.flush();
                if let Some(e) = sink.error() {
                    return Err(format!("{file}: {e}"));
                }
                counts[*track as usize] = sink.lines();
            }
            let device_state = states.as_ref().map(|s| s.write(&dir)).transpose()?.flatten();
            let fps = ring.fps;
            let manifest = self
                .store
                .update(&ring.device, &id, |m| {
                    m.keep = keep;
                    m.span.t0_ns = 0;
                    m.span.t1_ns = video.end_ns;
                    m.markers = markers;
                    m.video = Some(Video {
                        state: VideoState::Segments,
                        codec: "h264".into(),
                        file: None,
                        width,
                        height,
                        max_size: width.max(height),
                        max_size_requested: 1280,
                        offset_ns: 0,
                        tfdt_base_ns: base,
                        fps_max: fps,
                        keyframe_interval_ms: 1000,
                        bitrate_min_bps: None,
                        bytes: video.bytes,
                        shared_encoder: ring.shared_encoder.is_shared(),
                        transcode: Some(Transcode { preset: Preset::Size.as_str().into(), ..Transcode::default() }),
                        ..Default::default()
                    });
                    m.tracks.events =
                        Some(EventsTrack { file: "events.jsonl".into(), count: counts[Track::Events as usize], ..Default::default() });
                    if counts[Track::Network as usize] > 0 {
                        m.tracks.network = Some(NetworkTrack {
                            file: "network/flows.jsonl".into(),
                            count: counts[Track::Network as usize],
                            kind: Some("proxy".into()),
                            ..NetworkTrack::default()
                        });
                    }
                    if counts[Track::Perf as usize] > 0 {
                        m.tracks.perf = Some(PerfTrack { file: "perf/samples.jsonl".into(), metrics: Vec::new(), ..Default::default() });
                    }
                    m.tracks.logs = log_tracks;
                    m.tracks.device_state = device_state;
                    name_pictures(&dir, m);
                    for note in
                        log_notes.iter().chain(states.iter().flat_map(|s| &s.warnings)).map(|n| crate::transcode::masked(n, Some(&dir)))
                    {
                        if !m.warnings.contains(&note) {
                            m.warnings.push(note);
                        }
                    }
                    m.state = State::Complete;
                    m.clone()
                })
                .map_err(|e| format!("manifest: {e}"))?;
            Ok(json!({
                "id": id,
                "device": ring.device,
                "dir": dir,
                "origin": manifest.origin,
                "keep": keep,
                "span": manifest.span,
                "segments": segments.len(),
                "bytes": video.bytes,
                "tfdt_base_ns": base,
                "markers": markers,
            }))
        })();
        drop(live);
        match written {
            Ok(v) => {
                if let Ok(limits) = &self.limits {
                    let _ = self.store.prune(limits.quota);
                }
                if self.transcode_worker && self.host.holds_across_calls() {
                    crate::transcode::kick(self.store.root().to_owned());
                }
                crate::files::settle_soon(&self.store, &ring.device, &id);
                Ok(v)
            }
            Err(e) => {
                let _ = self.store.delete(&ring.device, &id);
                Err(e)
            }
        }
    }

    /// `record_stop {device}` (no `id`): the device's newest take (the one `record_mark {device}`
    /// marks); a ring isn't stopped this way.
    pub(super) fn stop_by_device(&self, p: &Value, lookup: &mut Lookup<'_>) -> Result<Value, String> {
        let id = match self.newest_on(p, lookup)? {
            Some(Newest::Native(take)) => take.id.clone(),
            Some(Newest::Stock(take)) => take.id.clone(),
            // Nothing to stop is a stop already done.
            None => {
                let ring = lookup(p, false).ok().and_then(|t| self.ring_of(&t.udid)).is_some();
                return Ok(json!({"already": true, "device": str_param(p, "device"), "ring": ring}));
            }
        };
        let mut by_id = p.clone();
        by_id["id"] = json!(id);
        self.stop_by_id(&by_id, &id)
    }

    /// Tests: a ring on `device` that has taken no unit yet.
    #[cfg(test)]
    pub(super) fn insert_idle_ring(&self, device: &str) {
        let settings = Settings { seconds: 60, bytes: DEFAULT_BUDGET, logs: false };
        let ring = DeviceRing {
            device: device.into(),
            name: device.into(),
            platform: Platform::Android,
            origin_mono_ns: (self.mono)(),
            origin_unix_ns: (self.wall)(),
            mono: self.mono,
            fps: 30,
            max_size: Some(1280),
            shared_encoder: Sharing::default(),
            settings: Mutex::new(settings),
            held: Mutex::new(Held { ring: Ring::new(window(60), DEFAULT_BUDGET), cutter: None }),
            progress: Mutex::default(),
            stop: AtomicBool::new(false),
            worker: Mutex::default(),
            logs: Mutex::default(),
            log_sources: Mutex::default(),
            log_notes: Mutex::default(),
            guest: Mutex::default(),
            logs_closed: AtomicBool::new(false),
            screen: Mutex::default(),
            device_state: Mutex::default(),
        };
        self.rings().insert(device.into(), Arc::new(ring));
    }

    /// Tests: the worker's end, as `run` closes the logs when `pump` returns.
    #[cfg(all(test, unix))]
    pub(super) fn end_ring_logs(&self, device: &str) {
        if let Some(r) = self.ring_of(device) {
            r.close_logs();
        }
    }

    /// Tests: starts `sources` on `device`'s ring, as an arm or resize does.
    #[cfg(all(test, unix))]
    pub(super) fn start_ring_logs(&self, device: &str, sources: Vec<LogSource>) {
        if let Some(r) = self.ring_of(device) {
            r.start_logs(Ok(None), Ok(sources));
        }
    }

    /// Tests: moves the lines `device`'s log sources printed into its ring, as its worker's tick does.
    #[cfg(all(test, unix))]
    pub(super) fn drain_ring_logs(&self, device: &str) {
        if let Some(r) = self.ring_of(device) {
            r.drain_logs();
        }
    }

    /// Tests: how many log sources `device`'s ring reads.
    #[cfg(all(test, unix))]
    pub(super) fn ring_taps(&self, device: &str) -> usize {
        self.ring_of(device).map_or(0, |r| lock(&r.logs).len())
    }

    /// Tests: hands `device`'s ring a unit at `t_ns` on its clock, as its worker would.
    #[cfg(test)]
    pub(super) fn ring_unit(&self, device: &str, unit: AccessUnit, t_ns: u64) -> Result<(), String> {
        self.ring_of(device).ok_or("no ring")?.take_unit(Arc::new(unit), t_ns, &mut None)
    }

    /// Every ring's budget and what it holds, for admission and `farm_status`.
    pub(super) fn ring_usage(&self) -> RingUsage {
        let rings: Vec<Arc<DeviceRing>> = self.rings().values().cloned().collect();
        let mut usage = RingUsage::default();
        for r in rings {
            usage.devices += 1;
            usage.budget += r.settings().bytes;
            usage.resident += r.resident();
        }
        usage
    }

    /// Stops every ring (the process's exit): what they held is gone.
    pub(super) fn stop_rings(&self) {
        let all: Vec<Arc<DeviceRing>> = self.rings().drain().map(|(_, r)| r).collect();
        for r in &all {
            r.request_stop();
        }
        for r in &all {
            r.join();
        }
    }
}

/// What a save took from the ring: its segments (the open one sealed apart), its lines, the
/// picture's size and the ring's clock at that moment, and its log sources and what it said of
/// them.
struct Taken {
    segments: Vec<ring::Segment>,
    tracks: Vec<(Track, ring::Lines)>,
    size: (u32, u32),
    now_ns: u64,
    log_sources: Vec<(String, String)>,
    log_notes: Vec<String>,
    states: Option<Saved>,
}

/// What ends a log line of `source` in the ring: `,"source":"<name>"}` in place of its `}`.
fn source_suffix(source: &str) -> Vec<u8> {
    format!(",\"source\":{}}}", Value::from(source)).into_bytes()
}

/// A tap's sink into the ring's logs track, each line tagged with its source.
struct Tagged<'a> {
    ring: &'a mut Ring,
    suffix: Vec<u8>,
}

impl TrackSink for Tagged<'_> {
    fn append(&mut self, t_ns: i64, line: &[u8]) {
        let Some(body) = line.strip_suffix(b"}") else { return };
        let mut tagged = Vec::with_capacity(body.len() + self.suffix.len());
        tagged.extend_from_slice(body);
        tagged.extend_from_slice(&self.suffix);
        self.ring.append(Track::Logs, t_ns, &tagged);
    }

    fn flush(&mut self) {}

    fn mark(&mut self, _: i64) {}
}

/// Writes the ring's log lines up to `until` as each source's `logs/<source>.jsonl`, rebased by
/// `origin_ns` and untagged; the manifest's entries for them.
fn write_logs(
    dir: &std::path::Path,
    lines: &ring::Lines,
    sources: &[(String, String)],
    origin_ns: i64,
    until: i64,
) -> Result<Vec<LogTrack>, String> {
    let mut out = Vec::new();
    for (name, clock) in sources {
        let suffix = source_suffix(name);
        let rows: Vec<(i64, Vec<u8>)> = lines
            .iter()
            .filter_map(|(_, line)| ring::rebase_line(line, origin_ns, until))
            .filter_map(|(t, line)| {
                let body = line.strip_suffix(suffix.as_slice())?;
                let mut row = body.to_vec();
                row.push(b'}');
                Some((t, row))
            })
            .collect();
        if rows.is_empty() {
            continue;
        }
        let file = logs::file(name);
        let mut sink = DiskSink::open(&dir.join(&file)).map_err(|e| format!("{file}: {e}"))?;
        for (t, row) in &rows {
            sink.append(*t, row);
        }
        sink.flush();
        if let Some(e) = sink.error() {
            return Err(format!("{file}: {e}"));
        }
        out.push(LogTrack { source: name.clone(), file, count: sink.lines(), clock: clock.clone(), ..Default::default() });
    }
    Ok(out)
}

/// The rings of this process together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RingUsage {
    pub devices: u64,
    pub budget: u64,
    pub resident: u64,
}

impl RingUsage {
    /// What admission reserves for them: each ring's budget less what it holds already (which
    /// the host's free memory has counted).
    pub fn reserved(&self) -> u64 {
        self.budget.saturating_sub(self.resident)
    }
}
