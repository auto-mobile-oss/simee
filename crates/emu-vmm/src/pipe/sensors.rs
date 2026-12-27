//! `qemud:sensors`: the goldfish sensors HAL's host side.
//!
//! The HAL sends `list-sensors` (we answer with a bitmask of sensor handles), then
//! `set:<name>:<0|1>` and `set-delay:<ms>`; we stream `<name>:<values>` events for enabled
//! sensors followed by `sync:<µs>`. Values live in [`Sensors`], which the console's
//! `sensor set|get` changes (shake, rotation, hinge angle, proximity, ...).
//!
//! [`Feed`] picks how events go out: [`Feed::Stock`] (the default) sends every enabled sensor
//! every `set-delay` tick, as the stock emulator does; [`Feed::OnChange`] (`emu
//! -sensors-on-change`, #204) sends a sensor once when it is enabled and then only when its value
//! changes, never more often than `set-delay`, so an idle device's feed costs no wakeups.
//!
//! On-change needs API 31 or newer ([`ON_CHANGE_MIN_API`]). From API 31 the guest's multihal
//! sensors HAL keeps each continuous sensor's last host value and replays it at the framework's
//! sampling rate, so the accelerometer, gyroscope and magnetometer still stream; the HAL already
//! drops repeated values of on-change sensors, so the feed is close to invisible to the guest.
//! API 29's `sensors.ranchu` and API 30's multihal pass on only what the host sends: there,
//! continuous sensors would deliver one event on enable and one per change, so emu keeps the
//! stock feed below API 31. (Only on API 29 does stock's feed show on-change sensors repeated
//! values; API 30's HAL drops them too.)
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use super::qemud::{frame, take_frames};
use super::{HostMsg, PipeCtx, PipeHandler, PipeService};

/// Protocol names in handle order (handle = index), as the HAL's sensor list defines them.
pub use sim_core::goldfish::SENSORS as NAMES;

/// How the sensor stream sends events to the guest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Feed {
    /// Every enabled sensor, every `set-delay` tick, changed or not (stock's
    /// `_hwSensorClient_tick`). On-change sensors in the guest see repeats.
    #[default]
    Stock,
    /// A sensor once when enabled, then only when its value changes, at most once per
    /// `set-delay`. Opt-in (#204), and only for images at [`ON_CHANGE_MIN_API`] or newer,
    /// whose HAL replays continuous sensors from the last value.
    OnChange,
}

/// The first API level whose sensors HAL replays continuous sensors at the sampling rate
/// (multihal's batch thread), which [`Feed::OnChange`] relies on.
pub const ON_CHANGE_MIN_API: u32 = 31;

impl Feed {
    /// The feed for an image of `api` (`None`: unknown, taken as new) when on-change was
    /// `asked` for: on-change from API 31, else stock with the reason why.
    pub fn for_image(asked: bool, api: Option<u32>) -> (Feed, Option<String>) {
        match api {
            _ if !asked => (Feed::Stock, None),
            Some(api) if api < ON_CHANGE_MIN_API => (
                Feed::Stock,
                Some(format!(
                    "emu: -sensors-on-change needs API {ON_CHANGE_MIN_API}+ (this image is API {api}, whose sensors HAL doesn't replay continuous sensors); using stock's every-tick sensor feed"
                )),
            ),
            _ => (Feed::OnChange, None),
        }
    }
}

/// The one sensor here that reports a gesture, not a state.
const WRIST_TILT: &str = "wrist-tilt";

/// Shared, live sensor values.
pub struct Sensors {
    values: Mutex<HashMap<String, Vec<f32>>>,
    /// How many wrist tilts there were, and the last one's value ([`Sensors::sent`]).
    tilt: Mutex<(u32, f32)>,
    /// Bitmask of sensor handles the device has (`sim_core::goldfish::sensor_mask`).
    pub mask: u32,
    /// How open streams send events.
    pub feed: Feed,
    /// On-change streams to wake when a value changes.
    watchers: Mutex<Vec<Weak<Stream>>>,
}

impl Sensors {
    /// A phone's sensors with stock's defaults: motion, magnetic, orientation and environment
    /// (handles 0–10 and 17).
    pub fn phone() -> Sensors {
        Sensors::new(0x7ff | (1 << 17))
    }

    /// The sensors in `mask`, at rest. Every sensor has a value, so the console can set any.
    pub fn new(mask: u32) -> Sensors {
        let rest = |name: &str| sim_core::goldfish::sensor_default(name).unwrap_or_default().iter().map(|v| *v as f32).collect();
        let v: HashMap<String, Vec<f32>> = sim_core::goldfish::SENSORS.iter().map(|n| ((*n).to_owned(), rest(n))).collect();
        Sensors { values: Mutex::new(v), tilt: Mutex::default(), mask, feed: Feed::Stock, watchers: Mutex::default() }
    }

    /// The same sensors, fed to the guest as `feed` says.
    pub fn with_feed(mut self, feed: Feed) -> Sensors {
        self.feed = feed;
        self
    }

    fn watch(&self, stream: &Arc<Stream>) {
        let mut w = self.watchers.lock().unwrap_or_else(|e| e.into_inner());
        w.retain(|s| s.strong_count() > 0);
        w.push(Arc::downgrade(stream));
    }

    /// Whether the device advertises sensor `name` (console or protocol spelling).
    pub fn advertised(&self, name: &str) -> bool {
        sim_core::goldfish::sensor_handle(Self::protocol_name(name)).is_some_and(|h| self.mask & (1 << h) != 0)
    }

    /// Console names (stock spelling) → protocol names.
    pub fn protocol_name(console: &str) -> &str {
        match console {
            "magnetic-field" => "magnetic",
            "magnetic-field-uncalibrated" => "magnetic-uncalibrated",
            other => other,
        }
    }

    pub fn set(&self, name: &str, values: Vec<f32>) -> bool {
        let name = Self::protocol_name(name);
        let first = values.first().copied();
        let changed = {
            let mut v = self.values.lock().unwrap_or_else(|e| e.into_inner());
            match v.get_mut(name) {
                Some(slot) if slot.len() == values.len() => std::mem::replace(slot, values) != *slot,
                _ => return false,
            }
        };
        // A gesture has no state: the same value again is another tilt, and 0 is none.
        let tilt = first.filter(|v| name == WRIST_TILT && *v != 0.0);
        if let Some(value) = tilt {
            let mut last = self.tilt.lock().unwrap_or_else(|e| e.into_inner());
            *last = (last.0 + 1, value);
        }
        // Outside the values lock: a stream takes its own lock, then reads values.
        if changed || tilt.is_some() {
            let watchers: Vec<Arc<Stream>> =
                self.watchers.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
            for s in watchers {
                s.poke();
            }
        }
        true
    }

    pub fn get(&self, name: &str) -> Option<Vec<f32>> {
        self.values.lock().unwrap_or_else(|e| e.into_inner()).get(Self::protocol_name(name)).cloned()
    }

    /// The numbers of `name`'s event line: its values, and for a wrist tilt the last tilt's value and number, as stock sends
    /// them. The HAL passes a tilt on when its number is a new one and drops a line without any. It starts from -1, which is
    /// what goes out until the first tilt.
    fn sent(&self, name: &str) -> Option<Vec<f32>> {
        if Self::protocol_name(name) != WRIST_TILT {
            return self.get(name);
        }
        let (number, value) = *self.tilt.lock().unwrap_or_else(|e| e.into_inner());
        Some(vec![value, if number == 0 { -1.0 } else { number as f32 }])
    }
}

impl Default for Sensors {
    fn default() -> Self {
        Sensors::phone()
    }
}

pub struct SensorService {
    pub sensors: Arc<Sensors>,
    /// The guest's clock: while it is frozen (`clock freeze`, a parked device) the stock feed
    /// sends nothing, as the guest can't read its pipe and would get the backlog, stale, at its
    /// resume. `None` (software mode, tests): always running.
    pub clock: Option<Arc<crate::clock::GuestClock>>,
}

impl PipeService for SensorService {
    fn open(&self, name: &str, ctx: PipeCtx) -> Option<Box<dyn PipeHandler>> {
        if name != "qemud:sensors" {
            return None;
        }
        let shared = Arc::new(Stream { on_change: self.sensors.feed == Feed::OnChange, ..Stream::default() });
        if shared.on_change {
            self.sensors.watch(&shared);
        }
        let (s, sensors, start, clock) = (shared.clone(), self.sensors.clone(), Instant::now(), self.clock.clone());
        let _ = std::thread::Builder::new().name(format!("sensors-{}", ctx.conn)).spawn(move || {
            crate::device_thread();
            if s.on_change {
                let mut last = HashMap::new();
                while let Some(mut batch) = s.next_change(&sensors, &mut last) {
                    if let Some(clock) = clock.as_ref().filter(|c| c.is_frozen()) {
                        // Parked: held until the resume, then sent with the values current then,
                        // so the guest gets one batch, not the stale ones a console queued.
                        if !wait_thawed(clock, &s) {
                            return;
                        }
                        for (name, vals) in &mut batch {
                            if let Some(now) = sensors.sent(name) {
                                last.insert(name.clone(), now.clone());
                                *vals = now;
                            }
                        }
                    }
                    let mut out = Vec::new();
                    for (name, vals) in batch {
                        frame(&mut out, event_line(&name, &vals).as_bytes());
                    }
                    frame(&mut out, format!("sync:{}", start.elapsed().as_micros()).as_bytes());
                    if !ctx.send(HostMsg::Data(out)) {
                        break;
                    }
                }
                return;
            }
            // Every enabled sensor goes out each tick, changed or not, as stock's
            // `_hwSensorClient_tick` does (the HAL reports continuous sensors at their rate).
            // With none enabled the thread sleeps until one is. Events go out under the protocol
            // name even where the HAL enables a sensor by another one: it enables
            // `magnetic-field[-uncalibrated]` but parses `magnetic[-uncalibrated]:` events, and
            // logs "don't know how to parse" (~90 times per rotate) for the echoed spelling.
            while let Some(enabled) = s.next_tick() {
                if let Some(clock) = clock.as_ref().filter(|c| c.is_frozen()) {
                    // Parked: the guest reads nothing, so ticks would pile up in its pipe and
                    // arrive stale at the resume. Wait for it.
                    wait_thawed(clock, &s);
                    continue;
                }
                let mut out = Vec::new();
                for name in enabled {
                    if let Some(vals) = sensors.sent(&name) {
                        frame(&mut out, event_line(&name, &vals).as_bytes());
                    }
                }
                frame(&mut out, format!("sync:{}", start.elapsed().as_micros()).as_bytes());
                if !ctx.send(HostMsg::Data(out)) {
                    break;
                }
            }
        });
        Some(Box::new(SensorPipe { stream: shared, mask: self.sensors.mask, buf: Vec::new() }))
    }
}

/// How often a feed waiting out a frozen guest checks that its pipe is still open.
const THAW_CHECK: Duration = Duration::from_secs(1);

/// Waits while the guest is frozen; whether it thawed (`false`: the pipe closed meanwhile, seen
/// within a [`THAW_CHECK`]).
fn wait_thawed(clock: &crate::clock::GuestClock, s: &Stream) -> bool {
    while clock.wait_thawed(THAW_CHECK) {
        if s.stop.load(Ordering::SeqCst) {
            return false;
        }
    }
    !s.stop.load(Ordering::SeqCst)
}

/// `<protocol name>:<v>[:<v>...]`, the event line for sensor `name` (as the HAL enabled it).
fn event_line(name: &str, vals: &[f32]) -> String {
    let joined: Vec<String> = vals.iter().map(|v| format!("{v}")).collect();
    format!("{}:{}", Sensors::protocol_name(name), joined.join(":"))
}

#[derive(Default)]
struct Enabled {
    names: HashSet<String>,
    /// On-change: enabled since the last batch, so sent whatever their value.
    fresh: HashSet<String>,
    /// On-change: a sensor was enabled or a value changed since the last batch.
    dirty: bool,
    /// On-change: when the last batch went out (the rate cap).
    sent_at: Option<Instant>,
}

struct Stream {
    enabled: Mutex<Enabled>,
    /// Signaled when a sensor is enabled, (on-change) a value changes, or the pipe closes.
    changed: Condvar,
    delay_ms: AtomicU64,
    stop: AtomicBool,
    /// [`Feed::OnChange`]: send on enable and change, not every tick.
    on_change: bool,
    /// Times the stream thread woke for a tick.
    #[cfg(test)]
    ticks: AtomicU64,
}

impl Default for Stream {
    fn default() -> Stream {
        Stream {
            enabled: Mutex::default(),
            changed: Condvar::new(),
            delay_ms: AtomicU64::new(200),
            stop: AtomicBool::new(false),
            on_change: false,
            #[cfg(test)]
            ticks: AtomicU64::new(0),
        }
    }
}

impl Stream {
    fn lock(&self) -> std::sync::MutexGuard<'_, Enabled> {
        self.enabled.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn delay(&self) -> Duration {
        Duration::from_millis(self.delay_ms.load(Ordering::Relaxed).clamp(10, 1000))
    }

    /// A value changed: an on-change stream checks what to send.
    fn poke(&self) {
        let mut en = self.lock();
        en.dirty = true;
        self.changed.notify_all();
    }

    /// On-change: parks until a sensor is enabled or an enabled sensor's value differs from what
    /// was last sent (`last`), at most once per delay; then those sensors and their values.
    /// `None` once the pipe has closed.
    fn next_change(&self, sensors: &Sensors, last: &mut HashMap<String, Vec<f32>>) -> Option<Vec<(String, Vec<f32>)>> {
        let stop = || self.stop.load(Ordering::SeqCst);
        loop {
            let mut en = self.lock();
            while !(en.dirty && !en.names.is_empty()) && !stop() {
                en.dirty = false;
                en = self.changed.wait(en).unwrap_or_else(|e| e.into_inner());
            }
            if stop() {
                return None;
            }
            // Never faster than the guest's rate: changes in the meantime join this batch.
            if let Some(remaining) = en.sent_at.map(|t| self.delay().saturating_sub(t.elapsed())).filter(|d| !d.is_zero()) {
                en = self.changed.wait_timeout_while(en, remaining, |_| !stop()).unwrap_or_else(|e| e.into_inner()).0;
                if stop() {
                    return None;
                }
            }
            en.dirty = false;
            #[cfg(test)]
            self.ticks.fetch_add(1, Ordering::Relaxed);
            let fresh = std::mem::take(&mut en.fresh);
            let names: Vec<String> = en.names.iter().cloned().collect();
            drop(en);
            last.retain(|n, _| names.contains(n));
            let mut batch = Vec::new();
            for name in names {
                let Some(vals) = sensors.sent(&name) else { continue };
                if fresh.contains(&name) || last.get(&name) != Some(&vals) {
                    last.insert(name.clone(), vals.clone());
                    batch.push((name, vals));
                }
            }
            if !batch.is_empty() {
                batch.sort_by(|a, b| a.0.cmp(&b.0));
                self.lock().sent_at = Some(Instant::now());
                return Some(batch);
            }
        }
    }

    /// Sleeps one delay (parked meanwhile, with nothing enabled, until something is), then the
    /// sensors to send; `None` once the pipe has closed.
    fn next_tick(&self) -> Option<Vec<String>> {
        let mut en = self.lock();
        loop {
            while en.names.is_empty() && !self.stop.load(Ordering::SeqCst) {
                en = self.changed.wait(en).unwrap_or_else(|e| e.into_inner());
            }
            let delay = self.delay();
            let stop = || self.stop.load(Ordering::SeqCst);
            en = self.changed.wait_timeout_while(en, delay, |_| !stop()).unwrap_or_else(|e| e.into_inner()).0;
            if stop() {
                return None;
            }
            #[cfg(test)]
            self.ticks.fetch_add(1, Ordering::Relaxed);
            if !en.names.is_empty() {
                return Some(en.names.iter().cloned().collect());
            }
        }
    }

    fn close(&self) {
        let _en = self.lock();
        self.stop.store(true, Ordering::SeqCst);
        self.changed.notify_all();
    }
}

struct SensorPipe {
    stream: Arc<Stream>,
    mask: u32,
    buf: Vec<u8>,
}

impl PipeHandler for SensorPipe {
    fn guest_data(&mut self, data: &[u8], to_guest: &mut Vec<u8>) -> bool {
        self.buf.extend_from_slice(data);
        // One lock for the whole write: an on-change stream sees every `set:` in it at once, so
        // sensors enabled together go out in one batch.
        let stream = self.stream.clone();
        let mut en = stream.lock();
        for msg in take_frames(&mut self.buf) {
            let msg = String::from_utf8_lossy(&msg).into_owned();
            if msg == "list-sensors" {
                frame(to_guest, self.mask.to_string().as_bytes());
            } else if let Some(rest) = msg.strip_prefix("set-delay:") {
                if let Ok(ms) = rest.trim().parse::<u64>() {
                    self.stream.delay_ms.store(ms, Ordering::Relaxed);
                }
            } else if let Some(rest) = msg.strip_prefix("set:")
                && let Some((name, on)) = rest.rsplit_once(':')
            {
                if on == "1" {
                    en.names.insert(name.to_string());
                    en.fresh.insert(name.to_string());
                    en.dirty = true;
                    stream.changed.notify_all();
                } else {
                    en.names.remove(name);
                    en.fresh.remove(name);
                }
            }
            // `time:<ns>` (clock sync from the guest) needs no answer.
        }
        true
    }

    fn host_msg(&mut self, msg: HostMsg, to_guest: &mut Vec<u8>) -> bool {
        match msg {
            HostMsg::Data(d) => {
                to_guest.extend_from_slice(&d);
                true
            }
            HostMsg::Close | HostMsg::Attach(_) => false,
        }
    }

    fn closed(&mut self) {
        self.stream.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host counter in nanoseconds of real time, for a clock bound to no vCPUs.
    struct Host(Instant);

    impl crate::clock::ClockBackend for Host {
        fn host_ticks(&self) -> u64 {
            1_000_000_000_000 + self.0.elapsed().as_nanos() as u64
        }
        fn freq_hz(&self) -> u64 {
            1_000_000_000
        }
        fn kick_all(&self) {}
        fn apply_offset(&self, _: u64) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn a_frozen_guest_gets_no_sensor_events_until_it_resumes() {
        // A parked device (#2717): its sensors thread formatted and queued a batch every tick for
        // a guest that couldn't read it (0.3 CPU-s per 120 s parked, the backlog arriving stale).
        let clock = Arc::new(crate::clock::GuestClock::new());
        let _gate = clock.bind(Arc::new(Host(Instant::now())), 0);
        clock.freeze().expect("freeze");
        assert!(clock.is_frozen());
        let sensors = Arc::new(Sensors::phone());
        let (tx, rx) = std::sync::mpsc::channel();
        let svc = SensorService { sensors, clock: Some(clock.clone()) };
        let mut pipe = svc.open("qemud:sensors", PipeCtx { conn: 1, events: tx }).expect("open");
        let mut req = Vec::new();
        frame(&mut req, b"set-delay:10");
        frame(&mut req, b"set:acceleration:1");
        assert!(pipe.guest_data(&req, &mut Vec::new()));
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "nothing queued while frozen");
        clock.resume().expect("resume");
        assert!(!clock.is_frozen());
        let resumed = Instant::now();
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok(), "events again after the resume");
        assert!(resumed.elapsed() < Duration::from_secs(1), "a resume wakes the feed: {:?}", resumed.elapsed());
        pipe.closed();
    }

    #[test]
    fn a_frozen_guest_gets_no_on_change_batch_and_the_current_values_at_its_resume() {
        // #2717 review: a console `sensor set` on a parked device queued a batch the guest could
        // only read, stale, at its resume. Held instead; the resume sends what is current.
        let clock = Arc::new(crate::clock::GuestClock::new());
        let _gate = clock.bind(Arc::new(Host(Instant::now())), 0);
        let sensors = Arc::new(Sensors::phone().with_feed(Feed::OnChange));
        let (tx, rx) = std::sync::mpsc::channel();
        let svc = SensorService { sensors: sensors.clone(), clock: Some(clock.clone()) };
        let mut pipe = svc.open("qemud:sensors", PipeCtx { conn: 1, events: tx }).expect("open");
        let mut req = Vec::new();
        frame(&mut req, b"set-delay:10");
        frame(&mut req, b"set:light:1");
        assert!(pipe.guest_data(&req, &mut Vec::new()));
        assert_eq!(batch(&rx, Duration::from_secs(2)).expect("enable"), ["light:400"]);
        clock.freeze().expect("freeze");
        assert!(sensors.set("light", vec![5.0]));
        assert_eq!(batch(&rx, Duration::from_millis(300)), None, "nothing queued while frozen");
        assert!(sensors.set("light", vec![6.0]));
        assert_eq!(batch(&rx, Duration::from_millis(100)), None, "nothing queued while frozen");
        clock.resume().expect("resume");
        let resumed = Instant::now();
        assert_eq!(batch(&rx, Duration::from_secs(2)).expect("at the resume"), ["light:6"], "the current value, once");
        assert!(resumed.elapsed() < Duration::from_secs(1), "a resume wakes the feed: {:?}", resumed.elapsed());
        assert_eq!(batch(&rx, Duration::from_millis(100)), None, "no stale batch behind it");
        pipe.closed();
    }

    #[test]
    fn a_closed_on_change_pipe_stops_waiting_out_a_freeze() {
        let clock = Arc::new(crate::clock::GuestClock::new());
        let _gate = clock.bind(Arc::new(Host(Instant::now())), 0);
        let sensors = Arc::new(Sensors::phone().with_feed(Feed::OnChange));
        let (tx, rx) = std::sync::mpsc::channel();
        let svc = SensorService { sensors: sensors.clone(), clock: Some(clock.clone()) };
        let mut pipe = svc.open("qemud:sensors", PipeCtx { conn: 1, events: tx }).expect("open");
        let mut req = Vec::new();
        frame(&mut req, b"set:light:1");
        assert!(pipe.guest_data(&req, &mut Vec::new()));
        assert!(batch(&rx, Duration::from_secs(2)).is_some(), "enable");
        clock.freeze().expect("freeze");
        assert!(sensors.set("light", vec![5.0]));
        std::thread::sleep(Duration::from_millis(50));
        pipe.closed();
        drop(pipe);
        // The thread sees the close within a thaw check and lets go of its stream.
        let deadline = Instant::now() + Duration::from_secs(3);
        let live = || sensors.watchers.lock().expect("watchers").iter().filter(|w| w.strong_count() > 0).count();
        while live() > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(live(), 0, "the feed thread exited while the guest stayed frozen");
        assert_eq!(batch(&rx, Duration::from_millis(50)), None);
    }

    #[test]
    fn an_unbound_clock_never_counts_as_frozen() {
        // KVM and software mode don't bind the clock: a freeze applies nothing, the guest runs on.
        let clock = crate::clock::GuestClock::new();
        assert!(clock.freeze().is_err());
        assert!(!clock.is_frozen());
        assert!(!clock.wait_thawed(Duration::from_millis(1)));
    }

    #[test]
    fn handshake_enable_and_console_values() {
        let sensors = Arc::new(Sensors::phone());
        let (tx, rx) = std::sync::mpsc::channel();
        let svc = SensorService { sensors: sensors.clone(), clock: None };
        let mut pipe = svc.open("qemud:sensors", PipeCtx { conn: 1, events: tx }).expect("open");
        let mut req = Vec::new();
        frame(&mut req, b"list-sensors");
        frame(&mut req, b"set-delay:10");
        frame(&mut req, b"set:acceleration:1");
        let mut out = Vec::new();
        assert!(pipe.guest_data(&req, &mut out));
        let mut out_buf = out.clone();
        assert_eq!(take_frames(&mut out_buf), vec![(0x7ff | (1 << 17)).to_string().into_bytes()]);
        assert!(sensors.set("acceleration", vec![1.0, 2.0, 3.0]));
        assert!(!sensors.set("acceleration", vec![1.0]), "wrong arity");
        assert!(sensors.set("magnetic-field", vec![1.0, 1.0, 1.0]), "console alias");
        // The stream thread delivers an event batch for the enabled sensor.
        let ev = rx.recv_timeout(Duration::from_secs(2)).expect("event");
        let crate::pipe::WorkerEvent::Host { msg: HostMsg::Data(mut d), .. } = ev else { panic!("data") };
        let frames = take_frames(&mut d);
        assert_eq!(frames[0], b"acceleration:1:2:3");
        assert!(frames[1].starts_with(b"sync:"));
        pipe.closed();
    }

    #[test]
    fn the_stream_sleeps_while_nothing_is_enabled_and_keeps_its_rate_when_something_is() {
        let s = Arc::new(Stream::default());
        s.delay_ms.store(10, Ordering::Relaxed);
        let t = s.clone();
        let sent = std::thread::spawn(move || {
            let mut batches = 0;
            while t.next_tick().is_some() {
                batches += 1;
            }
            batches
        });
        std::thread::sleep(Duration::from_millis(200));
        // Before, a 10 ms delay woke the thread 100 times a second with nothing to send.
        assert_eq!(s.ticks.load(Ordering::Relaxed), 0, "parked");
        let mut pipe = SensorPipe { stream: s.clone(), mask: 1, buf: Vec::new() };
        let mut req = Vec::new();
        frame(&mut req, b"set:acceleration:1");
        let enabled_at = Instant::now();
        assert!(pipe.guest_data(&req, &mut Vec::new()));
        // Wait for the event, not for a fixed time: a starved host stretches every sleep, so the
        // deadline only bounds a hang. It ticks, and a few ticks are enough to check the rate.
        let deadline = Instant::now() + Duration::from_secs(5);
        while s.ticks.load(Ordering::Relaxed) < 5 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        let ticks = s.ticks.load(Ordering::Relaxed);
        // Read the clock after the count: a late read only loosens the bound.
        let elapsed = enabled_at.elapsed();
        assert!(ticks >= 5, "only {ticks} ticks in {elapsed:?}");
        // Never faster than the requested 10 ms, by the time that really passed (unchanged
        // values included).
        let most = (elapsed.as_millis() / 10) as u64 + 1;
        assert!(ticks <= most, "{ticks} ticks in {elapsed:?} (at most {most})");
        // Disabled again: parked again (at most the tick in flight).
        let mut req = Vec::new();
        frame(&mut req, b"set:acceleration:0");
        assert!(pipe.guest_data(&req, &mut Vec::new()));
        std::thread::sleep(Duration::from_millis(30));
        let parked = s.ticks.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(200));
        assert!(s.ticks.load(Ordering::Relaxed) <= parked + 1);
        let closed = Instant::now();
        pipe.closed();
        assert!(sent.join().expect("stream") as u64 >= ticks);
        assert!(closed.elapsed() < Duration::from_secs(2), "a close wakes it: {:?}", closed.elapsed());
    }

    /// One batch of event lines after the guest enables `enable` (a name as the HAL spells it).
    fn lines_after_enabling(sensors: Arc<Sensors>, enable: &[&str]) -> Vec<String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut pipe = SensorService { sensors, clock: None }.open("qemud:sensors", PipeCtx { conn: 1, events: tx }).expect("open");
        let mut req = Vec::new();
        frame(&mut req, b"set-delay:10");
        for name in enable {
            frame(&mut req, format!("set:{name}:1").as_bytes());
        }
        assert!(pipe.guest_data(&req, &mut Vec::new()));
        let ev = rx.recv_timeout(Duration::from_secs(2)).expect("event");
        let crate::pipe::WorkerEvent::Host { msg: HostMsg::Data(mut d), .. } = ev else { panic!("data") };
        pipe.closed();
        let mut lines: Vec<String> = take_frames(&mut d).into_iter().map(|l| String::from_utf8(l).expect("utf8")).collect();
        assert!(lines.pop().is_some_and(|l| l.starts_with("sync:")));
        lines.sort();
        lines
    }

    #[test]
    fn the_hal_enables_magnetic_field_and_gets_events_named_magnetic() {
        // The HAL's `set:` names (traced on API 36) differ from the names its parser takes for
        // events: it logged "don't know how to parse 'magnetic-field:0:5.9:-48.4'".
        let lines = lines_after_enabling(Arc::new(Sensors::phone()), &["magnetic-field", "magnetic-field-uncalibrated"]);
        assert_eq!(lines, ["magnetic-uncalibrated:0:5.9:-48.4", "magnetic:0:5.9:-48.4"]);
    }

    #[test]
    fn every_sensor_event_line_is_its_protocol_name_and_values() {
        // Every sensor, enabled by the name the HAL sends (stock's console spelling for the two
        // magnetic ones): a line per sensor, `<protocol name>:<v>[:<v>...]`, one value per axis.
        let sensors = Arc::new(Sensors::new((1 << NAMES.len()) - 1));
        let enable: Vec<&str> = NAMES
            .iter()
            .map(|n| match *n {
                "magnetic" => "magnetic-field",
                "magnetic-uncalibrated" => "magnetic-field-uncalibrated",
                other => other,
            })
            .collect();
        let lines = lines_after_enabling(sensors.clone(), &enable);
        assert_eq!(lines.len(), NAMES.len());
        for name in NAMES {
            let want = format!("{name}:{}", sensors.sent(name).expect("value").iter().map(|v| v.to_string()).collect::<Vec<_>>().join(":"));
            assert!(lines.contains(&want), "{want} in {lines:?}");
        }
        assert!(lines.iter().all(|l| !l.contains("field")), "no `-field` spelling on the wire: {lines:?}");
    }

    #[test]
    fn every_sensor_takes_as_many_values_as_sim_core_says() {
        // The API checks a `sensor` call's value count against sim_core's table before the console.
        let sensors = Sensors::new((1 << NAMES.len()) - 1);
        for name in NAMES {
            let width = sim_core::goldfish::sensor_values(name).expect(name);
            assert_eq!(sensors.get(name).map(|v| v.len()), Some(width), "{name}");
            assert!(sensors.set(name, vec![1.0; width]) && !sensors.set(name, vec![1.0; width + 1]), "{name}");
        }
    }

    /// Opens a stream on `sensors` and enables `enable` at a 10 ms delay; the pipe and its events.
    fn open_enabled(
        sensors: &Arc<Sensors>,
        enable: &[&str],
    ) -> (Box<dyn PipeHandler>, std::sync::mpsc::Receiver<crate::pipe::WorkerEvent>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut pipe =
            SensorService { sensors: sensors.clone(), clock: None }.open("qemud:sensors", PipeCtx { conn: 1, events: tx }).expect("open");
        let mut req = Vec::new();
        frame(&mut req, b"set-delay:10");
        for name in enable {
            frame(&mut req, format!("set:{name}:1").as_bytes());
        }
        assert!(pipe.guest_data(&req, &mut Vec::new()));
        (pipe, rx)
    }

    /// The next batch's event lines (sync dropped), or `None` if none comes within `wait`.
    fn batch(rx: &std::sync::mpsc::Receiver<crate::pipe::WorkerEvent>, wait: Duration) -> Option<Vec<String>> {
        let ev = rx.recv_timeout(wait).ok()?;
        let crate::pipe::WorkerEvent::Host { msg: HostMsg::Data(mut d), .. } = ev else { panic!("data") };
        let mut lines: Vec<String> = take_frames(&mut d).into_iter().map(|l| String::from_utf8(l).expect("utf8")).collect();
        assert!(lines.pop().is_some_and(|l| l.starts_with("sync:")), "a batch ends with sync");
        Some(lines)
    }

    #[test]
    fn the_stock_feed_repeats_unchanged_values_every_tick() {
        let sensors = Arc::new(Sensors::phone());
        assert_eq!(sensors.feed, Feed::Stock, "stock is the default");
        let (mut pipe, rx) = open_enabled(&sensors, &["proximity"]);
        for _ in 0..3 {
            assert_eq!(batch(&rx, Duration::from_secs(2)).expect("a tick"), ["proximity:1"]);
        }
        pipe.closed();
    }

    #[test]
    fn the_on_change_feed_sends_on_enable_and_change_only() {
        let sensors = Arc::new(Sensors::phone().with_feed(Feed::OnChange));
        let (mut pipe, rx) = open_enabled(&sensors, &["proximity", "light"]);
        // Once on enable, every enabled sensor, whatever its value.
        assert_eq!(batch(&rx, Duration::from_secs(2)).expect("enable"), ["light:400", "proximity:1"]);
        // Then quiet: 10 ms ticks would have sent ~20 batches by now, and the thread is parked.
        assert_eq!(batch(&rx, Duration::from_millis(200)), None, "no repeats");
        let parked = pipe_ticks(&sensors);
        // A change goes out, alone; setting the same value again sends nothing.
        assert!(sensors.set("proximity", vec![0.0]));
        assert_eq!(batch(&rx, Duration::from_secs(2)).expect("change"), ["proximity:0"]);
        assert!(sensors.set("proximity", vec![0.0]));
        // A sensor the guest hasn't enabled changing wakes nothing worth sending.
        assert!(sensors.set("pressure", vec![900.0]));
        assert_eq!(batch(&rx, Duration::from_millis(100)), None, "unchanged and disabled sensors stay quiet");
        assert!(pipe_ticks(&sensors) <= parked + 2, "woke only for the change (and the disabled one)");
        // Disable and re-enable: sent again, though unchanged.
        let mut req = Vec::new();
        frame(&mut req, b"set:light:0");
        frame(&mut req, b"set:light:1");
        assert!(pipe.guest_data(&req, &mut Vec::new()));
        assert_eq!(batch(&rx, Duration::from_secs(2)).expect("re-enable"), ["light:400"]);
        let closed = Instant::now();
        pipe.closed();
        assert_eq!(batch(&rx, Duration::from_millis(100)), None);
        assert!(closed.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn each_wrist_tilt_goes_out_with_a_number_of_its_own() {
        // The HAL (`multihal_sensors_qemu.cpp`) reads `%f:%ld`, starts from -1 and passes a line on when its number is
        // another than the last one's.
        let watch = || Sensors::new(1 << sim_core::goldfish::sensor_handle(WRIST_TILT).expect("a handle"));
        let sensors = Arc::new(watch());
        let (mut pipe, rx) = open_enabled(&sensors, &[WRIST_TILT]);
        assert_eq!(batch(&rx, Duration::from_secs(2)).expect("a tick"), ["wrist-tilt:0:-1"], "no tilt yet");
        assert!(sensors.set(WRIST_TILT, vec![1.0]));
        let numbered = (0..100).find_map(|_| batch(&rx, Duration::from_secs(2)).filter(|b| b[0] != "wrist-tilt:0:-1"));
        assert_eq!(numbered.expect("the tilt"), ["wrist-tilt:1:1"]);
        assert_eq!(batch(&rx, Duration::from_secs(2)).expect("a tick"), ["wrist-tilt:1:1"], "one tilt keeps its number");
        pipe.closed();
        assert_eq!(sensors.get(WRIST_TILT), Some(vec![1.0]), "the console shows the value alone");

        let sensors = Arc::new(watch().with_feed(Feed::OnChange));
        let (mut pipe, rx) = open_enabled(&sensors, &[WRIST_TILT]);
        assert_eq!(batch(&rx, Duration::from_secs(2)).expect("enable"), ["wrist-tilt:0:-1"]);
        for want in ["wrist-tilt:1:1", "wrist-tilt:1:2"] {
            assert!(sensors.set(WRIST_TILT, vec![1.0]), "the same value again is another tilt");
            assert_eq!(batch(&rx, Duration::from_secs(2)).expect("a tilt"), [want]);
        }
        // Back to 0, as a replayed trace leaves it, isn't a tilt, and doesn't take the place of one not sent yet.
        assert!(sensors.set(WRIST_TILT, vec![0.0]));
        assert_eq!(sensors.sent(WRIST_TILT), Some(vec![1.0, 2.0]));
        assert!(sensors.set(WRIST_TILT, vec![1.0]) && sensors.set(WRIST_TILT, vec![0.0]));
        assert_eq!(batch(&rx, Duration::from_secs(2)).expect("a tilt"), ["wrist-tilt:1:3"]);
        assert_eq!(sensors.get(WRIST_TILT), Some(vec![0.0]));
        pipe.closed();
    }

    #[test]
    fn the_on_change_feed_never_beats_the_guests_rate() {
        let sensors = Arc::new(Sensors::phone().with_feed(Feed::OnChange));
        let (tx, rx) = std::sync::mpsc::channel();
        let mut pipe =
            SensorService { sensors: sensors.clone(), clock: None }.open("qemud:sensors", PipeCtx { conn: 1, events: tx }).expect("open");
        let mut req = Vec::new();
        frame(&mut req, b"set-delay:250");
        frame(&mut req, b"set:light:1");
        assert!(pipe.guest_data(&req, &mut Vec::new()));
        assert_eq!(batch(&rx, Duration::from_secs(2)).expect("enable"), ["light:400"]);
        let first = Instant::now();
        // A burst of changes inside one delay coalesces into one batch with the latest value.
        for lux in 1..=50 {
            assert!(sensors.set("light", vec![lux as f32]));
        }
        assert_eq!(batch(&rx, Duration::from_secs(2)).expect("burst"), ["light:50"]);
        // The cap is 250 ms from the enable batch; `first` was read after it arrived, so a slow host
        // only shortens the gap seen here, by far less than half of it.
        assert!(first.elapsed() >= Duration::from_millis(125), "rate cap: {:?}", first.elapsed());
        assert_eq!(batch(&rx, Duration::from_millis(150)), None, "one batch for the burst");
        pipe.closed();
    }

    #[test]
    fn on_change_falls_back_to_stock_below_api_31() {
        // API 29's and 30's HALs pass on only what the host sends: continuous sensors would stop.
        for api in [29, 30] {
            let (feed, notice) = Feed::for_image(true, Some(api));
            assert_eq!(feed, Feed::Stock, "API {api}");
            let notice = notice.expect("a notice");
            assert!(notice.contains("-sensors-on-change") && notice.contains(&format!("API {api}")), "{notice}");
            assert_eq!(notice.lines().count(), 1, "one line: {notice}");
        }
        // API 31+ replays continuous sensors; an unknown level is taken as a new image.
        for api in [Some(31), Some(36), None] {
            assert_eq!(Feed::for_image(true, api), (Feed::OnChange, None), "{api:?}");
        }
        // Not asked: stock, silently, whatever the level.
        for api in [Some(29), Some(36), None] {
            assert_eq!(Feed::for_image(false, api), (Feed::Stock, None), "{api:?}");
        }
    }

    #[test]
    fn the_on_change_feed_follows_a_set_delay_change_mid_stream() {
        let sensors = Arc::new(Sensors::phone().with_feed(Feed::OnChange));
        let (tx, rx) = std::sync::mpsc::channel();
        let mut pipe =
            SensorService { sensors: sensors.clone(), clock: None }.open("qemud:sensors", PipeCtx { conn: 1, events: tx }).expect("open");
        let send = |pipe: &mut Box<dyn PipeHandler>, msgs: &[&str]| {
            let mut req = Vec::new();
            for m in msgs {
                frame(&mut req, m.as_bytes());
            }
            assert!(pipe.guest_data(&req, &mut Vec::new()));
        };
        send(&mut pipe, &["set-delay:250", "set:light:1"]);
        assert_eq!(batch(&rx, Duration::from_secs(2)).expect("enable"), ["light:400"]);
        // The guest speeds up: the next change no longer waits out the old 250 ms.
        send(&mut pipe, &["set-delay:10"]);
        let changed = Instant::now();
        assert!(sensors.set("light", vec![1.0]));
        assert_eq!(batch(&rx, Duration::from_secs(2)).expect("change"), ["light:1"]);
        assert!(changed.elapsed() < Duration::from_millis(500), "the new 10 ms cap: {:?}", changed.elapsed());
        // The guest slows down again: a change right after a batch waits for the new delay.
        send(&mut pipe, &["set-delay:250"]);
        let first = Instant::now();
        assert!(sensors.set("light", vec![2.0]));
        assert_eq!(batch(&rx, Duration::from_secs(3)).expect("capped change"), ["light:2"]);
        // `first` was read after the last batch went out, so a slow host only shortens this gap.
        assert!(first.elapsed() >= Duration::from_millis(125), "the new 250 ms cap: {:?}", first.elapsed());
        pipe.closed();
    }

    #[test]
    fn a_second_pipe_gets_the_full_batch_and_the_dead_one_nothing() {
        // A guest reboot or a HAL restart opens `qemud:sensors` again on the same `Sensors`.
        let sensors = Arc::new(Sensors::phone().with_feed(Feed::OnChange));
        let (mut old, old_rx) = open_enabled(&sensors, &["proximity", "light"]);
        assert_eq!(batch(&old_rx, Duration::from_secs(2)).expect("enable"), ["light:400", "proximity:1"]);
        assert!(sensors.set("proximity", vec![0.0]));
        assert_eq!(batch(&old_rx, Duration::from_secs(2)).expect("change"), ["proximity:0"]);
        old.closed();
        drop(old);
        // The new stream starts from nothing: every enabled sensor at once, current values.
        let (mut new, new_rx) = open_enabled(&sensors, &["proximity", "light"]);
        assert_eq!(batch(&new_rx, Duration::from_secs(2)).expect("enable again"), ["light:400", "proximity:0"]);
        // The dead stream's thread exits and lets go of it; only the live one is watching.
        let deadline = Instant::now() + Duration::from_secs(5);
        let live = || sensors.watchers.lock().expect("watchers").iter().filter(|w| w.strong_count() > 0).count();
        while live() > 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(live(), 1, "only the new stream");
        // A change reaches the new stream only.
        assert!(sensors.set("light", vec![10.0]));
        assert_eq!(batch(&new_rx, Duration::from_secs(2)).expect("change"), ["light:10"]);
        assert_eq!(batch(&old_rx, Duration::from_millis(100)), None, "the closed pipe gets nothing");
        // A third open prunes the dead watcher instead of keeping it forever.
        new.closed();
        drop(new);
        let (mut third, third_rx) = open_enabled(&sensors, &["light"]);
        assert_eq!(batch(&third_rx, Duration::from_secs(2)).expect("enable"), ["light:10"]);
        assert!(sensors.watchers.lock().expect("watchers").len() <= 2, "dead watchers pruned on open");
        third.closed();
    }

    /// The ticks of the one stream watching `sensors`.
    fn pipe_ticks(sensors: &Sensors) -> u64 {
        let w = sensors.watchers.lock().expect("watchers");
        w.iter().filter_map(Weak::upgrade).map(|s| s.ticks.load(Ordering::Relaxed)).sum()
    }

    #[test]
    fn the_mask_decides_what_the_hal_lists() {
        let watch = (0x7ff | (1 << 17)) | (1 << 14) | (1 << 16);
        let sensors = Arc::new(Sensors::new(watch));
        assert!(sensors.advertised("heart-rate") && sensors.advertised("wrist-tilt") && sensors.advertised("magnetic-field"));
        assert!(!sensors.advertised("hinge-angle0") && !sensors.advertised("nope"));
        assert!(sensors.set("wrist-tilt", vec![1.0]) && sensors.set("hinge-angle1", vec![90.0]), "every sensor has a value");
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut pipe = SensorService { sensors, clock: None }.open("qemud:sensors", PipeCtx { conn: 1, events: tx }).expect("open");
        let mut req = Vec::new();
        frame(&mut req, b"list-sensors");
        let mut out = Vec::new();
        assert!(pipe.guest_data(&req, &mut out));
        assert_eq!(take_frames(&mut out), vec![watch.to_string().into_bytes()]);
        pipe.closed();
    }
}
