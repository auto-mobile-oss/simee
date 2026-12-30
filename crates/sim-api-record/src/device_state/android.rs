//! An Android foldable's state while it is recorded (#6295): the hinge, the posture and the lit
//! screen from the emulator's console, the rotation, and whether the screen is on or locked.
//! A device without a hinge has no source: its recording asks it nothing.
//!
//! | | native | stock |
//! |---|---|---|
//! | hinge | emu's `fold status`, over one console connection | `adb emu sensor get hinge-angle0`; posture and lit screen by the AVD's own hinge ranges |
//! | rotation | emu's `rotation` | `dumpsys window` |
//! | screen | `dumpsys power` and `window policy` over simee's adb client | the same over the `adb` binary |
//!
//! Native is tried first. The stock path is for an emulator that has no `fold status` (the stock
//! one, an older emu). It sees a move later ([`Link::rest`]), and says the other screen shows as soon
//! as the hinge passes, where emu says it once the guest has drawn there.
//!
//! **At rest** the console is asked a few times a second and the guest nothing: what `dumpsys` says
//! is read again only after the guest logged a change of it (its `events` log, which one waiting
//! `logcat` reads).
//!
//! **A jump or a ramp.** `fold` moves emu's hinge in one step; only a caller that moves it bit by bit
//! makes a ramp. One changed angle looks the same in both, so it is held back until the next change
//! (a ramp, which began at the reading before) or [`REST`] without one (a jump): [`Motion`].

use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use sim_android::Android;
use sim_android::apps::Adb;
use sim_android::console::Session;
use sim_android::logcat::LogcatHandle;
use sim_core::error_detail;
use sim_core::fold::{FoldState, Hinge, StockPosture};
use sim_core::foreground::Foreground;
use sim_recording::recording::device_state::{Display, Posture, Screen, Src, State};

use super::{Readings, Source};
use crate::stream::Target;

/// The hinge rests once its angle has stayed the same this long.
const REST: Duration = Duration::from_millis(500);
/// How long after a change the hinge is still asked for often: a caller's next step may follow.
const ALERT: Duration = Duration::from_secs(2);
/// How long the first reading waits for the guest to say whether its screen is on.
const FIRST: Duration = Duration::from_secs(1);
/// Between two tries to reach a device that went away.
const RETRY: Duration = Duration::from_secs(2);
/// How long after the last logged change `dumpsys` is read once more: the guest logs some changes
/// before it has made them.
const CONFIRM: Duration = Duration::from_millis(700);
/// How long a stop waits for the threads, within the second a recording gives it. One stuck in a call
/// ends by itself when that times out.
const STOP_WAIT: Duration = Duration::from_millis(700);

/// What the guest logs when its screen goes on or off or its lock screen comes or goes.
const SCREEN_TAGS: &str = "screen_toggled power_screen_state wm_set_keyguard_shown";

/// The guest's log of `tags`, a line for each. A `logcat` whose reader has gone waits on until it has
/// something to write, maybe for days: the line every 30 s finds that out and ends it.
fn log_command(tags: &str) -> String {
    format!("trap '' PIPE; logcat -b events -v brief -T 1 -s {tags} & while echo ----- 2>/dev/null; do sleep 30; done; kill $!")
}

/// Which way a device is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Path {
    /// Native, else stock.
    Auto,
    /// Stock alone, to compare the two on one device.
    #[cfg_attr(not(test), expect(dead_code, reason = "a recording takes no choice of path"))]
    Stock,
}

/// The reader of `target`'s state; `None` for a device without a hinge.
pub(super) fn source(target: &Target, into: Readings) -> Result<Option<Source>, String> {
    source_on(Android::from_env(), target, into, Path::Auto)
}

fn source_on(android: Android, target: &Target, into: Readings, path: Path) -> Result<Option<Source>, String> {
    // Only the AVD's files are read here. One that can't be found has no hinge to ask for either.
    let avd = android.avd_device(&target.udid).ok().and_then(|d| d.avd);
    let Some(hinge) = avd.and_then(|avd| Hinge::from_config(|k| avd.get(k).map(str::to_owned))) else {
        return Ok(None);
    };
    into.hinge_range(f64::from(hinge.range.0), f64::from(hinge.range.1));
    let shared = Arc::new(Shared::default());
    let (tell, told) = channel();
    // Held by both threads: it closes when the last one ends.
    let (alive, ended) = channel::<()>();
    let device = target.udid.clone();
    let follower = Follower { android: android.clone(), device: device.clone(), path, shared: shared.clone(), tell: tell.clone() };
    let reader = Reader {
        android,
        device,
        path,
        hinge,
        into: into.clone(),
        shared: shared.clone(),
        told,
        guest: None,
        motion: Motion::default(),
        changed: None,
    };
    let spawn = |name: &str, run: Box<dyn FnOnce() + Send>| {
        let spawned = std::thread::Builder::new().name(name.into()).spawn(run);
        spawned.map(drop).map_err(|e| format!("{name}: {e}"))
    };
    let held = alive.clone();
    let read = move || {
        reader.run();
        drop(held);
    };
    spawn("simee-hinge", Box::new(read))?;
    let stop = move || {
        shared.stop();
        let _ = tell.send(Told::Stop);
        if ended.recv_timeout(STOP_WAIT) == Err(RecvTimeoutError::Timeout) && !shared.read_all.load(Ordering::SeqCst) {
            // Stuck in a call the device doesn't answer.
            into.gap(shared.asked.load(Ordering::SeqCst));
        }
    };
    let follow = move || {
        follower.run();
        drop(alive);
    };
    if let Err(e) = spawn("simee-screen-state", Box::new(follow)) {
        stop();
        return Err(e);
    }
    Ok(Some(Source { name: "console".into(), stop: Box::new(stop) }))
}

/// What the two threads and the stop share.
#[derive(Default)]
struct Shared {
    stopping: Mutex<Stopping>,
    wake: Condvar,
    /// When the hinge was last asked for, on the host's monotonic clock.
    asked: AtomicU64,
    /// The reader has pushed all it will.
    read_all: AtomicBool,
}

#[derive(Default)]
struct Stopping {
    yes: bool,
    /// The guest's log being read, which the stop ends.
    log: Option<LogcatHandle>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Stopping> {
        self.stopping.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stop(&self) {
        let log = {
            let mut s = self.lock();
            s.yes = true;
            s.log.take()
        };
        self.wake.notify_all();
        if let Some(log) = log {
            log.stop();
        }
    }

    /// Whether the source is being stopped, waiting up to `limit` for it.
    fn stops_within(&self, limit: Duration) -> bool {
        let waited = self.wake.wait_timeout_while(self.lock(), limit, |s| !s.yes);
        waited.unwrap_or_else(PoisonError::into_inner).0.yes
    }

    /// Leaves `log` for the stop to end. False when the stop has been: the caller ends it.
    fn keep(&self, log: &LogcatHandle) -> bool {
        let mut s = self.lock();
        if !s.yes {
            s.log = Some(log.clone());
        }
        !s.yes
    }
}

enum Told {
    /// The guest was so at this time.
    Guest(u64, Guest),
    Stop,
}

/// What the guest itself says; a field it doesn't say is `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Guest {
    screen: Option<Screen>,
    /// Used on the stock path alone: emu says it on its console.
    rotation: Option<u16>,
}

impl From<Foreground> for Guest {
    fn from(f: Foreground) -> Guest {
        let screen = match (f.screen_on, f.locked) {
            (Some(true), Some(true)) => Some(Screen::Locked),
            (Some(true), _) => Some(Screen::On),
            (Some(false), _) => Some(Screen::Off),
            (None, _) => None,
        };
        Guest { screen, rotation: f.rotation.and_then(|r| u16::try_from(r).ok()) }
    }
}

/// Reads the guest's own state once, then after each change its `events` log shows.
struct Follower {
    android: Android,
    device: String,
    path: Path,
    shared: Arc<Shared>,
    tell: Sender<Told>,
}

impl Follower {
    fn run(&self) {
        loop {
            // The log ends with the emulator, with adb's server, or never began.
            let _ = self.follow();
            if self.shared.stops_within(RETRY) {
                return;
            }
        }
    }

    fn adb(&self) -> Result<(Adb, bool), String> {
        let device = self.android.avd_device(&self.device)?;
        let native = self.path == Path::Auto && device.running.as_ref().is_some_and(|r| r.simee);
        let adb = if native { device.adb(&self.android) } else { device.adb_stock(&self.android) };
        Ok((adb?, native))
    }

    fn follow(&self) -> Result<(), String> {
        let (adb, native) = self.adb()?;
        // A turned display is a configuration change; emu tells its console of it.
        let turns = if native { "" } else { " configuration_changed" };
        // The log first: what changes while the first reading is made is read again.
        let log = adb.shell_stream(&log_command(&format!("{SCREEN_TAGS}{turns}")))?;
        if !self.shared.keep(&log.handle) {
            log.handle.stop();
            return Ok(());
        }
        let (line, lines) = channel();
        let reader = log.reader;
        std::thread::Builder::new().name("simee-screen-log".into()).spawn(move || arrivals(reader, &line)).map_err(|e| e.to_string())?;
        self.read(&adb, sim_hostclock::mono_ns());
        while let Ok(at) = lines.recv() {
            let mut at = lines.try_iter().last().unwrap_or(at);
            loop {
                self.read(&adb, at);
                match lines.recv_timeout(CONFIRM) {
                    Ok(next) => at = lines.try_iter().last().unwrap_or(next),
                    Err(_) => break,
                }
            }
            self.read(&adb, sim_hostclock::mono_ns());
        }
        // The log is gone, and with it what would say of a change; a stop ends it too.
        if !self.shared.stops_within(Duration::ZERO) {
            let _ = self.tell.send(Told::Guest(sim_hostclock::mono_ns(), Guest::default()));
        }
        Ok(())
    }

    fn read(&self, adb: &Adb, at: u64) {
        if !self.shared.stops_within(Duration::ZERO) {
            let _ = self.tell.send(Told::Guest(at, adb.foreground().map(Guest::from).unwrap_or_default()));
        }
    }
}

/// Says when each line of `log` came, until it ends or nobody listens.
fn arrivals(log: impl Read, line: &Sender<u64>) {
    let mut log = BufReader::new(log);
    let mut buf = Vec::new();
    while log.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
        // `--------- beginning of events` is logcat's own, `-----` [`log_command`]'s.
        if !buf.starts_with(b"-----") && line.send(sim_hostclock::mono_ns()).is_err() {
            return;
        }
        buf.clear();
    }
}

/// How the hinge is asked.
enum Link {
    Console(Session),
    Adb(Box<Adb>),
}

impl Link {
    /// Between two readings of a hinge at rest: a ramp's start is known this well.
    fn rest(&self) -> Duration {
        match self {
            Link::Console(_) => Duration::from_millis(250),
            // A process for each.
            Link::Adb(_) => Duration::from_secs(2),
        }
    }

    /// Between two readings of one that moves: the track holds ten a second.
    fn moving(&self) -> Duration {
        match self {
            Link::Console(_) => Duration::from_millis(100),
            Link::Adb(_) => Duration::from_millis(200),
        }
    }
}

/// How long one `adb emu` may take.
const ADB_LIMIT: Duration = Duration::from_secs(5);

/// Whether the console's connection broke, rather than the console refusing a command.
fn broke(error: &str) -> bool {
    error_detail::prefix(error).is_some()
}

struct Reader {
    android: Android,
    device: String,
    path: Path,
    hinge: Hinge,
    into: Readings,
    shared: Arc<Shared>,
    told: Receiver<Told>,
    /// What the guest said last; `None` until it did.
    guest: Option<Guest>,
    motion: Motion,
    /// When the hinge or the lit screen last changed.
    changed: Option<Instant>,
}

impl Reader {
    fn run(mut self) {
        let mut gone = false;
        loop {
            let since = sim_hostclock::mono_ns();
            let ended = match self.connect() {
                Ok(link) => self.poll(link, &mut gone),
                Err(_) => Some(since),
            };
            let Some(at) = ended else { break };
            // Once for each time it goes away.
            if !std::mem::replace(&mut gone, true) {
                self.push_held();
                self.into.gap(at);
                self.motion = Motion::default();
            }
            if self.stopped_within(RETRY) {
                break;
            }
        }
        self.push_held();
        self.shared.read_all.store(true, Ordering::SeqCst);
    }

    fn connect(&self) -> Result<Link, String> {
        let device = self.android.avd_device(&self.device)?;
        let running = device.running.as_ref().ok_or("it isn't running")?;
        if self.path == Path::Auto && running.simee {
            let mut console = Session::open(running.console_port)?;
            match console.command("fold status") {
                Ok(lines) if FoldState::parse(&lines).is_some() => return Ok(Link::Console(console)),
                Err(e) if broke(&e) => return Err(e),
                // An emu from before `fold status`.
                _ => {}
            }
        }
        device.adb_stock(&self.android).map(|adb| Link::Adb(Box::new(adb)))
    }

    /// Reads until the stop (`None`) or until the device can't be read: since when.
    fn poll(&mut self, mut link: Link, gone: &mut bool) -> Option<u64> {
        let first = Instant::now() + FIRST;
        while self.guest.is_none() && Instant::now() < first {
            if self.stopped_within(first.saturating_duration_since(Instant::now())) {
                return None;
            }
        }
        loop {
            let asked = sim_hostclock::mono_ns();
            self.shared.asked.store(asked, Ordering::SeqCst);
            let Ok(state) = self.read(&mut link) else { return Some(asked) };
            let at = asked.midpoint(sim_hostclock::mono_ns());
            *gone = false;
            let last = self.motion.last.as_ref().map(|(_, s)| s);
            if last.is_some_and(|l| (l.angle, l.display) != (state.angle, state.display)) {
                self.changed = Some(Instant::now());
            }
            self.motion.read(at, state, |t, s| self.into.push(t, s));
            let alert = self.changed.is_some_and(|at| at.elapsed() < ALERT);
            let next = Instant::now() + if alert { link.moving() } else { link.rest() };
            loop {
                match self.told.recv_timeout(next.saturating_duration_since(Instant::now())) {
                    Ok(Told::Guest(at, guest)) => {
                        self.guest = Some(guest);
                        let rotates = matches!(link, Link::Adb(_));
                        self.motion.guest(at, guest, rotates, |t, s| self.into.push(t, s));
                    }
                    Err(RecvTimeoutError::Timeout) => break,
                    Ok(Told::Stop) | Err(RecvTimeoutError::Disconnected) => return None,
                }
            }
        }
    }

    /// Takes in what the guest says for up to `limit`, but returns at the first of it. True for the stop.
    fn stopped_within(&mut self, limit: Duration) -> bool {
        match self.told.recv_timeout(limit) {
            Ok(Told::Guest(_, guest)) => {
                self.guest = Some(guest);
                false
            }
            Err(RecvTimeoutError::Timeout) => false,
            Ok(Told::Stop) | Err(RecvTimeoutError::Disconnected) => true,
        }
    }

    fn push_held(&mut self) {
        self.motion.rest(|t, s| self.into.push(t, s));
    }

    fn read(&self, link: &mut Link) -> Result<State, String> {
        let guest = self.guest.unwrap_or_default();
        let shown = |folded| self.hinge.folded.map(|_| if folded { Display::Outer } else { Display::Inner });
        let (angle, posture, display, rotation) = match link {
            Link::Console(console) => {
                let fold = FoldState::parse(&console.command("fold status")?).ok_or("no hinge in emu's `fold status`")?;
                let rotation = match console.command("rotation") {
                    // `rotation: unknown` where emu doesn't follow the guest's.
                    Ok(lines) => lines.iter().find_map(|l| l.strip_prefix("rotation: ")?.trim().parse().ok()),
                    Err(e) if broke(&e) => return Err(e),
                    Err(_) => None,
                };
                // The guest hasn't drawn on the other screen yet: frames still show this one.
                let before = self.motion.last.as_ref().and_then(|(_, s)| s.display).filter(|_| fold.waiting());
                (fold.angle, fold.posture, before.or_else(|| shown(fold.folded)), rotation)
            }
            Link::Adb(adb) => {
                let lines = adb.emu("sensor get hinge-angle0", ADB_LIMIT)?;
                let angle = sensor_angle(&lines).ok_or_else(|| format!("no hinge angle in {lines:?}"))?;
                (angle, self.hinge.posture_at(angle), shown(self.hinge.folded_at(angle)), guest.rotation)
            }
        };
        let console = || Some("console".to_owned());
        Ok(State {
            angle: Some(f64::from(angle)),
            display,
            moving: false,
            posture: Some(posture_of(posture)),
            rotation,
            screen: guest.screen,
            src: Src { angle: console(), display: display.and_then(|_| console()) },
            ..State::default()
        })
    }
}

/// The angle in the console's `hinge-angle0 = 90` (`90:0:0` from the stock emulator).
fn sensor_angle(lines: &[String]) -> Option<f32> {
    let values = lines.iter().find_map(|l| l.strip_prefix("hinge-angle0")?.trim_start().strip_prefix('='))?;
    values.split(':').next()?.trim().parse().ok().filter(|a: &f32| a.is_finite())
}

fn posture_of(posture: StockPosture) -> Posture {
    match posture {
        StockPosture::Closed => Posture::Closed,
        StockPosture::HalfOpen => Posture::HalfOpen,
        StockPosture::Open => Posture::Open,
        StockPosture::Flipped => Posture::Flipped,
        StockPosture::Tent => Posture::Tent,
        StockPosture::Unknown => Posture::Unknown,
    }
}

/// Tells a hinge that jumps from one that moves, and says when it rests.
#[derive(Debug, Default)]
struct Motion {
    phase: Phase,
    /// The last reading.
    last: Option<(u64, State)>,
    /// The time of the last one given out.
    given: u64,
    /// Readings not given out yet.
    held: Vec<(u64, State)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
enum Phase {
    #[default]
    Rests,
    /// The angle changed once, at this time, from what it was in the reading here.
    Changed(u64, Box<(u64, State)>),
    /// It changed more than once, last at this time.
    Moves(u64),
}

impl Motion {
    /// The device was in `state` at `t`. `give` gets the readings that are clear by now, in time order.
    fn read(&mut self, t: u64, state: State, mut give: impl FnMut(u64, State)) {
        let Some(last) = self.last.replace((t, state.clone())) else {
            return self.give(t, state, false, &mut give);
        };
        let turned = state.angle.is_some() && last.1.angle.is_some() && state.angle != last.1.angle;
        match (std::mem::take(&mut self.phase), turned) {
            (Phase::Rests, false) => {
                if state != last.1 {
                    self.give(t, state, false, &mut give);
                }
            }
            (Phase::Rests, true) => {
                self.phase = Phase::Changed(t, Box::new(last));
                self.held.push((t, state));
            }
            (moved, true) => {
                if let Phase::Changed(_, before) = moved {
                    self.give(before.0, before.1, true, &mut give);
                }
                for (t, s) in std::mem::take(&mut self.held) {
                    self.give(t, s, true, &mut give);
                }
                self.give(t, state, true, &mut give);
                self.phase = Phase::Moves(t);
            }
            (moved, false) => {
                self.held.push((t, state));
                let (Phase::Changed(at, _) | Phase::Moves(at)) = moved else { return };
                self.phase = moved;
                if t.saturating_sub(at) >= REST.as_nanos() as u64 {
                    self.rest(give);
                }
            }
        }
    }

    /// The guest said so at `t`, which may be before the last reading of the hinge.
    fn guest(&mut self, t: u64, guest: Guest, rotates: bool, give: impl FnMut(u64, State)) {
        let Some((read, last)) = self.last.clone() else { return };
        let mut state = State { screen: guest.screen, ..last };
        if rotates {
            state.rotation = guest.rotation;
        }
        // Only a hinge at rest was surely the same then.
        let t = t.max(if self.phase == Phase::Rests { self.given } else { read });
        self.read(t, state, give);
        if let Some(last) = self.last.as_mut() {
            last.0 = last.0.max(read);
        }
    }

    /// The hinge rests, as far as is known: gives out what was held.
    fn rest(&mut self, mut give: impl FnMut(u64, State)) {
        self.phase = Phase::Rests;
        for (t, s) in std::mem::take(&mut self.held) {
            self.give(t, s, false, &mut give);
        }
    }

    fn give(&mut self, t: u64, state: State, moving: bool, give: &mut impl FnMut(u64, State)) {
        self.given = t;
        give(t, State { moving, ..state });
    }
}

#[cfg(test)]
#[path = "android_tests.rs"]
mod tests;
