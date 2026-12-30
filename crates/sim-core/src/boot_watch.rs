//! An iOS boot's stages and deadline (#2380): the simulator service's blocking calls run on a
//! watchdog thread ([`Watchdog::within`], which refuses a retry while an abandoned call is still
//! blocked), the boot's steps share one deadline ([`Budget`]), the wait after them tracks how far the device got ([`Seen`]), and
//! a boot that runs out of time says which stage stalled and what to do ([`hung`], [`timed_out`]).

use std::fmt;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// What becomes of a device whose boot was canceled, for the backend that launched it and still waits
/// for it (#6042).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Undo {
    /// It is the call's to stop: nothing else could yet.
    Stop,
    /// Somebody else has it: it runs on, and only the wait ends.
    Leave,
}

/// How far a boot got, in order. Each is a `call_step` phase of the boot call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    /// Connecting to the simulator service (`sharedServiceContextForDeveloperDir:`).
    #[default]
    Service,
    /// The boot asked for (`bootWithOptions:`), or the device already booting or booted.
    BootRequested,
    /// The device is booted and its boot status says the boot finished (`bootStatus`).
    BootStatus,
    /// The device's main display is there.
    Display,
    /// The display has a first surface: the boot is done.
    FirstSurface,
}

impl Stage {
    /// Every stage, in order.
    pub const ALL: [Stage; 5] = [Stage::Service, Stage::BootRequested, Stage::BootStatus, Stage::Display, Stage::FirstSurface];

    /// The `call_step` phase name.
    pub fn phase(self) -> &'static str {
        match self {
            Stage::Service => "service",
            Stage::BootRequested => "boot_requested",
            Stage::BootStatus => "boot_status",
            Stage::Display => "display",
            Stage::FirstSurface => "first_surface",
        }
    }

    /// The stage's place, 1 to [`Stage::TOTAL`]: `call_step`'s `done` once it is reached.
    pub fn done(self) -> u64 {
        match self {
            Stage::Service => 1,
            Stage::BootRequested => 2,
            Stage::BootStatus => 3,
            Stage::Display => 4,
            Stage::FirstSurface => 5,
        }
    }

    /// `call_step`'s `total`.
    pub const TOTAL: u64 = 5;

    /// What reaching the stage means, for a progress line.
    pub fn reached(self) -> &'static str {
        match self {
            Stage::Service => "connected to the simulator service",
            Stage::BootRequested => "boot requested",
            Stage::BootStatus => "boot status finished",
            Stage::Display => "display up",
            Stage::FirstSurface => "first surface drawn",
        }
    }

    /// The blocking call a stage waits in, for a stalled call's message.
    fn call(self) -> &'static str {
        match self {
            Stage::Service => "connecting to the simulator service (sharedServiceContextForDeveloperDir:)",
            _ => "asking the simulator service to boot it (bootWithOptions:)",
        }
    }
}

impl fmt::Display for Stage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.phase())
    }
}

/// Why a watched call ([`Watchdog::within`]) has no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Overran {
    /// The deadline passed with the call still running; its thread is left to finish on its own.
    Deadline,
    /// Not started: calls abandoned earlier on the same service are still blocked in it, named
    /// here (#2380). Starting another would only leak one more thread.
    Stuck(Vec<String>),
    /// The call's thread couldn't start, or panicked.
    Lost(String),
}

/// Whether a watched call starts while earlier calls abandoned on its service are still blocked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IfStuck {
    /// Refuse it at once ([`Overran::Stuck`]): a connect or a boot.
    Refuse,
    /// Run it anyway: a shutdown that cleans up after an abandoned boot.
    Proceed,
}

/// A call abandoned at its deadline whose thread is still blocked in the service.
#[derive(Debug)]
struct Abandoned {
    id: u64,
    service: String,
    call: String,
}

/// Runs blocking service calls on watchdog threads and keeps a process-wide count of the ones
/// abandoned at their deadline that are still blocked (#2380), so a retry against a wedged
/// service is refused at once instead of leaking another thread. One per process: [`WATCHDOG`];
/// tests make their own.
#[derive(Debug)]
pub struct Watchdog {
    abandoned: std::sync::Mutex<Vec<Abandoned>>,
    next: std::sync::atomic::AtomicU64,
}

/// The service the iOS backend's watched calls are counted against: one per host user.
pub const SERVICE: &str = "CoreSimulatorService";

/// The name a watched boot of `udid` is counted under ([`Watchdog::outstanding`]).
pub fn boot_call(udid: &str) -> String {
    format!("boot {udid}")
}

/// The process's [`Watchdog`].
pub static WATCHDOG: Watchdog = Watchdog::new();

impl Default for Watchdog {
    fn default() -> Self {
        Self::new()
    }
}

impl Watchdog {
    /// A watchdog with nothing abandoned.
    pub const fn new() -> Self {
        Watchdog { abandoned: std::sync::Mutex::new(Vec::new()), next: std::sync::atomic::AtomicU64::new(0) }
    }

    fn list(&self) -> std::sync::MutexGuard<'_, Vec<Abandoned>> {
        self.abandoned.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The abandoned calls on `service` still blocked, oldest first.
    pub fn stuck(&self, service: &str) -> Vec<String> {
        self.list().iter().filter(|a| a.service == service).map(|a| a.call.clone()).collect()
    }

    /// Whether the call named `call` was abandoned and is still blocked (a boot of one device,
    /// say: its device must not be deleted under it).
    pub fn outstanding(&self, call: &str) -> bool {
        self.list().iter().any(|a| a.call == call)
    }

    /// Runs `call` (named `name`, on `service`) on its own thread and waits up to `timeout` for its
    /// answer. A call still running at the deadline is abandoned, not stopped: its thread runs on
    /// (leaked), drops its answer when it comes, and is counted against `service` until then.
    /// `call` must therefore own everything it touches and hold no lock a caller needs. With
    /// [`IfStuck::Refuse`] nothing starts while an abandoned call on `service` is still blocked.
    pub fn within<T: Send + 'static>(
        &'static self,
        service: &str,
        name: &str,
        if_stuck: IfStuck,
        timeout: Duration,
        call: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, Overran> {
        if if_stuck == IfStuck::Refuse {
            let stuck = self.stuck(service);
            if !stuck.is_empty() {
                return Err(Overran::Stuck(stuck));
            }
        }
        let id = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = mpsc::sync_channel(1);
        let finished = done.clone();
        std::thread::Builder::new()
            .name("simee-watchdog".into())
            .spawn(move || {
                // Unlisted as the thread ends, a panic included, under the list's lock: the
                // caller either sees it done or has listed it.
                struct Unlist<'w>(&'w Watchdog, u64, std::sync::Arc<std::sync::atomic::AtomicBool>);
                impl Drop for Unlist<'_> {
                    fn drop(&mut self) {
                        let mut list = self.0.list();
                        self.2.store(true, std::sync::atomic::Ordering::SeqCst);
                        list.retain(|a| a.id != self.1);
                    }
                }
                let _unlist = Unlist(self, id, finished);
                // The caller may have gone (the deadline passed): its answer is dropped.
                tx.send(call()).ok();
            })
            .map_err(|e| Overran::Lost(format!("couldn't start the watchdog thread: {e}")))?;
        match rx.recv_timeout(timeout) {
            Ok(answer) => Ok(answer),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let mut list = self.list();
                if done.load(std::sync::atomic::Ordering::SeqCst) {
                    // It answered just after the deadline: take the answer, nothing is left behind.
                    drop(list);
                    return rx.try_recv().map_err(|_| Overran::Lost("the call panicked".into()));
                }
                list.push(Abandoned { id, service: service.to_owned(), call: name.to_owned() });
                Err(Overran::Deadline)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(Overran::Lost("the call panicked".into())),
        }
    }
}

/// One deadline for a whole boot (#2380): the connect, the boot call and the wait each get only
/// the time left, so the boot takes at most `total` however its steps share it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    /// The whole budget, for messages.
    pub total: Duration,
    /// When it runs out.
    pub deadline: Instant,
}

impl Budget {
    /// `total` from `start`.
    pub fn new(start: Instant, total: Duration) -> Budget {
        Budget { total, deadline: start + total }
    }

    /// `total` from `start`, less `spent` already used before `start` (a connect made for the
    /// whole call).
    pub fn charged(start: Instant, total: Duration, spent: Duration) -> Budget {
        Budget { total, deadline: start + total.saturating_sub(spent) }
    }

    /// The time left at `now` (zero once it has run out).
    pub fn left_at(&self, now: Instant) -> Duration {
        self.deadline.saturating_duration_since(now)
    }

    /// The time left now.
    pub fn left(&self) -> Duration {
        self.left_at(Instant::now())
    }

    /// Whether it has run out at `now`.
    pub fn over_at(&self, now: Instant) -> bool {
        now >= self.deadline
    }
}

/// One look at a booting device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sample {
    /// The service's state name (`Booting`, `Booted`, ...).
    pub state: String,
    /// Whether the device is in the booted state.
    pub booted: bool,
    /// The boot status's terminal flag; `None` when the service doesn't expose boot status.
    pub boot_finished: Option<bool>,
    /// Whether the main display could be opened.
    pub display: bool,
    /// Whether the display had a surface.
    pub surface: bool,
}

/// What a boot's wait has seen so far: the furthest stage and the last look's details.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// The furthest stage reached.
    pub stage: Stage,
    /// The last state read, `None` before the first look.
    pub state: Option<String>,
    /// Whether the boot status ever said finished (`Some(true)`), only ever said not finished
    /// (`Some(false)`), or was never reported (`None`).
    pub boot_finished: Option<bool>,
    /// Whether a display was ever there.
    pub display: bool,
    /// Whether a surface was ever there.
    pub surface: bool,
}

impl Seen {
    /// Seen with `stage` reached and nothing looked at yet.
    pub fn at(stage: Stage) -> Seen {
        Seen { stage, ..Seen::default() }
    }

    /// Takes in one look; the stages newly reached, in order (for their `call_step`s).
    pub fn observe(&mut self, s: &Sample) -> Vec<Stage> {
        self.state = Some(s.state.clone());
        match s.boot_finished {
            Some(true) => self.boot_finished = Some(true),
            Some(false) if self.boot_finished.is_none() => self.boot_finished = Some(false),
            _ => {}
        }
        self.display |= s.display;
        self.surface |= s.surface;
        // A service with no boot status counts a booted device as finished, as it always has.
        let finished = s.booted && s.boot_finished.unwrap_or(true);
        let now = if finished && s.display && s.surface {
            Stage::FirstSurface
        } else if finished && s.display {
            Stage::Display
        } else if finished {
            Stage::BootStatus
        } else {
            Stage::BootRequested
        };
        let before = self.stage;
        self.stage = self.stage.max(now);
        Stage::ALL.into_iter().filter(|&st| st > before && st <= self.stage).collect()
    }

    /// Whether the boot is done: booted, finished, and the display has a surface.
    pub fn ready(&self) -> bool {
        self.stage == Stage::FirstSurface
    }
}

/// The command that restarts a wedged CoreSimulatorService (launchd starts it again on the next
/// call).
pub const RESTART_SERVICE: &str = "killall -9 com.apple.CoreSimulator.CoreSimulatorService";

fn secs(d: Duration) -> String {
    let s = d.as_secs_f64();
    if s.fract() == 0.0 { format!("{s:.0}s") } else { format!("{s:.1}s") }
}

/// The error for a service call still blocked at the deadline: the stage it stalled in, the
/// device's state (`None`: unknown), and how to recover.
pub fn hung(stage: Stage, udid: Option<&str>, state: Option<&str>, after: Duration) -> String {
    let device = udid.map_or_else(|| "the device".to_owned(), |u| format!("device {u}"));
    let state = state.unwrap_or("unknown");
    let shutdown = udid.map_or_else(|| "`simee shutdown <udid>`".to_owned(), |u| format!("`simee shutdown {u}`"));
    format!(
        "booting {device} stalled at stage {stage}: {} didn't return within {} (device state: {state}). \
         The simulator service may be wedged: restart it with `{RESTART_SERVICE}` (it starts again on the next call), \
         then stop the device with {shutdown} and boot it again; `--timeout` sets the deadline",
        stage.call(),
        secs(after),
    )
}

/// The error for a connect or boot refused because `calls`, abandoned earlier at their deadline,
/// are still blocked in the simulator service.
pub fn still_stuck(stage: Stage, calls: &[String]) -> String {
    format!(
        "not {}: the previous attempt is still stuck in the simulator service ({} abandoned at its deadline and not \
         returned yet). Restart the service with `{RESTART_SERVICE}` (it starts again on the next call), or wait for it to \
         answer, then try again",
        match stage {
            Stage::Service => "connecting to the simulator service",
            _ => "booting",
        },
        calls.join(", "),
    )
}

/// The error for a boot whose wait ran out: how far it got, what it last saw, and what to try.
pub fn timed_out(udid: &str, after: Duration, seen: &Seen) -> String {
    let state = seen.state.as_deref().unwrap_or("unknown");
    let finished = match seen.boot_finished {
        Some(true) => "came",
        Some(false) => "never came",
        None => "not reported by the service",
    };
    let yes = |b: bool| if b { "yes" } else { "no" };
    format!(
        "device {udid} did not finish booting within {}: last stage {} ({}), last state {state}, boot_finished {finished}, \
         display {}, surface {}. Give it longer with `--timeout <seconds>`, check host load with `simee doctor`, \
         or stop it with `simee shutdown {udid}`",
        secs(after),
        seen.stage,
        seen.stage.reached(),
        yes(seen.display),
        yes(seen.surface),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// A simulator service whose calls never return (a wedged CoreSimulatorService).
    struct Wedged(mpsc::Receiver<()>);

    impl Wedged {
        fn boot(self) -> Result<(), String> {
            self.0.recv().ok();
            Ok(())
        }
    }

    #[test]
    fn a_service_that_never_returns_hits_the_deadline() {
        let (_never, rx) = mpsc::channel();
        let service = Wedged(rx);
        static W: Watchdog = Watchdog::new();
        let started = Instant::now();
        let r = W.within("svc", "boot ABC", IfStuck::Refuse, Duration::from_millis(50), move || service.boot());
        assert_eq!(r, Err(Overran::Deadline));
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(50) && took < Duration::from_secs(5), "{took:?}");
        let msg = hung(Stage::BootRequested, Some("ABC"), Some("Booting"), Duration::from_millis(50));
        for part in ["stage boot_requested", "bootWithOptions:", "Booting", RESTART_SERVICE, "simee shutdown ABC", "--timeout"] {
            assert!(msg.contains(part), "{part} in {msg}");
        }
    }

    #[test]
    fn a_call_that_answers_in_time_returns_its_answer() {
        static W: Watchdog = Watchdog::new();
        assert_eq!(W.within("svc", "x", IfStuck::Refuse, Duration::from_secs(5), || 7), Ok(7));
        assert!(W.stuck("svc").is_empty(), "a call that answered leaves nothing behind");
    }

    #[test]
    fn a_call_that_panics_is_lost_not_a_timeout() {
        static W: Watchdog = Watchdog::new();
        let r: Result<(), Overran> = W.within("svc", "x", IfStuck::Refuse, Duration::from_secs(5), || panic!("boom"));
        assert!(matches!(r, Err(Overran::Lost(_))), "{r:?}");
        assert!(W.stuck("svc").is_empty());
    }

    /// Waits (up to 5 s) until `w` has nothing stuck on `service`.
    fn until_unstuck(w: &Watchdog, service: &str) {
        let end = Instant::now() + Duration::from_secs(5);
        while !w.stuck(service).is_empty() {
            assert!(Instant::now() < end, "still stuck: {:?}", w.stuck(service));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_retry_while_an_abandoned_call_is_still_blocked_is_refused_at_once() {
        static W: Watchdog = Watchdog::new();
        let (release, rx) = mpsc::channel();
        let service = Wedged(rx);
        let r = W.within("svc", "boot ABC", IfStuck::Refuse, Duration::from_millis(20), move || service.boot());
        assert_eq!(r, Err(Overran::Deadline));
        assert_eq!(W.stuck("svc"), ["boot ABC"]);
        assert!(W.outstanding("boot ABC") && !W.outstanding("boot DEF"));
        // A second connect or boot on the same service: refused without a thread or a wait.
        let started = Instant::now();
        let r = W.within("svc", "connect", IfStuck::Refuse, Duration::from_secs(60), || unreachable!("never started"));
        assert_eq!(r, Err::<(), _>(Overran::Stuck(vec!["boot ABC".into()])));
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
        // Another service, and a cleanup that proceeds anyway, still run.
        assert_eq!(W.within("other", "connect", IfStuck::Refuse, Duration::from_secs(5), || 1), Ok(1));
        assert_eq!(W.within("svc", "shutdown ABC", IfStuck::Proceed, Duration::from_secs(5), || 2), Ok(2));
        // The service answers at last: the call is no longer counted and a retry runs.
        release.send(()).expect("release");
        until_unstuck(&W, "svc");
        assert!(!W.outstanding("boot ABC"));
        assert_eq!(W.within("svc", "connect", IfStuck::Refuse, Duration::from_secs(5), || 3), Ok(3));
        let msg = still_stuck(Stage::BootRequested, &["boot ABC".into()]);
        for part in ["not booting", "previous attempt is still stuck", "boot ABC", RESTART_SERVICE] {
            assert!(msg.contains(part), "{part} in {msg}");
        }
        assert!(still_stuck(Stage::Service, &["connect".into()]).contains("not connecting to the simulator service"));
    }

    #[test]
    fn an_abandoned_call_that_panics_later_is_no_longer_counted() {
        static W: Watchdog = Watchdog::new();
        let (release, rx) = mpsc::channel::<()>();
        let r: Result<(), Overran> = W.within("svc", "boot ABC", IfStuck::Refuse, Duration::from_millis(20), move || {
            rx.recv().ok();
            panic!("the service failed late")
        });
        assert_eq!(r, Err(Overran::Deadline));
        release.send(()).expect("release");
        until_unstuck(&W, "svc");
    }

    #[test]
    fn a_budget_carries_its_deadline_across_the_steps() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let b = Budget::new(t0, s(10));
        // The connect took 4 s: the boot call gets the 6 s left, not a fresh 10.
        assert_eq!(b.left_at(t0 + s(4)), s(6));
        // The boot call took 5 s: the wait gets 1 s.
        assert_eq!(b.left_at(t0 + s(9)), s(1));
        assert!(!b.over_at(t0 + s(9)) && b.over_at(t0 + s(10)));
        assert_eq!(b.left_at(t0 + s(30)), Duration::ZERO, "never negative");
        assert_eq!(b.total, s(10), "messages name the whole budget");
        // A device of a `boot_many` starting after a 3 s connect made for the whole call.
        let c = Budget::charged(t0 + s(3), s(10), s(3));
        assert_eq!(c.deadline, t0 + s(10));
        assert_eq!(Budget::charged(t0, s(10), s(60)).left_at(t0), Duration::ZERO);
    }

    #[test]
    fn a_slow_connect_leaves_the_boot_only_the_rest_of_the_budget() {
        static W: Watchdog = Watchdog::new();
        // Wide margins: a busy Windows runner overslept a 200 ms sleep by more than 100 ms.
        let total = Duration::from_secs(2);
        let started = Instant::now();
        let b = Budget::new(started, total);
        // The connect answers late, after 1 s; the boot then wedges. A budget of its own would end it after 3 s.
        let connect = W.within("svc", "connect", IfStuck::Refuse, b.left(), || std::thread::sleep(Duration::from_secs(1)));
        assert_eq!(connect, Ok(()));
        let (_never, rx) = mpsc::channel();
        let service = Wedged(rx);
        let boot = W.within("svc", "boot ABC", IfStuck::Refuse, b.left(), move || service.boot());
        assert_eq!(boot, Err(Overran::Deadline));
        let took = started.elapsed();
        assert!(took >= total && took < total + Duration::from_millis(900), "one budget, not two: {took:?}");
    }

    #[test]
    fn a_stalled_connect_names_the_service_stage_and_an_unknown_device() {
        let msg = hung(Stage::Service, None, None, Duration::from_secs(120));
        assert!(msg.contains("stage service") && msg.contains("sharedServiceContextForDeveloperDir:"), "{msg}");
        assert!(msg.contains("within 120s") && msg.contains("device state: unknown") && msg.contains("simee shutdown <udid>"), "{msg}");
    }

    fn sample(state: &str, booted: bool, finished: Option<bool>, display: bool, surface: bool) -> Sample {
        Sample { state: state.into(), booted, boot_finished: finished, display, surface }
    }

    #[test]
    fn a_boot_walks_the_stages_once_each_in_order() {
        let mut seen = Seen::at(Stage::BootRequested);
        assert!(seen.observe(&sample("Booting", false, Some(false), false, false)).is_empty());
        assert_eq!(seen.observe(&sample("Booted", true, Some(true), false, false)), [Stage::BootStatus]);
        assert_eq!(seen.observe(&sample("Booted", true, Some(true), true, true)), [Stage::Display, Stage::FirstSurface]);
        assert!(seen.ready());
        assert!(seen.observe(&sample("Booted", true, Some(true), true, true)).is_empty(), "no stage twice");
    }

    #[test]
    fn booted_without_boot_status_counts_as_finished() {
        let mut seen = Seen::at(Stage::BootRequested);
        assert_eq!(seen.observe(&sample("Booted", true, None, true, false)), [Stage::BootStatus, Stage::Display]);
        assert!(!seen.ready());
    }

    #[test]
    fn the_timeout_message_lists_the_stages_seen() {
        let mut seen = Seen::at(Stage::BootRequested);
        seen.observe(&sample("Booting", false, Some(false), false, false));
        let msg = timed_out("ABC", Duration::from_secs(300), &seen);
        for part in [
            "within 300s",
            "last stage boot_requested",
            "last state Booting",
            "boot_finished never came",
            "display no",
            "surface no",
            "--timeout",
            "simee doctor",
            "simee shutdown ABC",
        ] {
            assert!(msg.contains(part), "{part} in {msg}");
        }
        seen.observe(&sample("Booted", true, Some(true), true, false));
        let msg = timed_out("ABC", Duration::from_secs(300), &seen);
        assert!(
            msg.contains("last stage display") && msg.contains("boot_finished came") && msg.contains("display yes, surface no"),
            "{msg}"
        );
    }

    #[test]
    fn a_wait_with_no_look_says_the_state_is_unknown() {
        let msg = timed_out("ABC", Duration::from_millis(1500), &Seen::at(Stage::BootRequested));
        assert!(msg.contains("within 1.5s") && msg.contains("last state unknown") && msg.contains("not reported"), "{msg}");
    }

    #[test]
    fn stages_count_up_to_the_total() {
        let done: Vec<u64> = Stage::ALL.iter().map(|s| s.done()).collect();
        assert_eq!(done, [1, 2, 3, 4, 5]);
        assert_eq!(Stage::FirstSurface.done(), Stage::TOTAL);
    }
}
