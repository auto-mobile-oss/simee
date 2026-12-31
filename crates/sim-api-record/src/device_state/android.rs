//! An Android foldable's state while it is recorded (#6295): the hinge, the posture and the lit
//! screen from the emulator's console, the rotation, and whether the screen is on or locked.
//! A device without a hinge has no source: its recording asks it nothing.
//!
//! | | native | stock |
//! |---|---|---|
//! | hinge | emu's `fold status`, over one console connection | `adb emu sensor get hinge-angle0`; posture and lit screen by the AVD's own hinge ranges |
//! | rotation | emu's `rotation`, `dumpsys window` where emu doesn't know it (API 30) | `dumpsys window` |
//! | screen | `dumpsys power` and `window policy` over simee's adb client | the same over the `adb` binary |
//!
//! Native is tried first. The stock path is for an emulator that has no `fold status` (the stock
//! one, an older emu). It sees a move later ([`Link::rest`]), and says the other screen shows as soon
//! as the hinge passes, where emu says it once the guest has drawn there.
//!
//! **At rest** the console is asked a few times a second and the guest nothing: what `dumpsys` says
//! is read again only after the guest logged a change of it (its `events` log, which one waiting
//! `logcat` reads). A `dumpsys` that doesn't answer is asked again: until then the rows go on with what
//! was known last, and past [`MISSED`] the recording warns.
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
use sim_recording::recording::DeviceDisplay;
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

/// The first wait before a `dumpsys` that failed is asked again; each next one is twice as long.
const AGAIN: Duration = Duration::from_secs(1);
/// The longest of those.
const AGAIN_MAX: Duration = Duration::from_secs(30);
/// What a `dumpsys` says this long after the change can't be said to have been so since.
const MISSED: Duration = Duration::from_secs(5);

/// What the guest logs when its screen goes on or off, its lock screen comes or goes, or its display
/// turns.
const TAGS: &str = "screen_toggled power_screen_state wm_set_keyguard_shown wm_set_keyguard_occluded configuration_changed";
/// The one of those that says the display turned, or folded: nothing new where emu says the rotation.
const TURN_TAG: &str = "configuration_changed";
/// What it logs when another activity comes to the front. While the lock screen is up that may be one
/// over it (the camera), or its end, which older guests (API 30) log no other way; else it says nothing
/// of the screen.
const FRONT_TAGS: [&str; 3] = ["wm_set_resumed_activity", "wm_resume_activity", "wm_pause_activity"];

/// The guest's log of those, a line for each. A `logcat` whose reader has gone waits on until it has
/// something to write, maybe for days: the line every 30 s finds that out and ends it.
fn log_command() -> String {
    let front = FRONT_TAGS.join(" ");
    format!("trap '' PIPE; logcat -b events -v brief -T 1 -s {TAGS} {front} & while echo ----- 2>/dev/null; do sleep 30; done; kill $!")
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

/// The hinge of a foldable's AVD, and its two screens in pixels where it has two: the one it shows folded and
/// the one it unfolds to. Only the AVD's files are read.
type Folds = (Hinge, Option<((u32, u32), (u32, u32))>);

/// `None` for a device without a hinge; one whose AVD can't be found has none to ask for either.
fn folds(android: &Android, udid: &str) -> Option<Folds> {
    let avd = android.avd_device(udid).ok()?.avd?;
    let hinge = Hinge::from_config(|k| avd.get(k).map(str::to_owned))?;
    let (width, height, _) = avd.lcd();
    let screens = hinge.folded.map(|outer| ((outer.width, outer.height), (width, height)));
    Some((hinge, screens))
}

/// A foldable's two screens, none for another device.
///
/// Emu draws the folded guest scaled into the inner screen (a Pixel Fold's 1080x2092 at 949x1840), so its
/// pictures have the outer screen's shape and not its pixels: shape is what names a picture.
pub(super) fn displays(target: &Target) -> Vec<DeviceDisplay> {
    displays_on(&Android::from_env(), target)
}

fn displays_on(android: &Android, target: &Target) -> Vec<DeviceDisplay> {
    let screens = folds(android, &target.udid).and_then(|(_, screens)| screens);
    screens.map(|(outer, inner)| super::two_displays(outer, inner)).unwrap_or_default()
}

fn source_on(android: Android, target: &Target, into: Readings, path: Path) -> Result<Option<Source>, String> {
    let Some((hinge, screens)) = folds(&android, &target.udid) else {
        return Ok(None);
    };
    into.hinge_range(f64::from(hinge.range.0), f64::from(hinge.range.1));
    if let Some((outer, inner)) = screens {
        into.displays(outer, inner);
    }
    let shared = Arc::new(Shared::default());
    let (tell, told) = channel();
    // Held by both threads: it closes when the last one ends.
    let (alive, ended) = channel::<()>();
    let device = target.udid.clone();
    let follower = Follower {
        android: android.clone(),
        device: device.clone(),
        path,
        into: into.clone(),
        shared: shared.clone(),
        tell: tell.clone(),
        known: Guest::default(),
        emulator: None,
        unread: None,
        again: AGAIN,
    };
    let reader = Reader {
        android,
        device,
        path,
        hinge,
        into: into.clone(),
        shared: shared.clone(),
        told,
        guest: None,
        lost: false,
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
    /// The console says the rotation, so the guest needn't.
    emu_rotates: AtomicBool,
    /// The guest said that its lock screen isn't up.
    unlocked: AtomicBool,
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
    /// Nothing says any more when that changes: the guest may be gone.
    Lost,
    Stop,
}

/// What the guest itself says; a field it doesn't say is `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Guest {
    screen: Option<Screen>,
    /// Used where emu's console doesn't say it.
    rotation: Option<u16>,
}

impl From<Foreground> for Guest {
    fn from(f: Foreground) -> Guest {
        let screen = match (f.screen_on, f.locked) {
            (Some(true), Some(true)) => Some(Screen::Locked),
            (Some(true), Some(false)) => Some(Screen::On),
            (Some(false), _) => Some(Screen::Off),
            // One of the two dumps failed: it may be locked.
            (Some(true), None) | (None, _) => None,
        };
        Guest { screen, rotation: f.rotation.and_then(|r| u16::try_from(r).ok()) }
    }
}

/// Reads the guest's own state once, then after each change its `events` log shows.
struct Follower {
    android: Android,
    device: String,
    path: Path,
    into: Readings,
    shared: Arc<Shared>,
    tell: Sender<Told>,
    /// What it said last.
    known: Guest,
    /// The emulator that said it: its process and console port.
    emulator: Option<(i32, u16)>,
    /// Since when a part of it is unread.
    unread: Option<u64>,
    /// How long to wait before asking again for what is unread.
    again: Duration,
}

impl Follower {
    fn run(mut self) {
        self.unread_since(sim_hostclock::mono_ns());
        loop {
            // The log ends with the emulator, with adb's server, or never began.
            let _ = self.follow();
            if self.shared.stops_within(RETRY) {
                return;
            }
        }
    }

    fn adb(&mut self) -> Result<Adb, String> {
        let device = self.android.avd_device(&self.device)?;
        let emulator = device.running.as_ref().map(|r| (r.pid, r.console_port));
        if emulator.is_some() && emulator != self.emulator {
            // Another guest: what the last one said isn't true of it.
            self.known = Guest::default();
            self.emulator = emulator;
        }
        let native = self.path == Path::Auto && device.running.as_ref().is_some_and(|r| r.simee);
        if native { device.adb(&self.android) } else { device.adb_stock(&self.android) }
    }

    fn follow(&mut self) -> Result<(), String> {
        let adb = self.adb()?;
        // The log first: what changes while the first reading is made is read again.
        let log = adb.shell_stream(&log_command())?;
        if !self.shared.keep(&log.handle) {
            log.handle.stop();
            return Ok(());
        }
        let (line, lines) = channel();
        let (reader, shared) = (log.reader, self.shared.clone());
        let heed = move |tag: &str| match tag {
            TURN_TAG => !shared.emu_rotates.load(Ordering::SeqCst),
            t if FRONT_TAGS.contains(&t) => !shared.unlocked.load(Ordering::SeqCst),
            _ => true,
        };
        std::thread::Builder::new()
            .name("simee-screen-log".into())
            .spawn(move || arrivals(reader, heed, &line))
            .map_err(|e| e.to_string())?;
        // Until the first answer it isn't known whether the lock screen is up.
        self.shared.unlocked.store(false, Ordering::SeqCst);
        let mut at = sim_hostclock::mono_ns();
        self.read(&adb, at);
        loop {
            let line = match self.unread {
                Some(_) => lines.recv_timeout(self.again),
                None => lines.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match line {
                Ok(line) => {
                    at = lines.try_iter().last().unwrap_or(line);
                    loop {
                        self.read(&adb, at);
                        match lines.recv_timeout(CONFIRM) {
                            Ok(next) => at = lines.try_iter().last().unwrap_or(next),
                            Err(_) => break,
                        }
                    }
                    if self.unread.is_none() {
                        at = sim_hostclock::mono_ns();
                    }
                    self.read(&adb, at);
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.again = (self.again * 2).min(AGAIN_MAX);
                    self.read(&adb, at);
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        // The log is gone, and with it what would say of a change; a stop ends it too.
        if !self.shared.stops_within(Duration::ZERO) {
            self.unread_since(sim_hostclock::mono_ns());
            let _ = self.tell.send(Told::Lost);
        }
        Ok(())
    }

    fn unread_since(&mut self, at: u64) {
        if self.unread.is_none() {
            self.unread = Some(at);
            self.into.stale(at);
        }
    }

    /// Asks the guest how it is since `at`. What it doesn't answer stays as it was, and is asked again.
    fn read(&mut self, adb: &Adb, at: u64) {
        if self.shared.stops_within(Duration::ZERO) {
            return;
        }
        let front = adb.foreground().unwrap_or_default();
        self.shared.unlocked.store(front.keyguard_showing == Some(false), Ordering::SeqCst);
        let said = Guest::from(front);
        self.known = Guest { screen: said.screen.or(self.known.screen), rotation: said.rotation.or(self.known.rotation) };
        let mut at = at;
        if said.screen.is_some() && (said.rotation.is_some() || self.shared.emu_rotates.load(Ordering::SeqCst)) {
            self.again = AGAIN;
            if let Some(since) = self.unread.take() {
                let now = sim_hostclock::mono_ns();
                let missed = now.saturating_sub(since) > MISSED.as_nanos() as u64;
                self.into.fresh(missed.then_some(now));
                at = if missed { now } else { at };
            }
        } else {
            self.unread_since(at);
        }
        if said != Guest::default() {
            let _ = self.tell.send(Told::Guest(at, self.known));
        }
    }
}

/// Says when each line of `log` came whose tag is one to `heed`, until it ends or nobody listens.
fn arrivals(log: impl Read, heed: impl Fn(&str) -> bool, line: &Sender<u64>) {
    let mut log = BufReader::new(log);
    let mut buf = Vec::new();
    while log.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
        // `--------- beginning of events` is logcat's own, `-----` [`log_command`]'s; a line is
        // `I/screen_toggled(  600): 0`.
        let text = String::from_utf8_lossy(&buf);
        let tag = text.split('(').next().and_then(|t| t.split_once('/')).map_or("", |(_, tag)| tag.trim());
        if !text.starts_with("-----") && heed(tag) && line.send(sim_hostclock::mono_ns()).is_err() {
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
    /// Nothing says when that changes, since then.
    lost: bool,
    motion: Motion,
    /// When the hinge or the lit screen last changed.
    changed: Option<Instant>,
}

impl Reader {
    fn run(mut self) {
        let began = sim_hostclock::mono_ns();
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
            if self.shared.stops_within(Duration::ZERO) || self.stopped_within(RETRY) {
                break;
            }
        }
        self.push_held();
        if !gone && self.motion.last.is_none() {
            // Stopped before the first reading.
            self.into.gap(began);
        }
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
        if *gone && self.lost {
            // It may have started anew.
            self.guest = None;
        }
        let first = Instant::now() + FIRST;
        let mut stopping = false;
        while self.guest.is_none() && Instant::now() < first && !stopping {
            stopping = self.stopped_within(first.saturating_duration_since(Instant::now()));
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
            self.into.pending(&self.motion.held);
            if stopping {
                return None;
            }
            let alert = self.changed.is_some_and(|at| at.elapsed() < ALERT);
            let next = Instant::now() + if alert { link.moving() } else { link.rest() };
            loop {
                match self.told.recv_timeout(next.saturating_duration_since(Instant::now())) {
                    Ok(Told::Guest(at, guest)) => {
                        self.heard(guest);
                        let rotates = !self.shared.emu_rotates.load(Ordering::SeqCst);
                        self.motion.guest(at, guest, rotates, |t, s| self.into.push(t, s));
                        self.into.pending(&self.motion.held);
                    }
                    Ok(Told::Lost) => self.lost = true,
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
                self.heard(guest);
                false
            }
            Ok(Told::Lost) => {
                self.lost = true;
                false
            }
            Err(RecvTimeoutError::Timeout) => false,
            Ok(Told::Stop) | Err(RecvTimeoutError::Disconnected) => true,
        }
    }

    fn heard(&mut self, guest: Guest) {
        self.guest = Some(guest);
        self.lost = false;
    }

    fn push_held(&mut self) {
        self.motion.rest(|t, s| self.into.push(t, s));
        self.into.pending(&[]);
    }

    fn read(&self, link: &mut Link) -> Result<State, String> {
        let guest = self.guest.unwrap_or_default();
        let shown = |folded| self.hinge.folded.map(|_| if folded { Display::Outer } else { Display::Inner });
        let (angle, posture, display, rotation) = match link {
            Link::Console(console) => {
                let fold = FoldState::parse(&console.command("fold status")?).ok_or("no hinge in emu's `fold status`")?;
                let rotation = match console.command("rotation") {
                    // `rotation: unknown` where emu doesn't follow the guest's (API 29 and 30).
                    Ok(lines) => lines.iter().find_map(|l| l.strip_prefix("rotation: ")?.trim().parse().ok()),
                    Err(e) if broke(&e) => return Err(e),
                    Err(_) => None,
                };
                self.shared.emu_rotates.store(rotation.is_some(), Ordering::SeqCst);
                // The guest hasn't drawn on the other screen yet: frames still show this one.
                let before = self.motion.last.as_ref().and_then(|(_, s)| s.display).filter(|_| fold.waiting());
                (fold.angle, fold.posture, before.or_else(|| shown(fold.folded)), rotation.or(guest.rotation))
            }
            Link::Adb(adb) => {
                self.shared.emu_rotates.store(false, Ordering::SeqCst);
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
