//! The iPhone Duo's device state while it is recorded (#6295). Other iOS devices don't fold and have no
//! source, so recording them costs nothing.
//!
//! - **The hinge** is SpringBoard's word, from one in-device `log stream` of its pose lines
//!   ([`sim_core::duo::POSE_LOG_PREDICATE`]). It logs one to three poses a fold, and the display tool's sweep
//!   says where it goes and for how long, at an even pace, so its end is known when it starts. The log says
//!   nothing at rest: the angle at the start is the last one `log show` has from the running SpringBoard.
//!   Where it has none, or the recording ends within the seconds that read takes, it is where simee's own
//!   `fold` last left the hinge (`src.angle: "call"`), else inferred from the lit screen (`"lit"`). The hinge
//!   relay (`fold {continuous}`) logs nothing for a move that stays on one side of a swap boundary, so the
//!   track doesn't have it.
//! - **The display** is the lit screen. While the Duo closes, both are lit until about the sweep's end, and
//!   the inner one counts until then.
//! - **Its two screens' pixels** are their framebuffers', which the recorded pictures come from: the device type
//!   itself names only the outer one's.
//! - **The rotation** is the lit screen's interface orientation, held through a fold
//!   ([`Facing`](sim_core::duo::Facing)): the two screens' readings and their swap come up to a second apart.
//! - **The screen** (on, locked, off) is SpringBoard's lock and blanking states.
//!
//! These arrive in any order, so a change waits `HOLD_NS` for one that happened before it.

#[cfg(target_os = "macos")]
pub(super) use host::source;

/// iOS devices are recorded on macOS only.
#[cfg(not(target_os = "macos"))]
pub(super) fn source(_: &crate::stream::Target, _: super::Readings) -> Result<Option<super::Source>, String> {
    Ok(None)
}

/// What the reader saw, put in time order and made into full states. No device in it, so it is tested
/// everywhere.
#[cfg(any(target_os = "macos", test))]
mod tracker {
    use std::collections::BTreeMap;

    use sim_core::duo::{self, HingeLine};
    use sim_recording::recording::device_state::{Display, Posture, Screen, State};

    /// How long a change waits for one that happened before it. A pose line comes within 4 ms (52 lines on a
    /// Mac at load 25, 2026-12-30); a look at the screens takes longer.
    pub const HOLD_NS: u64 = 100_000_000;
    /// A hinge last logged on its way somewhere, with no end known, counts as at rest after this. The end
    /// of a transition is logged up to a second after the last pose.
    const QUIET_NS: u64 = 2_000_000_000;

    /// One thing seen to change.
    #[derive(Clone, Debug, PartialEq)]
    pub enum Change {
        Hinge(HingeLine),
        /// The screen in use and its rotation in degrees; the last one known stays where that couldn't be read.
        Shown(Display, Option<u16>),
        /// `None` where it couldn't be read: the last one known stays.
        Screen(Option<Screen>),
        /// The movement of this number is over, if it is still the one under way.
        Rest(u64),
    }

    /// Where the hinge rested at the start, for a log that doesn't say.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct AtRest {
        /// Where simee's own `fold` left it.
        pub kept: Option<f64>,
        /// What the lit screen says ([`duo::lit_rest`]). An angle it rules out isn't believed.
        pub lit: Option<f64>,
    }

    /// Times are the host's monotonic nanoseconds.
    pub struct Tracker {
        /// When the reading began: what is known from before it is the state then.
        start: u64,
        waiting: BTreeMap<(u64, u64), Change>,
        added: u64,
        /// Changes up to here are in `state`.
        reached: u64,
        state: State,
        /// Counts the movements.
        movement: u64,
        /// Where the last sweep goes, and when it gets there.
        sweep: Option<(f64, u64)>,
        /// Whether SpringBoard named the pose since that sweep began. It logs none for one that moves no
        /// content, and the name from before it is no longer true where it ends.
        named: bool,
        /// The last state given out.
        given: Option<State>,
    }

    /// Whether SpringBoard's name for a pose says the hinge moves (`closed+toOpen`).
    fn on_its_way(state: Option<&str>) -> bool {
        state.is_some_and(|s| s.contains("+to"))
    }

    /// Whether a line says the hinge moves: a turn sweeps to where it is.
    pub fn moves(line: &HingeLine) -> bool {
        match line {
            HingeLine::Sweep { from, to, .. } => (from - to).abs() > 1.0,
            HingeLine::Pose { state, .. } => on_its_way(state.as_deref()),
        }
    }

    impl Tracker {
        pub fn new(start: u64) -> Tracker {
            Tracker {
                start,
                waiting: BTreeMap::new(),
                added: 0,
                reached: 0,
                state: State::default(),
                movement: 0,
                sweep: None,
                named: false,
                given: None,
            }
        }

        /// `change` happened at `t`; one that comes too late to be put in its place counts from now.
        pub fn add(&mut self, t: u64, change: Change) {
            self.added += 1;
            self.waiting.insert((t.max(self.reached), self.added), change);
        }

        /// Gives `push` the states up to `until`, oldest first. The first is the state at the start, its
        /// angle from `rest` where the log has none.
        pub fn drain(&mut self, until: u64, rest: AtRest, mut push: impl FnMut(u64, State)) {
            if until < self.start {
                return;
            }
            while let Some(entry) = self.waiting.first_entry()
                && entry.key().0 <= until
            {
                let t = entry.key().0;
                let change = entry.remove();
                if t > self.start {
                    self.begin(rest, &mut push);
                }
                self.reached = t;
                self.apply(t, change);
                if t > self.start {
                    self.give(t, &mut push);
                }
            }
            self.begin(rest, &mut push);
            self.reached = self.reached.max(until);
        }

        fn begin(&mut self, rest: AtRest, push: &mut impl FnMut(u64, State)) {
            if self.given.is_some() {
                return;
            }
            let believed = |angle: &f64| !duo::contradicts_lit(*angle, rest.lit);
            if !self.state.moving && !self.state.angle.is_some_and(|a| believed(&a)) {
                let kept = rest.kept.filter(believed).map(|a| (a, "call"));
                if let Some((angle, src)) = kept.or(rest.lit.map(|a| (a, "lit"))) {
                    self.state.angle = Some(angle);
                    self.state.state = None;
                    self.state.src.angle = Some(src.into());
                }
            }
            self.give(self.start, push);
        }

        fn give(&mut self, t: u64, push: &mut impl FnMut(u64, State)) {
            self.state.posture = self.state.angle.map(|a| match duo::posture(a) {
                "closed" => Posture::Closed,
                "opened" => Posture::Open,
                _ => Posture::HalfOpen,
            });
            if self.given.as_ref() != Some(&self.state) {
                self.given = Some(self.state.clone());
                push(t, self.state.clone());
            }
        }

        fn apply(&mut self, t: u64, change: Change) {
            match change {
                Change::Hinge(line @ HingeLine::Sweep { from, to, seconds }) => {
                    self.movement += 1;
                    let moves = moves(&line);
                    let ends = t.saturating_add((seconds * 1e9) as u64);
                    self.sweep = moves.then_some((to, ends));
                    self.hinge(if moves { from } else { to }, moves);
                    if moves {
                        self.named = false;
                        self.add(ends, Change::Rest(self.movement));
                    }
                }
                Change::Hinge(HingeLine::Pose { angle, state }) => {
                    let on_its_way = on_its_way(state.as_deref());
                    let sweeping = self.sweep.is_some_and(|(_, ends)| t < ends);
                    self.hinge(angle, sweeping || on_its_way);
                    self.state.state = state;
                    self.named = true;
                    // A sweep's own end is waited for already.
                    if !sweeping {
                        self.movement += 1;
                        if on_its_way {
                            self.add(t.saturating_add(QUIET_NS), Change::Rest(self.movement));
                        } else {
                            self.sweep = None;
                        }
                    }
                }
                Change::Rest(movement) => {
                    if movement == self.movement && self.state.moving {
                        // A sweep that SpringBoard ran late still ends where it went.
                        let to = self.sweep.filter(|(_, ends)| t <= ends.saturating_add(2 * QUIET_NS)).map(|(to, _)| to);
                        self.state.angle = to.or(self.state.angle);
                        self.state.moving = false;
                        let named = self.named;
                        self.state.state.take_if(|s| !named || on_its_way(Some(s)));
                    }
                }
                Change::Shown(display, rotation) => {
                    self.state.display = Some(display);
                    self.state.src.display = Some("lit".into());
                    self.state.rotation = rotation.or(self.state.rotation);
                }
                Change::Screen(screen) => self.state.screen = screen.or(self.state.screen),
            }
        }

        fn hinge(&mut self, angle: f64, moving: bool) {
            self.state.angle = Some(angle);
            self.state.moving = moving;
            self.state.src.angle = Some("pose_log".into());
        }
    }
}

#[cfg(target_os = "macos")]
mod host {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime};

    use sim_core::device::DeviceState;
    use sim_core::duo::{self, Facing, HingeLine, KeptPose};
    use sim_core::foreground::{IOS_BLANKED, IOS_LOCKSTATE};
    use sim_core::logline::{Stamp, parse_unified_ndjson};
    use sim_core::rotation::Rotation;
    use sim_coresim::{Context, Device, autoreleasepool, procs};
    use sim_hostclock::mono_ns;
    use sim_recording::recording::device_state::{Display, Screen};

    use super::super::{Readings, Source, lock};
    use super::tracker::{AtRest, Change, HOLD_NS, Tracker, moves};
    use crate::stream::Target;

    /// How often the screens and the lock are looked at while the hinge rests.
    const LOOK: Duration = Duration::from_millis(250);
    /// How often the screens are while it moves, and for [`MOVED`] after SpringBoard last said so.
    const LOOK_MOVING: Duration = Duration::from_millis(33);
    const MOVED: Duration = Duration::from_secs(2);

    /// How long the reader waits; a test's are shorter.
    #[derive(Clone, Copy)]
    struct Waits {
        /// How long `log show` may take to say where the hinge rests before the lit screen decides.
        rest_read: Duration,
        /// How long after losing the device to look for it again.
        retry: Duration,
    }

    const WAITS: Waits = Waits { rest_read: Duration::from_secs(10), retry: Duration::from_secs(2) };
    /// How long ending the source waits for its thread before it ends the logs that thread reads.
    const STOP_WAIT: Duration = Duration::from_millis(900);

    /// What the reader's thread hears. Lines carry the number of the log they are from.
    enum Heard {
        Line(u64, String),
        End(u64),
        Stop,
    }

    /// Ends a `log stream` when simee is gone without having ended it (killed, crashed). `log` sees that its
    /// output is closed only at its next line, and SpringBoard logs no pose while the hinge rests. A shell
    /// waits on a pipe this process holds: a line there says the log is over, and its end without one that
    /// simee is.
    struct Guard(Child);

    impl Guard {
        fn start(pid: i32) -> std::io::Result<Guard> {
            use std::os::unix::process::CommandExt;
            Command::new("/bin/sh")
                .args(["-c", "read -r over || kill \"$1\"", "simee-log-guard", &pid.to_string()])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                // What ends simee's group doesn't end it.
                .process_group(0)
                .spawn()
                .map(Guard)
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(mut pipe) = self.0.stdin.take() {
                let _ = pipe.write_all(b"\n");
            }
            let _ = self.0.wait();
        }
    }

    /// The `log` programs whose output is still open: only those may be signaled, since the pid of one that
    /// exited may be another process's.
    type Open = Arc<Mutex<Vec<(i32, Option<Guard>)>>>;

    fn end_logs(open: &Open) {
        for (pid, _) in lock(open).iter() {
            let _ = procs::terminate(*pid);
        }
    }

    /// A `log`'s pid and output.
    type LogPipe = (i32, Box<dyn Read + Send>);

    /// A booted device whose hinge is read; the tests have one of their own.
    trait Duo {
        /// Starts `log` in the device.
        fn log(&self, args: &[String]) -> Result<LogPipe, String>;
        /// The screen in use and its rotation, when either changed.
        fn look(&mut self) -> Option<Change>;
        /// `None` where the device doesn't say.
        fn screen(&self) -> Option<Screen>;
        /// Whether the hinge moves, or did until a moment ago.
        fn folding(&mut self, now: bool);
        /// Whether a turn waits to be believed.
        fn holding(&self) -> bool;
        /// The outer and the inner screen's pixels, held naturally; `None` while one has no picture yet.
        fn panels(&self) -> Option<((u32, u32), (u32, u32))>;
        /// SpringBoard's pid and how many seconds it has run, and where the hinge rested at the first look.
        fn springboard(&self) -> (Option<(i32, u64)>, AtRest);
    }

    /// What the simulator service says of the device.
    enum Found {
        /// It has no hinge.
        Rigid,
        /// It folds; an error where it can't be read now.
        Folds(Result<Box<dyn Duo>, String>),
    }

    /// Looks the device up: an error doesn't say whether it folds.
    type Reach = Box<dyn FnMut() -> Result<Found, String> + Send>;

    /// Reads `target` if it is an iPhone Duo; of another nothing is ever pushed.
    pub fn source(target: &Target, into: Readings) -> Result<Option<Source>, String> {
        let (udid, set) = (target.udid.clone(), target.set.clone());
        start(into, Box::new(move || Simulator::reach(&udid, set.as_deref())), WAITS).map(Some)
    }

    fn start(into: Readings, reach: Reach, waits: Waits) -> Result<Source, String> {
        let (say, heard) = channel();
        let (done, ended) = channel::<()>();
        let open = Open::default();
        let (asked, folds) = (mono_ns(), Arc::new(AtomicBool::new(false)));
        let mut reader = Reader {
            reach,
            waits,
            asked,
            began: Some(asked),
            folds: folds.clone(),
            into,
            say: say.clone(),
            heard,
            open: open.clone(),
            logs: 0,
        };
        let thread = std::thread::Builder::new()
            .name("simee-record-duo".into())
            .spawn(move || {
                // Dropped when the thread is over, however it ends.
                let _done = done;
                let _fell = Fell { into: reader.into.clone(), folds };
                reader.run();
            })
            .map_err(|e| format!("the reader's thread: {e}"))?;
        let stop = move || {
            let _ = say.send(Heard::Stop);
            if ended.recv_timeout(STOP_WAIT) == Err(RecvTimeoutError::Timeout) {
                // Stuck in a call to the simulator service: its log at least ends now. The recording
                // doesn't wait for the rest, and warns.
                end_logs(&open);
            }
            if let Err(panic) = thread.join() {
                // The recording warns of it.
                std::panic::resume_unwind(panic);
            }
        };
        Ok(Source { name: "pose_log".into(), stop: Box::new(stop) })
    }

    /// Says when the reader's thread panics that nothing is known from then on. Of a device that may have no
    /// hinge the panic's warning is all.
    struct Fell {
        into: Readings,
        folds: Arc<AtomicBool>,
    }

    impl Drop for Fell {
        fn drop(&mut self) {
            if std::thread::panicking() && self.folds.load(Ordering::SeqCst) {
                self.into.gap(mono_ns());
            }
        }
    }

    /// Why reading the device ended.
    #[derive(PartialEq)]
    enum Over {
        Stopped,
        /// It has no hinge.
        Rigid,
        /// The device shut down, or its log ended.
        Lost,
        /// The lookup failed before one had said whether the device folds.
        Unsure,
    }

    struct Reader {
        reach: Reach,
        waits: Waits,
        /// When the recording asked for the state.
        asked: u64,
        /// What the first look finds held since then; `None` once a try failed.
        began: Option<u64>,
        /// The device is known to have a hinge.
        folds: Arc<AtomicBool>,
        into: Readings,
        say: Sender<Heard>,
        heard: Receiver<Heard>,
        open: Open,
        logs: u64,
    }

    /// A `log` program in the device; dropping it ends it.
    struct Log {
        id: u64,
        pid: i32,
        open: Open,
    }

    impl Drop for Log {
        fn drop(&mut self) {
            if lock(&self.open).iter().any(|(pid, _)| *pid == self.pid) {
                let _ = procs::terminate(self.pid);
            }
        }
    }

    impl Reader {
        fn run(&mut self) {
            let mut lost = false;
            loop {
                match self.read() {
                    Ok(Over::Stopped | Over::Rigid) => return,
                    Ok(Over::Unsure) => {}
                    read => {
                        // One gap until the device answers again, however often it is tried.
                        if read.is_ok() || !lost {
                            self.into.gap(mono_ns());
                        }
                        lost = true;
                    }
                }
                self.began = None;
                let again = Instant::now() + self.waits.retry;
                loop {
                    match self.heard.recv_timeout(again.saturating_duration_since(Instant::now())) {
                        Ok(Heard::Stop) => return,
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
            }
        }

        /// Starts `log` in the device with `args`, for SpringBoard's pose lines.
        fn log(&mut self, device: &dyn Duo, args: &[&str]) -> Result<Log, String> {
            let args: Vec<String> =
                args.iter().chain(&["--style", "ndjson", "--predicate", duo::POSE_LOG_PREDICATE]).map(|a| (*a).to_owned()).collect();
            let (pid, out) = device.log(&args)?;
            self.logs += 1;
            // Without one the log is only left behind by a simee that is killed.
            lock(&self.open).push((pid, Guard::start(pid).ok()));
            let log = Log { id: self.logs, pid, open: self.open.clone() };
            let (id, say, open) = (log.id, self.say.clone(), self.open.clone());
            std::thread::Builder::new()
                .name("simee-record-duo-log".into())
                .spawn(move || {
                    for line in BufReader::new(out).lines().map_while(Result::ok) {
                        if say.send(Heard::Line(id, line)).is_err() {
                            break;
                        }
                    }
                    let over: Vec<_> = lock(&open).extract_if(.., |(p, _)| *p == pid).collect();
                    drop(over);
                    let _ = say.send(Heard::End(id));
                })
                .map_err(|e| format!("the log's thread: {e}"))?;
            Ok(log)
        }

        /// Reads the device until it is lost or the recording ends; an error when it can't be reached.
        /// What it finds first held since `began`, or holds from now.
        fn read(&mut self) -> Result<Over, String> {
            let found = match (self.reach)() {
                Ok(Found::Rigid) => {
                    self.into.unread(None);
                    return Ok(Over::Rigid);
                }
                Ok(Found::Folds(device)) => device,
                Err(e) if self.folds.load(Ordering::SeqCst) => return Err(e),
                Err(e) => {
                    self.into.unread(Some(format!("the device couldn't be looked up: {e}")));
                    return Ok(Over::Unsure);
                }
            };
            if !self.folds.swap(true, Ordering::SeqCst) && self.began.is_none() {
                // Looked up in vain until now.
                self.into.gap(self.asked);
            }
            let mut device = found?;
            self.into.unread(Some("the recording ended before it was read".into()));
            self.into.hinge_range(duo::CLOSED, duo::OPEN);
            let first = [device.look(), Some(Change::Screen(device.screen()))];
            let start = self.began.unwrap_or_else(mono_ns);
            let mut tracker = Tracker::new(start);
            first.into_iter().flatten().for_each(|change| tracker.add(start, change));
            let stream = self.log(&*device, &["stream"])?;
            // Where the hinge rests: the past hour of this SpringBoard's log, then all of it.
            let (springboard, rest) = device.springboard();
            let mut windows = Vec::new();
            if let Some((_, up_s)) = springboard {
                windows.push(duo::rest_window(up_s, 0));
                if up_s > duo::REST_READ_MAX_S {
                    windows.push(duo::log_window(up_s));
                }
            }
            let mut windows = windows.into_iter();
            // `None` until the stream says it runs, so that no line falls between the two.
            let mut show: Option<Option<Log>> = None;
            let rest_by = Instant::now() + self.waits.rest_read;
            let mut fast_until = Instant::now();
            let mut locked_at = Instant::now();
            let mut panels = None;
            loop {
                let at = mono_ns();
                device.look().into_iter().for_each(|change| tracker.add(at, change));
                if panels.is_none() {
                    panels = device.panels();
                    panels.into_iter().for_each(|(outer, inner)| self.into.displays(outer, inner));
                }
                if locked_at.elapsed() >= LOOK {
                    locked_at = Instant::now();
                    tracker.add(mono_ns(), Change::Screen(device.screen()));
                }
                let moving = Instant::now() < fast_until;
                if !moving {
                    device.folding(false);
                }
                let look = if moving || device.holding() { LOOK_MOVING } else { LOOK };
                let mut over = None;
                let mut next = self.heard.recv_timeout(look).ok();
                while let Some(heard) = next {
                    match heard {
                        Heard::Line(id, line) if id == stream.id => {
                            show.get_or_insert_with(|| self.show(&*device, windows.next()));
                            if let Some((t, _, hinge)) = hinge(&line) {
                                if moves(&hinge) {
                                    fast_until = Instant::now() + MOVED;
                                    device.folding(true);
                                }
                                tracker.add(t, Change::Hinge(hinge));
                            }
                        }
                        Heard::Line(id, line) => {
                            if reads(&show, id)
                                && let Some((t, pid, hinge)) = hinge(&line)
                                && springboard.is_some_and(|(p, _)| u32::try_from(p) == Ok(pid))
                            {
                                tracker.add(t, Change::Hinge(hinge));
                                // This window has it.
                                windows = Vec::new().into_iter();
                            }
                        }
                        Heard::End(id) if id == stream.id => over = Some(Over::Lost),
                        Heard::End(id) => {
                            if reads(&show, id) {
                                show = Some(self.show(&*device, windows.next()));
                            }
                        }
                        Heard::Stop => {
                            over = Some(Over::Stopped);
                            break;
                        }
                    }
                    next = self.heard.try_recv().ok();
                }
                if Instant::now() >= rest_by {
                    show = Some(None);
                }
                let now = mono_ns();
                let into = &self.into;
                if let Some(over) = over {
                    tracker.drain(now, rest, |t, state| into.push(t, state));
                    return Ok(over);
                }
                if matches!(show, Some(None)) {
                    tracker.drain(now.saturating_sub(HOLD_NS), rest, |t, state| into.push(t, state));
                }
            }
        }

        /// `log show` of the past `window`; `None` where there is none left to read or it can't run.
        fn show(&mut self, device: &dyn Duo, window: Option<String>) -> Option<Log> {
            let window = window?;
            self.log(device, &["show", "--last", &window]).ok()
        }
    }

    /// Whether `show` is the log numbered `id`.
    fn reads(show: &Option<Option<Log>>, id: u64) -> bool {
        show.iter().flatten().any(|log| log.id == id)
    }

    /// The time, SpringBoard's pid and the news of a pose line of `log --style ndjson`.
    fn hinge(line: &str) -> Option<(u64, u32, HingeLine)> {
        let line = parse_unified_ndjson(line)?;
        let Stamp::HostTicks(ticks) = line.stamp else { return None };
        let (numer, denom) = sim_hostclock::mach_timebase();
        let ns = u128::from(ticks) * u128::from(numer) / u128::from(denom.max(1));
        // The log's clock counts the host's sleep; the recording's doesn't.
        let t = u64::try_from(ns).ok()?.saturating_sub(sim_hostclock::continuous_offset_ns());
        Some((t, line.pid, HingeLine::parse(&line.msg)?))
    }

    /// A booted iPhone Duo simulator.
    struct Simulator {
        udid: String,
        device: Device,
        screens: Screens<sim_coresim::Display>,
        /// The device is reached through it.
        _context: Context,
    }

    impl Simulator {
        fn reach(udid: &str, set: Option<&str>) -> Result<Found, String> {
            autoreleasepool(|| {
                let context = Context::open(set).map_err(|e| e.to_string())?;
                let device = context.device(udid).map_err(|e| e.to_string())?;
                if !duo::folds(&device.info().device_type_id) {
                    return Ok(Found::Rigid);
                }
                if device.state() != DeviceState::Booted {
                    return Ok(Found::Folds(Err("not booted".to_owned())));
                }
                Ok(Found::Folds(displays(&device).map(|ports| {
                    let screens = Screens::new(device.info().device_type_id, main_size(&device), ports);
                    Box::new(Simulator { udid: udid.to_owned(), device, screens, _context: context }) as Box<dyn Duo>
                })))
            })
        }
    }

    impl Duo for Simulator {
        fn log(&self, args: &[String]) -> Result<LogPipe, String> {
            let (pid, out) = autoreleasepool(|| self.device.exec_stream("log", args, &[])).map_err(|e| e.to_string())?;
            Ok((pid, Box::new(out)))
        }

        fn look(&mut self) -> Option<Change> {
            autoreleasepool(|| {
                self.screens.settle(|| displays(&self.device));
                self.screens.look()
            })
        }

        fn screen(&self) -> Option<Screen> {
            autoreleasepool(|| screen(&self.device))
        }

        fn folding(&mut self, now: bool) {
            self.screens.folding(now);
        }

        fn holding(&self) -> bool {
            self.screens.facing.holding()
        }

        fn panels(&self) -> Option<((u32, u32), (u32, u32))> {
            autoreleasepool(|| self.screens.panels())
        }

        fn springboard(&self) -> (Option<(i32, u64)>, AtRest) {
            let springboard = springboard(&self.udid);
            let rest = AtRest { kept: springboard.as_ref().and_then(kept), lit: self.screens.rest };
            (springboard.map(|(key, up_s)| (key.springboard, up_s)), rest)
        }
    }

    /// The device's running SpringBoard, as its rest angle is kept, and how many seconds it has run.
    fn springboard(udid: &str) -> Option<(KeptPose<'_>, u64)> {
        let root = procs::launchd_sim(udid)?;
        let springboard = procs::tree(root).into_iter().find(|&pid| procs::proc(pid).is_some_and(|p| p.name() == "SpringBoard"))?;
        let started_s = procs::task(springboard)?.start_s;
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
        Some((KeptPose { udid, springboard, started_s }, now.saturating_sub(started_s)))
    }

    /// Where simee's own `fold` left the hinge under that SpringBoard.
    fn kept((key, _): &(KeptPose<'_>, u64)) -> Option<f64> {
        duo::kept_pose(&std::fs::read_to_string(sim_netshape::cache_dir().join(duo::POSES_FILE)).ok()?, key)
    }

    /// `None` where neither state says.
    fn screen(device: &Device) -> Option<Screen> {
        let blanked = device.notification_state(IOS_BLANKED).ok()?;
        let locked = device.notification_state(IOS_LOCKSTATE).ok();
        match (blanked, locked) {
            (0, Some(0)) => Some(Screen::On),
            (0, Some(_)) => Some(Screen::Locked),
            (0, None) => None,
            _ => Some(Screen::Off),
        }
    }

    /// The main display and the other built-in one, as the device's ports are now.
    fn displays(device: &Device) -> Result<(sim_coresim::Display, sim_coresim::Display), String> {
        let (outer, inner) = device.builtin_displays().map_err(|e| e.to_string())?;
        Ok((outer, inner.ok_or("the inner screen isn't there")?))
    }

    /// The outer screen's pixels, as the device type has them.
    fn main_size(device: &Device) -> (u32, u32) {
        let size = device.device_type().map(|t| (t.screen_width.round() as u32, t.screen_height.round() as u32));
        size.ok().filter(|(w, h)| *w > 0 && *h > 0).unwrap_or(duo::OUTER_PX)
    }

    /// A built-in screen; the tests have some of their own.
    trait Glass {
        /// `None` while it has no surface.
        fn pixels(&self) -> Option<(u32, u32)>;
        fn seed(&self) -> u32;
        fn lit(&self) -> bool;
        fn turn(&self) -> Option<Rotation>;
    }

    impl Glass for sim_coresim::Display {
        fn pixels(&self) -> Option<(u32, u32)> {
            self.size().ok()
        }

        fn seed(&self) -> u32 {
            self.seed()
        }

        fn lit(&self) -> bool {
            self.lit()
        }

        fn turn(&self) -> Option<Rotation> {
            self.ui_orientation().map(|ui| ui.rotation())
        }
    }

    /// The Duo's two screens, and which of them its recorded picture shows.
    struct Screens<G> {
        device_type_id: String,
        /// The outer screen's pixels.
        main: (u32, u32),
        outer: G,
        inner: G,
        /// `outer` is known to be the outer screen. Only its size tells the two apart: just after a boot, before
        /// it has a surface, the service's first screen counts as the main one, and that may be the inner one.
        settled: bool,
        /// The surfaces' change counters at the last look: which screen is lit takes reading pixels.
        seeds: Option<(u32, u32)>,
        /// `None` until one of them alone was lit.
        lit: Option<duo::Screen>,
        /// The turn that counts: a fold changes the one read before or after the screens swap.
        facing: Facing,
        folding: bool,
        turned: Option<(duo::Screen, Rotation)>,
        /// Where the lit screen says the hinge rested at the first look ([`duo::lit_rest`]).
        rest: Option<f64>,
        told: Option<(Display, Option<u16>)>,
    }

    impl<G: Glass> Screens<G> {
        fn new(device_type_id: String, main: (u32, u32), (outer, inner): (G, G)) -> Screens<G> {
            Screens {
                device_type_id,
                main,
                outer,
                inner,
                settled: false,
                seeds: None,
                lit: None,
                facing: Facing::default(),
                folding: false,
                turned: None,
                rest: None,
                told: None,
            }
        }

        /// Opens the screens again until the outer one has its size; nothing is said of them before.
        fn settle(&mut self, open: impl FnOnce() -> Result<(G, G), String>) {
            let (w, h) = self.main;
            let fits = |outer: &G| outer.pixels().is_some_and(|size| size == (w, h) || size == (h, w));
            if self.settled {
                return;
            }
            if !fits(&self.outer)
                && let Ok((outer, inner)) = open()
            {
                (self.outer, self.inner) = (outer, inner);
            }
            self.settled = fits(&self.outer);
        }

        fn of(&self, screen: duo::Screen) -> &G {
            if screen == duo::Screen::Inner { &self.inner } else { &self.outer }
        }

        fn panels(&self) -> Option<((u32, u32), (u32, u32))> {
            if !self.settled {
                return None;
            }
            let upright = |glass: &G| {
                let stored = glass.pixels()?;
                Some(duo::stored_turn(&self.device_type_id, stored).turned(stored))
            };
            Some((upright(&self.outer)?, upright(&self.inner)?))
        }

        /// Whether the hinge moves, or did until a moment ago: a turn read then is a fold's until it lasts.
        fn folding(&mut self, now: bool) {
            if self.folding != now {
                self.folding = now;
                self.facing = if now { Facing::folding(self.turned) } else { Facing::from(self.turned) };
            }
        }

        /// The screen in use and its rotation, when either changed.
        fn look(&mut self) -> Option<Change> {
            if !self.settled {
                return None;
            }
            let seeds = (self.outer.seed(), self.inner.seed());
            if self.seeds != Some(seeds) {
                let (outer, inner) = (self.outer.lit(), self.inner.lit());
                if self.seeds.is_none() {
                    self.rest = duo::lit_rest(outer, inner);
                }
                self.seeds = Some(seeds);
                // Both or neither lit: the one from before.
                self.lit = if outer == inner { self.lit } else { Some(duo::active(outer, inner)) };
            }
            let lit = self.lit?;
            let rotation = self.of(lit).turn().and_then(|turn| {
                let (screen, turn) = self.facing.look(lit, turn, Instant::now());
                self.turned = Some((screen, turn));
                // The inner screen is stored a quarter turn from upright.
                let stored = duo::stored_turn(&self.device_type_id, self.of(screen).pixels()?);
                u16::try_from(turn.then(stored.inverse()).degrees()).ok()
            });
            let display = if lit == duo::Screen::Inner { Display::Inner } else { Display::Outer };
            let shown = Some((display, rotation));
            (self.told != shown).then(|| {
                self.told = shown;
                Change::Shown(display, rotation)
            })
        }
    }

    #[cfg(test)]
    mod tests;
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use sim_core::duo::HingeLine;
    use sim_recording::recording::device_state::{Coalescer, Display, Posture, Row, Screen, State};

    use super::tracker::{AtRest, Change, HOLD_NS, Tracker};

    const MS: u64 = 1_000_000;
    /// When the reading starts on the host's clock.
    const START: u64 = 1_000_000 * MS;

    fn at(ms: u64) -> u64 {
        START + ms * MS
    }

    /// SpringBoard's lines as an iPhone Duo (iOS 27.2) logged them for `fold closed` from open, by the
    /// milliseconds since its sweep started.
    const CLOSING: [(u64, &str); 8] = [
        (0, "SBDisplayToolServiceCoordinator: absoluteSweeping (180.0 -> 0.0 over 0.42s, position=0.00)"),
        (33, "DCMPose: 166.6° (0.93 fold:0.95): partiallyOpen+toClosed (progress:0.05 toSwap:0.09 fromSwap:0.00) [device:Pu]"),
        (
            33,
            "STARTING:      .cover:aux→pri .inner:pri→aux | style .continuousLive | 166.6° (0.93 fold:0.95): partiallyOpen+toClosed (progress:0.05 toSwap:0.09 fromSwap:0.00) [device:Pu]",
        ),
        (
            58,
            "Deferred device orientation update to: portrait (1) animated: YES for reason: Device orientation update deferral state changed (surfaceType: .inner currentPose: 166.6° (0.93 fold:0.95): partiallyOpen+toClosed (progress:0.05 toSwap:0.09 fromSwap:0.00) [device:Pu])",
        ),
        (226, "DCMPose: 84.3° (0.47 fold:0.47): closed+toClosed (progress:0.53 toSwap:1.00 fromSwap:0.01) [device:Pu]"),
        (
            226,
            "transitioning  .cover:pri .inner:aux (interactive) ← noted swap | 84.3° (0.47 fold:0.47): closed+toClosed (progress:0.53 toSwap:1.00 fromSwap:0.01) [device:Pu]",
        ),
        (417, "DCMPose: 2.2° (0.01 fold:0.00): fullyClosed [device:Pu]"),
        (607, "COMPLETED:     .cover:pri .inner:off | 0.0° (0.00 fold:0.00): fullyClosed [device:Pu]"),
    ];

    fn say(tracker: &mut Tracker, from_ms: u64, lines: &[(u64, &str)]) {
        for (ms, line) in lines {
            if let Some(hinge) = HingeLine::parse(line) {
                tracker.add(at(from_ms + ms), Change::Hinge(hinge));
            }
        }
    }

    /// The states up to `ms`, by their milliseconds.
    fn drain(tracker: &mut Tracker, ms: u64, lit: Option<f64>) -> Vec<(u64, State)> {
        let mut out = Vec::new();
        tracker.drain(at(ms), AtRest { kept: None, lit }, |t, state| out.push(((t - START) / MS, state)));
        out
    }

    fn angles(states: &[(u64, State)]) -> Vec<(u64, f64, bool)> {
        states.iter().map(|(t, s)| (*t, s.angle.unwrap(), s.moving)).collect()
    }

    /// An open, unlocked Duo whose log says so from before the start.
    fn open() -> Tracker {
        let mut t = Tracker::new(START);
        t.add(START - 5_000 * MS, Change::Hinge(HingeLine::Pose { angle: 180.0, state: Some("openFlat".into()) }));
        t.add(at(0), Change::Shown(Display::Inner, Some(0)));
        t.add(at(0), Change::Screen(Some(Screen::On)));
        t
    }

    #[test]
    fn a_fold_is_a_row_at_its_start_at_each_pose_and_where_it_ends() {
        let mut t = open();
        say(&mut t, 1000, &CLOSING);
        t.add(at(1450), Change::Shown(Display::Outer, Some(0)));
        let states = drain(&mut t, 5000, Some(180.0));
        assert_eq!(
            angles(&states),
            [
                (0, 180.0, false),
                (1000, 180.0, true),
                (1033, 166.6, true),
                (1226, 84.3, true),
                (1417, 2.2, true),
                (1420, 0.0, false),
                (1450, 0.0, false),
            ]
        );
        let names: Vec<_> = states.iter().map(|(_, s)| s.state.as_deref().unwrap()).collect();
        assert_eq!(
            names,
            ["openFlat", "openFlat", "partiallyOpen+toClosed", "closed+toClosed", "fullyClosed", "fullyClosed", "fullyClosed"]
        );
        // Both screens are lit while it closes: the inner one is in use until the outer one alone is.
        let displays: Vec<_> = states.iter().map(|(_, s)| s.display.unwrap()).collect();
        assert_eq!(displays[..6], [Display::Inner; 6]);
        assert_eq!(displays[6], Display::Outer);
        let end = &states[6].1;
        assert_eq!((end.posture, end.screen, end.rotation), (Some(Posture::Closed), Some(Screen::On), Some(0)));
        assert_eq!((end.src.angle.as_deref(), end.src.display.as_deref()), (Some("pose_log"), Some("lit")));
    }

    #[test]
    fn what_arrives_late_is_put_in_its_place_and_what_arrives_too_late_is_kept() {
        let mut t = open();
        drain(&mut t, 900, None);
        // The swap is seen before the log line of the pose it happened after.
        t.add(at(1450), Change::Shown(Display::Outer, Some(0)));
        assert_eq!(drain(&mut t, 1050 - HOLD_NS / MS, None), []);
        say(&mut t, 1000, &CLOSING[..5]);
        let states = drain(&mut t, 2000, None);
        assert_eq!(angles(&states).last(), Some(&(1450, 0.0, false)));
        assert!(states.windows(2).all(|w| w[0].0 <= w[1].0), "in order");
        // Its own time is past: from where the states have got to.
        t.add(at(1500), Change::Screen(Some(Screen::Off)));
        let late = drain(&mut t, 3000, None);
        assert_eq!((late.len(), late[0].0, late[0].1.screen), (1, 2000, Some(Screen::Off)));
    }

    #[test]
    fn a_fold_before_the_start_is_the_state_there_and_one_across_it_goes_on() {
        let mut t = Tracker::new(START + 5000 * MS);
        say(&mut t, 0, &CLOSING);
        assert_eq!(angles(&drain(&mut t, 6000, Some(0.0))), [(5000, 0.0, false)]);
        let mut t = Tracker::new(START + 100 * MS);
        say(&mut t, 0, &CLOSING);
        assert_eq!(angles(&drain(&mut t, 6000, None)), [(100, 166.6, true), (226, 84.3, true), (417, 2.2, true), (420, 0.0, false)]);
    }

    #[test]
    fn without_a_line_the_lit_screen_says_closed_or_open_and_with_neither_nothing_does() {
        let mut t = Tracker::new(START);
        let states = drain(&mut t, 0, Some(180.0));
        assert_eq!((states[0].1.angle, states[0].1.posture), (Some(180.0), Some(Posture::Open)));
        assert_eq!(states[0].1.src.angle.as_deref(), Some("lit"));
        // A log that lost its last lines: the outer screen alone is lit, so it isn't open.
        assert_eq!(angles(&drain(&mut open(), 0, Some(0.0))), [(0, 0.0, false)]);
        // The book posture lights the inner screen as open does: the log knows better.
        let mut t = Tracker::new(START);
        t.add(START - MS, Change::Hinge(HingeLine::Pose { angle: 100.0, state: None }));
        assert_eq!(angles(&drain(&mut t, 0, Some(180.0))), [(0, 100.0, false)]);
        let states = drain(&mut Tracker::new(START), 0, None);
        assert_eq!(states, [(0, State::default())]);
    }

    #[test]
    fn a_failed_read_keeps_what_was_known() {
        let mut t = open();
        drain(&mut t, 100, None);
        t.add(at(200), Change::Shown(Display::Inner, None));
        t.add(at(300), Change::Screen(None));
        assert_eq!(drain(&mut t, 400, None), [], "no emptied row");
        t.add(at(500), Change::Shown(Display::Inner, Some(90)));
        t.add(at(600), Change::Screen(Some(Screen::Off)));
        let states: Vec<_> = drain(&mut t, 700, None).into_iter().map(|(t, s)| (t, s.rotation, s.screen)).collect();
        assert_eq!(states, [(500, Some(90), Some(Screen::On)), (600, Some(90), Some(Screen::Off))]);
    }

    #[test]
    fn where_simee_left_the_hinge_comes_before_the_lit_screen_unless_that_rules_it_out() {
        let first = |tracker: &mut Tracker, kept, lit| {
            let mut out = None;
            tracker.drain(START, AtRest { kept: Some(kept), lit: Some(lit) }, |_, state| out = Some(state));
            let state = out.unwrap();
            (state.angle.unwrap(), state.src.angle.unwrap())
        };
        assert_eq!(first(&mut Tracker::new(START), 100.0, 180.0), (100.0, "call".to_owned()));
        assert_eq!(first(&mut Tracker::new(START), 100.0, 0.0), (0.0, "lit".to_owned()));
        assert_eq!(first(&mut open(), 100.0, 180.0), (180.0, "pose_log".to_owned()), "the log is newer");
    }

    #[test]
    fn a_hinge_moved_with_no_sweep_rests_where_the_log_says_or_after_a_while() {
        // The hinge relay's: poses alone.
        let mut t = open();
        let lines = [
            (0, "DCMPose: 26.6° (0.15 fold:0.13): closed+toOpen (progress:0.13 toSwap:0.27 fromSwap:0.00) [device:Pu]"),
            (955, "DCMPose: 61.7° (0.34 fold:0.00): closed [device:Pu]"),
            (1030, "CANCELLED:     .cover:pri .inner:aux | 61.7° (0.34 fold:0.00): closed [device:Pu]"),
        ];
        say(&mut t, 1000, &lines);
        assert_eq!(angles(&drain(&mut t, 9000, None)), [(0, 180.0, false), (1000, 26.6, true), (1955, 61.7, false)]);
        let mut t = open();
        say(&mut t, 1000, &lines[..1]);
        let states = drain(&mut t, 9000, None);
        assert_eq!(angles(&states)[1..], [(1000, 26.6, true), (3000, 26.6, false)]);
        assert_eq!(states[2].1.state, None, "its last name said it moved");
    }

    #[test]
    fn a_second_sweep_takes_over_and_one_to_where_the_hinge_is_moves_nothing() {
        let mut t = open();
        say(&mut t, 1000, &CLOSING[..2]);
        say(&mut t, 1100, &[(0, "absoluteSweeping (137.0 -> 180.0 over 0.10s, position=1.00)")]);
        assert_eq!(
            angles(&drain(&mut t, 5000, None)),
            [(0, 180.0, false), (1000, 180.0, true), (1033, 166.6, true), (1100, 137.0, true), (1200, 180.0, false)]
        );
        // One that moves no content logs no pose: the name from before it goes when it ends.
        t.add(at(5500), Change::Hinge(HingeLine::Pose { angle: 100.0, state: Some("partiallyOpen+foldAvoidance".into()) }));
        say(&mut t, 5600, &[(0, "absoluteSweeping (100.0 -> 180.0 over 0.10s, position=1.00)")]);
        let states = drain(&mut t, 5900, None);
        assert_eq!(states.last().map(|(t, s)| (*t, s.angle, s.state.as_deref())), Some((5700, Some(180.0), None)));
        // A turn sweeps to where the hinge rests.
        say(&mut t, 6000, &[(0, "absoluteSweeping (180.0 -> 180.0 over 0.42s, position=1.00)")]);
        assert_eq!(drain(&mut t, 9000, None), []);
    }

    #[test]
    fn a_sweep_springboard_runs_late_still_ends_where_it_went() {
        let mut t = open();
        say(&mut t, 1000, &[CLOSING[0], (500, CLOSING[4].1)]);
        assert_eq!(
            angles(&drain(&mut t, 9000, None)),
            [(0, 180.0, false), (1000, 180.0, true), (1420, 0.0, false), (1500, 84.3, true), (3500, 0.0, false)]
        );
    }

    #[test]
    fn a_recording_that_ends_in_a_sweep_keeps_what_was_read() {
        let mut t = open();
        say(&mut t, 1000, &CLOSING[..5]);
        let mut rows = Coalescer::default();
        t.drain(at(1300), AtRest::default(), |t, state| rows.push(i64::try_from(t - START).unwrap(), state));
        let rows: Vec<Row> = rows.finish(1300 * MS as i64);
        assert_eq!(rows.last().map(|r| (r.t, r.state.angle, r.state.moving)), Some((1226 * MS as i64, Some(84.3), true)));
        assert!(rows.iter().all(|r| r.t <= 1300 * MS as i64));
    }
}
