//! One encoder per device, shared by everything that wants the device's video: WHIP streams
//! today, recorders next (docs/design/record-playback.md, section 3).
//!
//! A [`Hub`] runs one [`stream::run`] loop on a thread of its own. The loop
//! starts with the first [`Hub::subscribe`] and stops with the last [`Subscription`] dropped. Each
//! subscriber gets every [`AccessUnit`] as an `Arc` (never copied) over its own bounded queue; a
//! subscriber that falls behind loses units from its own queue, asks for a keyframe and picks the
//! stream up again at the next IDR, so the loop never waits for anyone. A subscriber that joins a
//! running hub is held back until an IDR (which it asks for), so it never starts mid-GOP.
//!
//! Keyframe requests are coalesced (#1814). A join's IDR is asked for at once; every other request
//! (a viewer's PLI or FIR, a subscriber that lost units) is served no sooner than [`KEYFRAME_GAP`]
//! after the last IDR, by presentation time (or, between frames, the wall clock). Requests inside
//! that gap wait, and the one IDR at its end, or any IDR before it (the encoder's own, a join's),
//! serves them all: N viewers asking every half second make one IDR a second, not N or 2N.
//!
//! What the subscribers ask for is merged:
//! - **keyframe interval**: the smallest asked. The encoder keeps the interval the first
//!   subscriber opened it with; a shorter one is met by the hub asking for an IDR when that long
//!   has passed (by presentation time) since the last, until the short subscriber leaves;
//! - **bitrate**: each subscriber's own estimate ([`Subscription::set_bitrate`]); the encoder
//!   follows the highest, never below the largest `bitrate_floor` any subscriber has;
//! - **fps and `max_size`**: the encoder's, set by whoever opened the hub. [`Hubs::subscribe`]
//!   refuses a request that asks for others ([`Unshared`]): that consumer runs its own encoder.
//!
//! A [`Subscription`] says which [`EncoderConfig`] is in force and whether it joined a hub already
//! in use. Sharing is within a process: [`Hubs`] is a process's registry, keyed by device.
//!
//! Nothing here touches a device: the sources and encoders come in as factories (or as a
//! [`Runner`]), run on the hub's thread, so a `Source` need not be `Send`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::pacing::Pacing;
use crate::stream::{self, AccessUnit, Controls, Encoder, Flow, Source};
use crate::{EncoderConfig, Error, Result};

/// What the hub's thread runs: the encode loop for the configuration in force, feeding the sink,
/// until `controls` stops it, the sink says [`Flow::Stop`] or it fails (its error text ends every
/// subscription).
pub type Runner =
    Box<dyn FnOnce(&EncoderConfig, &Controls, &mut dyn FnMut(AccessUnit) -> Result<Flow>) -> std::result::Result<(), String> + Send>;

/// What one subscriber asks of the shared encoder.
#[derive(Clone, Debug)]
pub struct SubscriberConfig {
    /// The longest time between IDRs this subscriber wants (a recorder's GOP).
    pub keyframe_interval: Duration,
    /// The lowest bitrate (bit/s) the encoder may be retargeted to while this subscriber is
    /// attached; 0: none.
    pub bitrate_floor: u64,
    /// Units its queue holds before it starts losing them.
    pub queue: usize,
}

impl Default for SubscriberConfig {
    fn default() -> Self {
        SubscriberConfig { keyframe_interval: EncoderConfig::default().keyframe_interval, bitrate_floor: 0, queue: 64 }
    }
}

/// Why [`Subscription::recv_timeout`] has nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecvError {
    Timeout,
    /// The hub ended (its source or encoder failed, or it was closed): the reason.
    Ended(String),
}

struct Slot {
    id: u64,
    tx: SyncSender<Arc<AccessUnit>>,
    config: SubscriberConfig,
    /// This subscriber's latest bandwidth estimate.
    estimate: Option<u64>,
    /// Units wait for an IDR first: it joined, or it lost units.
    awaiting_key: bool,
    /// When (presentation time) it last asked for the IDR it waits for.
    asked_at: Option<Duration>,
    dropped: Arc<AtomicU64>,
    sharing: Sharing,
}

/// Whether a subscriber's encoder has fed anyone else while it was attached: it joined one in use,
/// or another subscriber joined after it. Live: it turns true when the second one arrives.
#[derive(Clone, Debug, Default)]
pub struct Sharing(Arc<AtomicBool>);

impl Sharing {
    pub fn is_shared(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn set(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The shortest time between IDRs that requests bring about (a join's excepted): a request inside
/// it waits for the IDR at its end, which serves every request that waited.
pub const KEYFRAME_GAP: Duration = Duration::from_secs(1);

/// How long a subscriber that lost its IDR waits before the hub asks for another: a stalled
/// subscriber must not turn the loop into a stream of IDRs.
const KEYFRAME_RETRY: Duration = Duration::from_secs(1);

enum Phase {
    /// Nobody has subscribed yet.
    Idle,
    Running,
    /// Over for good; a hub is not restarted. Why, when it ended on its own.
    Closed(Option<String>),
}

struct State {
    phase: Phase,
    slots: Vec<Slot>,
    next_id: u64,
    /// The configuration the encoder runs with, from the first subscriber on.
    in_force: EncoderConfig,
    thread: Option<JoinHandle<()>>,
    /// Presentation time of the last IDR delivered.
    last_key: Option<Duration>,
    /// When (wall clock) the last IDR was delivered: requests between frames are timed by it.
    last_key_at: Option<Instant>,
    /// A request arrived inside [`KEYFRAME_GAP`]: the encoder is asked once the gap is over.
    key_wanted: bool,
    /// The bitrate last asked of the encoder.
    applied_bitrate: Option<u64>,
}

struct Inner {
    key: String,
    base: EncoderConfig,
    runner: Mutex<Option<Runner>>,
    controls: Controls,
    /// The longest gap requests wait out ([`KEYFRAME_GAP`] unless the hub was given another).
    gap: Duration,
    state: Mutex<State>,
}

/// One device's shared encoder. Cheap to clone: every clone is the same hub.
#[derive(Clone)]
pub struct Hub {
    inner: Arc<Inner>,
}

impl Hub {
    /// A hub over the loop `runner` runs, on `config`; the thread starts with the first
    /// subscriber.
    pub fn open_with(key: impl Into<String>, config: EncoderConfig, runner: Runner) -> Hub {
        Hub::open_with_gap(key, config, runner, KEYFRAME_GAP)
    }

    /// [`Hub::open_with`] whose requests wait `gap` (not [`KEYFRAME_GAP`]) between IDRs.
    fn open_with_gap(key: impl Into<String>, config: EncoderConfig, runner: Runner, gap: Duration) -> Hub {
        let state = State {
            phase: Phase::Idle,
            slots: Vec::new(),
            next_id: 1,
            in_force: config.clone(),
            thread: None,
            last_key: None,
            last_key_at: None,
            key_wanted: false,
            applied_bitrate: None,
        };
        Hub {
            inner: Arc::new(Inner {
                key: key.into(),
                base: config,
                runner: Mutex::new(Some(runner)),
                controls: Controls::default(),
                gap,
                state: Mutex::new(state),
            }),
        }
    }

    /// A hub over `make_source` and `make_encoder`, run with [`stream::run`] at `config`'s rate
    /// and `heartbeat` (an idle screen is re-encoded that often). Both factories run on the hub's
    /// thread, given the configuration in force, when the first subscriber arrives.
    pub fn open<S, E>(
        key: impl Into<String>,
        config: EncoderConfig,
        heartbeat: Option<Duration>,
        make_source: impl FnOnce(&EncoderConfig) -> Result<S> + Send + 'static,
        make_encoder: impl FnOnce(&EncoderConfig) -> Result<E> + Send + 'static,
    ) -> Hub
    where
        S: Source,
        E: Encoder<S::Picture>,
    {
        let runner: Runner = Box::new(move |config, controls, sink| {
            let run = || -> Result<()> {
                let mut source = make_source(config)?;
                let mut encoder = make_encoder(config)?;
                stream::run(&mut source, &mut encoder, Pacing::new(config.fps, heartbeat), controls, sink).map(drop)
            };
            run().map_err(|e| e.to_string())
        });
        Hub::open_with(key, config, runner)
    }

    pub fn key(&self) -> &str {
        &self.inner.key
    }

    /// The configuration the hub was opened with: its fps and `max_size` stay for its life.
    pub fn base_config(&self) -> &EncoderConfig {
        &self.inner.base
    }

    /// The subscribers attached now.
    pub fn subscribers(&self) -> usize {
        self.inner.lock().slots.len()
    }

    /// Whether the hub is over (its last subscriber left, or it failed): subscribe to a new one.
    pub fn is_closed(&self) -> bool {
        matches!(self.inner.lock().phase, Phase::Closed(_))
    }

    /// The smallest keyframe interval asked by the subscribers attached now.
    pub fn keyframe_interval(&self) -> Duration {
        let st = self.inner.lock();
        effective_interval(&st).unwrap_or(st.in_force.keyframe_interval)
    }

    /// Attaches a subscriber; the first one starts the encode loop. An error when the hub is over.
    pub fn subscribe(&self, config: SubscriberConfig) -> Result<Subscription> {
        let inner = &self.inner;
        let mut st = inner.lock();
        if matches!(st.phase, Phase::Closed(_)) {
            return Err(Error::Source(format!("the encoder hub for {} is closed", inner.key)));
        }
        let first = matches!(st.phase, Phase::Idle);
        let (tx, rx) = sync_channel(config.queue.max(1));
        let id = st.next_id;
        st.next_id += 1;
        let dropped = Arc::new(AtomicU64::new(0));
        let sharing = Sharing::default();
        if !first {
            sharing.set();
            st.slots.iter().for_each(|s| s.sharing.set());
        }
        st.slots.push(Slot {
            id,
            tx,
            config: config.clone(),
            estimate: None,
            awaiting_key: true,
            asked_at: None,
            dropped: dropped.clone(),
            sharing: sharing.clone(),
        });
        if first {
            // The encoder opens at the first subscriber's interval and no lower than its floor.
            st.in_force = EncoderConfig {
                keyframe_interval: config.keyframe_interval,
                bitrate_bps: inner.base.bitrate_bps.max(u32::try_from(config.bitrate_floor).unwrap_or(u32::MAX)),
                ..inner.base.clone()
            };
            let runner = inner.runner.lock().unwrap_or_else(|p| p.into_inner()).take();
            let Some(runner) = runner else {
                st.phase = Phase::Closed(None);
                return Err(Error::Source("the encoder hub has no encode loop left to run".into()));
            };
            let loop_config = st.in_force.clone();
            let hub = inner.clone();
            let spawned = std::thread::Builder::new().name("simee-encode-hub".into()).spawn(move || {
                let mut guard = Finish { inner: hub.clone(), result: Err("the encode loop panicked".into()) };
                guard.result = runner(&loop_config, &hub.controls, &mut |unit| Ok(hub.deliver(unit)));
            });
            match spawned {
                Ok(handle) => {
                    st.thread = Some(handle);
                    st.phase = Phase::Running;
                }
                Err(e) => {
                    st.phase = Phase::Closed(Some(format!("encoder thread: {e}")));
                    st.slots.clear();
                    return Err(Error::Encoder(format!("encoder thread: {e}")));
                }
            }
        } else {
            // A late subscriber starts at an IDR, which the running encoder makes now (not held
            // to the gap: it has nothing to show until then).
            inner.controls.request_keyframe();
        }
        inner.retarget(&mut st);
        let in_force = st.in_force.clone();
        drop(st);
        Ok(Subscription { inner: inner.clone(), id, rx, config: in_force, shared: !first, dropped, sharing })
    }
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub").field("key", &self.inner.key).field("subscribers", &self.subscribers()).finish()
    }
}

/// Ends the hub when its thread does, however it does.
struct Finish {
    inner: Arc<Inner>,
    result: std::result::Result<(), String>,
}

impl Drop for Finish {
    fn drop(&mut self) {
        let mut st = self.inner.lock();
        let still_wanted = !st.slots.is_empty();
        if !matches!(st.phase, Phase::Closed(_)) {
            let why = match &self.result {
                Err(e) => Some(e.clone()),
                Ok(()) => still_wanted.then(|| "the encode loop ended".to_owned()),
            };
            st.phase = Phase::Closed(why);
        }
        // Dropping the senders ends every subscription.
        st.slots.clear();
    }
}

fn effective_interval(st: &State) -> Option<Duration> {
    st.slots.iter().map(|s| s.config.keyframe_interval).min()
}

/// The gap requests wait out: [`KEYFRAME_GAP`], or less for a subscriber that wants IDRs more
/// often than that.
fn keyframe_gap(st: &State, gap: Duration) -> Duration {
    gap.min(effective_interval(st).unwrap_or(st.in_force.keyframe_interval))
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Hands one unit to every subscriber; whether the loop goes on.
    fn deliver(&self, unit: AccessUnit) -> Flow {
        let unit = Arc::new(unit);
        let mut st = self.lock();
        if unit.keyframe {
            // Every request so far is served by this IDR.
            st.last_key = Some(unit.pts);
            st.last_key_at = Some(Instant::now());
            st.key_wanted = false;
        } else if let (Some(want), Some(last)) = (effective_interval(&st), st.last_key) {
            // The encoder keeps its own interval; a subscriber that wants IDRs more often gets
            // them from here.
            if want < st.in_force.keyframe_interval && unit.pts.saturating_sub(last) >= want {
                self.controls.request_keyframe();
            }
        }
        let pts = unit.pts;
        let mut want_key = false;
        st.slots.retain_mut(|slot| {
            // Asks for an IDR unless it did within the retry time (a join asked for its own).
            let mut ask = |slot: &mut Slot| match slot.asked_at {
                None => slot.asked_at = Some(pts),
                Some(at) if pts.saturating_sub(at) >= KEYFRAME_RETRY => {
                    slot.asked_at = Some(pts);
                    want_key = true;
                }
                Some(_) => {}
            };
            if slot.awaiting_key && !unit.keyframe {
                slot.dropped.fetch_add(1, Ordering::Relaxed);
                ask(slot);
                return true;
            }
            match slot.tx.try_send(unit.clone()) {
                Ok(()) => {
                    if unit.keyframe {
                        slot.awaiting_key = false;
                        slot.asked_at = None;
                    }
                    true
                }
                Err(TrySendError::Full(_)) => {
                    slot.dropped.fetch_add(1, Ordering::Relaxed);
                    if slot.awaiting_key {
                        // The IDR it waited for was lost too.
                        ask(slot);
                    } else {
                        slot.awaiting_key = true;
                        slot.asked_at = Some(pts);
                        want_key = true;
                    }
                    true
                }
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
        st.key_wanted |= want_key;
        // A request that waited out the gap goes to the encoder now.
        if st.key_wanted && st.last_key.is_none_or(|last| pts.saturating_sub(last) >= keyframe_gap(&st, self.gap)) {
            st.key_wanted = false;
            self.controls.request_keyframe();
        }
        if st.slots.is_empty() { Flow::Stop } else { Flow::Continue }
    }

    /// Points the encoder's bitrate at the highest estimate, not below the largest floor.
    fn retarget(&self, st: &mut State) {
        let Some(best) = st.slots.iter().filter_map(|s| s.estimate).max() else { return };
        let floor = st.slots.iter().map(|s| s.config.bitrate_floor).max().unwrap_or(0);
        let target = best.max(floor);
        if st.applied_bitrate != Some(target) {
            st.applied_bitrate = Some(target);
            self.controls.set_bitrate(target);
        }
    }

    fn leave(&self, id: u64) {
        let mut st = self.lock();
        st.slots.retain(|s| s.id != id);
        self.retarget(&mut st);
        if !st.slots.is_empty() || !matches!(st.phase, Phase::Running) {
            return;
        }
        // The last one out stops the loop, which drops the source and the encoder.
        st.phase = Phase::Closed(None);
        self.controls.stop();
        let thread = st.thread.take();
        drop(st);
        if let Some(handle) = thread.filter(|h| h.thread().id() != std::thread::current().id()) {
            let _ = handle.join();
        }
    }

    /// A keyframe request that is not a join's: to the encoder now when the last IDR is at least
    /// the gap old (by the wall clock: no frame may come to time it on a static screen), else it
    /// waits for the first unit past the gap (see [`Inner::deliver`]), or any IDR before that.
    fn request_keyframe(&self) {
        let mut st = self.lock();
        let due = st.last_key_at.is_none_or(|at| at.elapsed() >= keyframe_gap(&st, self.gap));
        if due {
            st.key_wanted = false;
            self.controls.request_keyframe();
        } else {
            st.key_wanted = true;
        }
    }

    fn ended_reason(&self) -> String {
        match &self.lock().phase {
            Phase::Closed(Some(why)) => why.clone(),
            _ => "the encoder hub ended".to_owned(),
        }
    }

    fn with_slot(&self, id: u64, f: impl FnOnce(&mut Slot)) {
        let mut st = self.lock();
        if let Some(slot) = st.slots.iter_mut().find(|s| s.id == id) {
            f(slot);
        }
        self.retarget(&mut st);
    }
}

/// What a subscriber can ask of the shared encoder from any thread (a publisher's event callback).
#[derive(Clone)]
pub struct SubscriberControls {
    inner: Arc<Inner>,
    id: u64,
    sharing: Sharing,
}

impl SubscriberControls {
    /// An IDR (a viewer's PLI or FIR); every subscriber sees it. The next encode when the last
    /// IDR is [`KEYFRAME_GAP`] old, else the first after the gap: requests inside it share one.
    pub fn request_keyframe(&self) {
        self.inner.request_keyframe();
    }

    /// Whether this subscriber's encoder feeds anyone else, or has while it was attached.
    pub fn sharing(&self) -> Sharing {
        self.sharing.clone()
    }

    /// This subscriber's bandwidth estimate: the encoder follows the highest of the subscribers',
    /// above the largest floor.
    pub fn set_bitrate(&self, bps: u64) {
        self.inner.with_slot(self.id, |slot| slot.estimate = Some(bps.max(1)));
    }
}

/// One subscriber's end of the hub; dropping it leaves (the last one out stops the encoder).
pub struct Subscription {
    inner: Arc<Inner>,
    id: u64,
    rx: Receiver<Arc<AccessUnit>>,
    config: EncoderConfig,
    shared: bool,
    dropped: Arc<AtomicU64>,
    sharing: Sharing,
}

impl Subscription {
    /// The next unit, waiting up to `timeout`.
    pub fn recv_timeout(&self, timeout: Duration) -> std::result::Result<Arc<AccessUnit>, RecvError> {
        self.rx.recv_timeout(timeout).map_err(|e| match e {
            RecvTimeoutError::Timeout => RecvError::Timeout,
            RecvTimeoutError::Disconnected => RecvError::Ended(self.inner.ended_reason()),
        })
    }

    /// The next unit if one is queued.
    pub fn try_recv(&self) -> std::result::Result<Arc<AccessUnit>, RecvError> {
        self.rx.try_recv().map_err(|e| match e {
            TryRecvError::Empty => RecvError::Timeout,
            TryRecvError::Disconnected => RecvError::Ended(self.inner.ended_reason()),
        })
    }

    /// A handle for requests from other threads.
    pub fn controls(&self) -> SubscriberControls {
        SubscriberControls { inner: self.inner.clone(), id: self.id, sharing: self.sharing.clone() }
    }

    pub fn request_keyframe(&self) {
        self.controls().request_keyframe();
    }

    pub fn set_bitrate(&self, bps: u64) {
        self.controls().set_bitrate(bps);
    }

    /// The configuration in force: the hub opener's fps and `max_size`.
    pub fn config(&self) -> &EncoderConfig {
        &self.config
    }

    /// Whether this subscriber joined an encoder that was already running for others.
    pub fn shared(&self) -> bool {
        self.shared
    }

    /// Whether its encoder has fed anyone else while it was attached (it joined, or another
    /// joined it); live, unlike [`Subscription::shared`].
    pub fn sharing(&self) -> Sharing {
        self.sharing.clone()
    }

    /// Units this subscriber lost: its queue was full, or it was waiting for an IDR.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.inner.leave(self.id);
    }
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription").field("hub", &self.inner.key).field("id", &self.id).field("shared", &self.shared).finish()
    }
}

/// What a consumer asks of the encoder it would share; `None`: takes what is in force.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Want {
    pub fps: Option<u32>,
    /// `Some(None)` is full size.
    pub max_size: Option<Option<u32>>,
}

/// Why a consumer can't share the encoder running for a device, and what it runs at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unshared {
    pub reason: String,
    pub fps: u32,
    pub max_size: Option<u32>,
}

/// A process's hubs, one per device.
#[derive(Default)]
pub struct Hubs {
    hubs: Mutex<HashMap<String, Hub>>,
    /// The gap the hubs it opens wait between requested IDRs; `None` is [`KEYFRAME_GAP`].
    keyframe_gap: Option<Duration>,
}

impl Hubs {
    pub fn new() -> Hubs {
        Hubs::default()
    }

    /// Hubs that wait `gap` (not [`KEYFRAME_GAP`]) between requested IDRs, so a test needn't
    /// wait out a second per request.
    pub fn with_keyframe_gap(gap: Duration) -> Hubs {
        Hubs { keyframe_gap: Some(gap), ..Hubs::default() }
    }

    /// This process's registry.
    pub fn process() -> Arc<Hubs> {
        static HUBS: OnceLock<Arc<Hubs>> = OnceLock::new();
        HUBS.get_or_init(|| Arc::new(Hubs::new())).clone()
    }

    /// Subscribes to the hub for `key`, opening it with what `open` makes when there is none
    /// running. A running hub whose fps or size differ from what `want` asks refuses: the
    /// consumer runs its own encoder.
    pub fn subscribe(
        &self,
        key: &str,
        want: &Want,
        config: SubscriberConfig,
        open: impl FnOnce() -> (EncoderConfig, Runner),
    ) -> Result<std::result::Result<Subscription, Unshared>> {
        let mut hubs = self.hubs.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(hub) = hubs.get(key).filter(|h| !h.is_closed()) {
            let base = hub.base_config();
            let (fps, max_size) = (base.fps, base.max_size);
            let size = |m: Option<u32>| m.map_or("full size".to_owned(), |m| format!("{m} px"));
            let reason = match (want.fps, want.max_size) {
                (Some(f), _) if f != fps => Some(format!("it asks for {f} fps and the encoder in use runs at {fps}")),
                (_, Some(m)) if m != max_size => Some(format!("it asks for {} and the encoder in use runs at {}", size(m), size(max_size))),
                _ => None,
            };
            if let Some(reason) = reason {
                return Ok(Err(Unshared { reason, fps, max_size }));
            }
            match hub.subscribe(config.clone()) {
                Ok(sub) => return Ok(Ok(sub)),
                // It closed between the check and the join: open a new one below.
                Err(_) if hub.is_closed() => {}
                Err(e) => return Err(e),
            }
        }
        let (encoder, runner) = open();
        let hub = Hub::open_with_gap(key, encoder, runner, self.keyframe_gap.unwrap_or(KEYFRAME_GAP));
        let sub = hub.subscribe(config)?;
        hubs.insert(key.to_owned(), hub);
        Ok(Ok(sub))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::sync::mpsc::{Sender, channel};
    use std::time::Instant;

    const WAIT: Duration = Duration::from_secs(5);
    const IDR: &[u8] = &[0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x34, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, 0, 0, 0, 1, 0x65, 0x88];

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    enum Tick {
        Frame,
        Fail(&'static str),
    }

    /// Frames when the test says so, each captured `step` after the last (so presentation times
    /// are the test's to choose); sets `gone` when dropped.
    struct TickSource {
        rx: Receiver<Tick>,
        base: Option<Instant>,
        step: Duration,
        n: u32,
        newest: Option<u32>,
        captured: Option<Instant>,
        gone: Arc<AtomicBool>,
    }

    impl Source for TickSource {
        type Picture = u32;

        fn wait(&mut self, deadline: Instant) -> Result<Option<Instant>> {
            match self.rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Tick::Frame) => {
                    let base = *self.base.get_or_insert_with(Instant::now);
                    self.n += 1;
                    self.newest = Some(self.n);
                    self.captured = Some(base + self.step * self.n);
                    Ok(Some(Instant::now()))
                }
                Ok(Tick::Fail(why)) => Err(Error::Source(why.into())),
                Err(RecvTimeoutError::Timeout) => Ok(None),
                Err(RecvTimeoutError::Disconnected) => Err(Error::Source("the test is over".into())),
            }
        }

        fn picture(&mut self) -> Result<Option<&u32>> {
            Ok(self.newest.as_ref())
        }

        fn take_captured(&mut self) -> Option<Instant> {
            self.captured.take()
        }
    }

    impl Drop for TickSource {
        fn drop(&mut self) {
            self.gone.store(true, Ordering::SeqCst);
        }
    }

    struct CountingEncoder {
        encodes: Arc<AtomicUsize>,
        bitrates: Arc<Mutex<Vec<u64>>>,
    }

    impl Encoder<u32> for CountingEncoder {
        fn encode(&mut self, picture: &u32, pts: Duration, keyframe: bool) -> Result<Vec<AccessUnit>> {
            self.encodes.fetch_add(1, Ordering::SeqCst);
            let data = if keyframe { IDR.to_vec() } else { vec![0, 0, 0, 1, 0x41, *picture as u8] };
            Ok(vec![AccessUnit { data, pts, keyframe, heartbeat: false, encode_time: Duration::ZERO }])
        }

        fn set_bitrate(&mut self, bps: u64) -> Result<()> {
            self.bitrates.lock().expect("bitrates").push(bps);
            Ok(())
        }
    }

    struct Rig {
        hub: Hub,
        ticks: Sender<Tick>,
        gone: Arc<AtomicBool>,
        encodes: Arc<AtomicUsize>,
        bitrates: Arc<Mutex<Vec<u64>>>,
        opened_with: Arc<Mutex<Vec<EncoderConfig>>>,
    }

    impl Rig {
        fn frame(&self) {
            self.ticks.send(Tick::Frame).expect("the loop is running");
        }

        /// A frame, and the unit it produces on `sub`.
        fn step(&self, sub: &Subscription) -> Arc<AccessUnit> {
            self.frame();
            sub.recv_timeout(WAIT).expect("a unit")
        }

        fn bitrates(&self) -> Vec<u64> {
            self.bitrates.lock().expect("bitrates").clone()
        }

        /// Waits until the encoder was last retargeted to `bps`.
        fn await_bitrate(&self, bps: u64) {
            let end = Instant::now() + WAIT;
            while self.bitrates().last() != Some(&bps) {
                assert!(Instant::now() < end, "the encoder never got {bps}: {:?}", self.bitrates());
                std::thread::sleep(ms(5));
            }
        }
    }

    fn config() -> EncoderConfig {
        EncoderConfig { fps: 240, keyframe_interval: Duration::from_secs(60), ..EncoderConfig::default() }
    }

    fn rig_with(config: EncoderConfig, step: Duration) -> Rig {
        let (ticks, rx) = channel();
        let gone = Arc::new(AtomicBool::new(false));
        let encodes = Arc::new(AtomicUsize::new(0));
        let bitrates = Arc::new(Mutex::new(Vec::new()));
        let opened_with = Arc::new(Mutex::new(Vec::new()));
        let (g, e, b, o) = (gone.clone(), encodes.clone(), bitrates.clone(), opened_with.clone());
        let hub = Hub::open(
            "device-1",
            config,
            None,
            move |c| {
                o.lock().expect("opened").push(c.clone());
                Ok(TickSource { rx, base: None, step, n: 0, newest: None, captured: None, gone: g })
            },
            move |_| Ok(CountingEncoder { encodes: e, bitrates: b }),
        );
        Rig { hub, ticks, gone, encodes, bitrates, opened_with }
    }

    fn rig() -> Rig {
        rig_with(config(), ms(40))
    }

    fn drain(sub: &Subscription) -> Vec<Arc<AccessUnit>> {
        let mut out = Vec::new();
        while let Ok(u) = sub.recv_timeout(ms(200)) {
            out.push(u);
        }
        out
    }

    #[test]
    fn two_subscribers_see_the_same_units_in_order_with_one_encode_per_frame() {
        let rig = rig();
        let a = rig.hub.subscribe(SubscriberConfig::default()).expect("a");
        let b = rig.hub.subscribe(SubscriberConfig::default()).expect("b");
        assert!(!a.shared() && b.shared());
        // One frame at a time: frames faster than the fps cap would be thinned.
        let (mut ua, mut ub) = (Vec::new(), Vec::new());
        for _ in 0..6 {
            rig.frame();
            ua.push(a.recv_timeout(WAIT).expect("a unit"));
            ub.push(b.recv_timeout(WAIT).expect("a unit"));
        }
        assert_eq!(ua.len(), 6, "{ua:?}");
        assert_eq!(rig.encodes.load(Ordering::SeqCst), 6, "one encode per frame, whoever is attached");
        assert!(ua.iter().zip(&ub).all(|(x, y)| Arc::ptr_eq(x, y)), "the same units, not copies");
        assert!(ua.windows(2).all(|w| w[1].pts > w[0].pts), "in order");
        assert!(ua[0].keyframe && ua[1..].iter().all(|u| !u.keyframe));
    }

    #[test]
    fn a_late_subscriber_starts_at_an_idr_with_its_parameter_sets() {
        let rig = rig();
        let a = rig.hub.subscribe(SubscriberConfig::default()).expect("a");
        for _ in 0..3 {
            rig.step(&a);
        }
        let b = rig.hub.subscribe(SubscriberConfig::default()).expect("b");
        // No new frame: the last one is re-encoded as an IDR for it.
        let first = b.recv_timeout(WAIT).expect("an IDR on a static screen");
        assert!(first.keyframe && first.data.starts_with(&[0, 0, 0, 1, 0x67]), "SPS first: {:?}", first.data);
        let next = rig.step(&b);
        assert!(!next.keyframe);
        assert_eq!(b.dropped(), 0);
        // `a` saw the same IDR and the frame after it.
        let seen = drain(&a);
        assert!(seen.iter().any(|u| Arc::ptr_eq(u, &first)));
    }

    #[test]
    fn a_slow_subscriber_does_not_slow_the_other_and_recovers_at_an_idr() {
        let rig = rig();
        let fast = rig.hub.subscribe(SubscriberConfig { queue: 64, ..SubscriberConfig::default() }).expect("fast");
        let slow = rig.hub.subscribe(SubscriberConfig { queue: 2, ..SubscriberConfig::default() }).expect("slow");
        let started = Instant::now();
        let got: Vec<_> = (0..12).map(|_| rig.step(&fast)).collect();
        assert!(started.elapsed() < WAIT, "the fast one was never held up");
        assert!(got.windows(2).all(|w| w[1].pts > w[0].pts));
        assert!(slow.dropped() > 0, "its queue overflowed");
        // What it kept is the start of the stream; then it waits for an IDR, asked for once.
        let kept = drain(&slow);
        assert_eq!(kept.len(), 2, "{kept:?}");
        assert!(kept[0].keyframe);
        let encodes = rig.encodes.load(Ordering::SeqCst);
        assert!((12..=14).contains(&encodes), "12 frames and at most an IDR re-encode or two, not a storm of IDRs: {encodes}");
        // Now it keeps up: the IDR it asked for comes, and the units after it follow.
        let mut first = None;
        for _ in 0..40 {
            let unit = rig.step(&fast);
            if let Ok(u) = slow.recv_timeout(ms(20)) {
                first = Some((u, unit));
                break;
            }
        }
        let (first, _) = first.expect("the slow subscriber is served again");
        assert!(first.keyframe, "it picks the stream up at an IDR");
        assert!(!rig.step(&slow).keyframe);
    }

    #[test]
    fn the_keyframe_interval_is_the_minimum_asked_and_returns_when_the_short_one_leaves() {
        let rig = rig_with(config(), ms(400));
        let long = rig
            .hub
            .subscribe(SubscriberConfig { keyframe_interval: Duration::from_secs(60), ..SubscriberConfig::default() })
            .expect("long");
        assert_eq!(rig.hub.keyframe_interval(), Duration::from_secs(60));
        let short = rig
            .hub
            .subscribe(SubscriberConfig { keyframe_interval: Duration::from_secs(1), ..SubscriberConfig::default() })
            .expect("short");
        assert_eq!(rig.hub.keyframe_interval(), Duration::from_secs(1));
        let keys = (0..12).filter(|_| rig.step(&long).keyframe).count();
        assert!(keys >= 3, "an IDR about every second of a 4.8 s stream, got {keys}");
        drop(short);
        assert_eq!(rig.hub.keyframe_interval(), Duration::from_secs(60), "back to the larger");
        // An IDR already asked for still comes.
        for _ in 0..3 {
            rig.step(&long);
        }
        assert_eq!((0..12).filter(|_| rig.step(&long).keyframe).count(), 0, "no more IDRs but the 60 s ones");
    }

    #[test]
    fn the_encoder_opens_at_the_first_subscribers_interval_and_floor() {
        let rig = rig();
        let sub = rig
            .hub
            .subscribe(SubscriberConfig {
                keyframe_interval: Duration::from_secs(1),
                bitrate_floor: 6_000_000,
                ..SubscriberConfig::default()
            })
            .expect("sub");
        rig.step(&sub);
        let opened = rig.opened_with.lock().expect("opened").clone();
        assert_eq!(opened.len(), 1, "one source");
        assert_eq!((opened[0].keyframe_interval, opened[0].bitrate_bps, opened[0].fps), (Duration::from_secs(1), 6_000_000, 240));
        assert_eq!(sub.config().keyframe_interval, Duration::from_secs(1));
    }

    #[test]
    fn the_bitrate_follows_the_highest_estimate_and_never_goes_under_the_largest_floor() {
        let rig = rig();
        let rec = rig.hub.subscribe(SubscriberConfig { bitrate_floor: 1_000_000, ..SubscriberConfig::default() }).expect("rec");
        let viewer = rig.hub.subscribe(SubscriberConfig::default()).expect("viewer");
        viewer.set_bitrate(300_000);
        rig.step(&rec);
        rig.await_bitrate(1_000_000);
        viewer.set_bitrate(2_000_000);
        rig.step(&rec);
        rig.await_bitrate(2_000_000);
        // A second viewer on a slower link doesn't pull it down: the highest estimate wins.
        let slow = rig.hub.subscribe(SubscriberConfig::default()).expect("slow");
        slow.set_bitrate(500_000);
        rig.step(&rec);
        assert_eq!(rig.bitrates().last(), Some(&2_000_000));
        // The fast viewer leaves: the next highest, still over the floor.
        drop(viewer);
        rig.step(&rec);
        rig.await_bitrate(1_000_000);
        // Nobody asked for less than the floor reaches the encoder.
        assert!(rig.bitrates().iter().all(|&b| b >= 1_000_000), "{:?}", rig.bitrates());
    }

    #[test]
    fn the_last_subscriber_out_stops_the_loop_and_the_source() {
        let rig = rig();
        let a = rig.hub.subscribe(SubscriberConfig::default()).expect("a");
        let b = rig.hub.subscribe(SubscriberConfig::default()).expect("b");
        rig.step(&a);
        drop(a);
        assert!(!rig.gone.load(Ordering::SeqCst) && !rig.hub.is_closed(), "b still needs it");
        rig.step(&b);
        drop(b);
        assert!(rig.gone.load(Ordering::SeqCst), "the thread is joined and the source dropped");
        assert!(rig.hub.is_closed());
        assert!(rig.hub.subscribe(SubscriberConfig::default()).is_err(), "a hub is not restarted");
    }

    #[test]
    fn a_source_error_ends_every_subscription_with_the_error() {
        let rig = rig();
        let a = rig.hub.subscribe(SubscriberConfig::default()).expect("a");
        let b = rig.hub.subscribe(SubscriberConfig::default()).expect("b");
        rig.step(&a);
        rig.ticks.send(Tick::Fail("the device went away")).expect("running");
        for sub in [&a, &b] {
            let end = loop {
                match sub.recv_timeout(WAIT) {
                    Ok(_) => {}
                    Err(e) => break e,
                }
            };
            assert_eq!(end, RecvError::Ended("frame source: the device went away".into()));
        }
        assert!(rig.hub.is_closed());
    }

    #[test]
    fn a_failing_factory_ends_the_subscription_with_its_error() {
        let hub = Hub::open(
            "device-2",
            config(),
            None,
            |_| -> Result<TickSource> { Err(Error::Source("no display socket".into())) },
            |_| Ok(CountingEncoder { encodes: Arc::default(), bitrates: Arc::default() }),
        );
        let sub = hub.subscribe(SubscriberConfig::default()).expect("subscribed");
        assert_eq!(sub.recv_timeout(WAIT), Err(RecvError::Ended("frame source: no display socket".into())));
    }

    /// Like VideoToolbox: an IDR when asked, and on its own once `interval` of presentation time
    /// has passed since the last one (forced ones count); counts the IDRs it makes.
    struct GopEncoder {
        interval: Duration,
        last_key: Option<Duration>,
        keys: Arc<AtomicUsize>,
    }

    impl Encoder<u32> for GopEncoder {
        fn encode(&mut self, picture: &u32, pts: Duration, keyframe: bool) -> Result<Vec<AccessUnit>> {
            let keyframe = keyframe || self.last_key.is_none_or(|k| pts.saturating_sub(k) >= self.interval);
            if keyframe {
                self.last_key = Some(pts);
                self.keys.fetch_add(1, Ordering::SeqCst);
            }
            let data = if keyframe { IDR.to_vec() } else { vec![0, 0, 0, 1, 0x41, *picture as u8] };
            Ok(vec![AccessUnit { data, pts, keyframe, heartbeat: false, encode_time: Duration::ZERO }])
        }

        fn set_bitrate(&mut self, _: u64) -> Result<()> {
            Ok(())
        }
    }

    /// A hub whose encoder keeps a 1 s GOP of its own, frames every `step`; the IDRs it made.
    fn gop_rig(step: Duration) -> (Hub, Sender<Tick>, Arc<AtomicUsize>) {
        let (ticks, rx) = channel();
        let keys = Arc::new(AtomicUsize::new(0));
        let k = keys.clone();
        let config = EncoderConfig { fps: 240, keyframe_interval: Duration::from_secs(1), ..EncoderConfig::default() };
        let hub = Hub::open(
            "device-gop",
            config,
            None,
            move |_| Ok(TickSource { rx, base: None, step, n: 0, newest: None, captured: None, gone: Arc::default() }),
            |c| Ok(GopEncoder { interval: c.keyframe_interval, last_key: None, keys: k }),
        );
        (hub, ticks, keys)
    }

    /// Takes units off `sub` until the one with presentation time `pts` or later (later IDRs a
    /// request re-encoded may come first).
    fn until(sub: &Subscription, pts: Duration) {
        while sub.recv_timeout(WAIT).expect("a unit").pts < pts {}
    }

    #[test]
    fn a_ring_and_two_viewers_asking_for_keyframes_get_about_one_idr_a_second() {
        // #1814: a ring opens the hub at a 1 s GOP; two WHIP streams (2 s) join, and each one's
        // viewer asks for a keyframe every half second for 3 s (a publisher's throttle at the
        // start), then every 2 s (MediaMTX's periodic PLI), out of phase with the other.
        let step = ms(100);
        let (hub, ticks, keys) = gop_rig(step);
        let ring =
            hub.subscribe(SubscriberConfig { keyframe_interval: Duration::from_secs(1), ..SubscriberConfig::default() }).expect("ring");
        let stream = SubscriberConfig { keyframe_interval: Duration::from_secs(2), ..SubscriberConfig::default() };
        let frame = |n: u32| {
            ticks.send(Tick::Frame).expect("running");
            until(&ring, step * n);
        };
        for n in 1..=10 {
            frame(n);
        }
        let before = keys.load(Ordering::SeqCst);
        let a = hub.subscribe(stream.clone()).expect("a");
        frame(11);
        let b = hub.subscribe(stream).expect("b");
        let (va, vb) = (a.controls(), b.controls());
        let mut after_burst = 0;
        for n in 12..=140 {
            let t = n - 12; // tenths of a second since the joins
            let every = if t < 30 { 5 } else { 20 };
            if t % every == 0 {
                va.request_keyframe();
            }
            if (t + every / 2) % every == 0 {
                vb.request_keyframe();
            }
            frame(n);
            if t == 40 {
                after_burst = keys.load(Ordering::SeqCst);
            }
        }
        drop((a, b));
        let burst = after_burst - before;
        let steady = keys.load(Ordering::SeqCst) - after_burst;
        // 4.1 s with two joins: the joins' IDRs and about one a second; no IDR on 3 in 4 frames.
        assert!(burst <= 2 + 5, "{burst} IDRs in the 4 s after two joins");
        // 8.8 s of steady state: the encoder's own 1 s GOP absorbs the viewers' requests.
        assert!(steady <= 10, "{steady} IDRs in 8.8 s with a 1 s GOP");
    }

    #[test]
    fn requests_inside_the_gap_wait_for_one_idr_at_its_end_and_a_join_does_not_wait() {
        let step = ms(100);
        let (hub, ticks, keys) = gop_rig(step);
        // The encoder's own IDRs come a second apart; a requested one would come in between.
        let sub =
            hub.subscribe(SubscriberConfig { keyframe_interval: Duration::from_secs(1), ..SubscriberConfig::default() }).expect("sub");
        let frame = |n: u32| -> bool {
            ticks.send(Tick::Frame).expect("running");
            let mut key = false;
            loop {
                let u = sub.recv_timeout(WAIT).expect("a unit");
                key |= u.keyframe;
                if u.pts >= step * n {
                    break key;
                }
            }
        };
        assert!(frame(1), "the first picture is an IDR");
        let viewer = sub.controls();
        // Two viewers' requests 200 ms after it: nothing until the gap is over, then one IDR.
        frame(2);
        frame(3);
        viewer.request_keyframe();
        viewer.request_keyframe();
        let keys_at: Vec<u32> = (4..=10).filter(|&n| frame(n)).collect();
        assert!(keys_at.is_empty(), "no IDR inside the gap: {keys_at:?}");
        assert!(frame(11), "the IDR at the gap's end (the encoder's own here) serves both");
        assert_eq!(keys.load(Ordering::SeqCst), 2);
        // A join right after an IDR still gets one at once, on a static screen.
        let late = hub.subscribe(SubscriberConfig::default()).expect("late");
        assert!(late.recv_timeout(WAIT).expect("an IDR").keyframe, "a join is not held to the gap");
        assert!(sub.sharing().is_shared() && late.sharing().is_shared(), "both see the encoder shared");
    }

    #[test]
    fn hubs_open_hubs_with_the_gap_they_were_given_and_the_real_one_by_default() {
        let gap_of = |hubs: &Hubs| {
            let rig = rig();
            let shared = hubs.subscribe("dev", &Want::default(), SubscriberConfig::default(), || runner_for(&rig)).expect("subscribe");
            let Ok(_sub) = shared else { panic!("the hub is shared") };
            let hubs = hubs.hubs.lock().expect("hubs");
            hubs.get("dev").expect("hub").inner.gap
        };
        assert_eq!(gap_of(&Hubs::new()), KEYFRAME_GAP);
        assert_eq!(gap_of(&Hubs::with_keyframe_gap(ms(100))), ms(100));
    }

    #[test]
    fn sharing_turns_true_for_the_opener_when_a_second_subscriber_joins() {
        let rig = rig();
        let opener = rig.hub.subscribe(SubscriberConfig::default()).expect("opener");
        let watch = opener.controls().sharing();
        assert!(!opener.shared() && !watch.is_shared());
        let joined = rig.hub.subscribe(SubscriberConfig::default()).expect("joined");
        assert!(watch.is_shared() && opener.sharing().is_shared(), "the opener's encoder now feeds another");
        assert!(!opener.shared(), "it still opened it");
        drop(joined);
        assert!(watch.is_shared(), "it fed another while attached");
    }

    fn runner_for(rig: &Rig) -> (EncoderConfig, Runner) {
        let _ = rig;
        let runner: Runner = Box::new(|_, controls, sink| {
            let unit =
                AccessUnit { data: IDR.to_vec(), pts: Duration::ZERO, keyframe: true, heartbeat: false, encode_time: Duration::ZERO };
            sink(unit).map_err(|e| e.to_string())?;
            while !controls.stopped() {
                std::thread::sleep(ms(2));
            }
            Ok(())
        });
        (EncoderConfig { fps: 30, max_size: Some(1280), ..EncoderConfig::default() }, runner)
    }

    #[test]
    fn the_registry_shares_a_compatible_request_and_refuses_one_that_asks_for_other_sizes() {
        let rig = rig();
        let hubs = Hubs::new();
        let first = hubs
            .subscribe("d", &Want { fps: Some(30), max_size: Some(Some(1280)) }, SubscriberConfig::default(), || runner_for(&rig))
            .expect("opened")
            .expect("the opener");
        assert!(!first.shared());
        // Omitting fps and size joins; so does asking for what is in force.
        let joined = hubs.subscribe("d", &Want::default(), SubscriberConfig::default(), || panic!("no second encoder")).expect("ok");
        let joined = joined.expect("shared");
        assert!(joined.shared());
        assert_eq!((joined.config().fps, joined.config().max_size), (30, Some(1280)));
        let same = hubs
            .subscribe("d", &Want { fps: Some(30), max_size: Some(Some(1280)) }, SubscriberConfig::default(), || panic!("no"))
            .expect("ok");
        assert!(same.is_ok());
        // Full size against a 1280 hub: its own encoder.
        let full =
            hubs.subscribe("d", &Want { fps: None, max_size: Some(None) }, SubscriberConfig::default(), || panic!("no")).expect("ok");
        let refused = full.expect_err("not shared");
        assert_eq!((refused.fps, refused.max_size), (30, Some(1280)));
        assert!(refused.reason.contains("full size") && refused.reason.contains("1280"), "{}", refused.reason);
        let fps = hubs.subscribe("d", &Want { fps: Some(60), max_size: None }, SubscriberConfig::default(), || panic!("no")).expect("ok");
        assert!(fps.expect_err("not shared").reason.contains("60 fps"));
        // Another device has its own.
        let other = hubs.subscribe("e", &Want::default(), SubscriberConfig::default(), || runner_for(&rig)).expect("ok").expect("opener");
        assert!(!other.shared());
    }

    #[test]
    fn the_registry_opens_a_new_hub_once_the_old_one_is_over() {
        let rig = rig();
        let hubs = Hubs::new();
        let first = hubs.subscribe("d", &Want::default(), SubscriberConfig::default(), || runner_for(&rig)).expect("ok").expect("opener");
        drop(first);
        let second = hubs.subscribe("d", &Want::default(), SubscriberConfig::default(), || runner_for(&rig)).expect("ok").expect("opener");
        assert!(!second.shared(), "a new encoder, not a closed one");
        assert!(second.recv_timeout(WAIT).expect("a unit").keyframe);
    }
}
