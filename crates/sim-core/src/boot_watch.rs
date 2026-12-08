//! An iOS boot's stages and deadline (#2380): the simulator service's blocking calls run on a
//! watchdog thread ([`within`]), the wait after them tracks how far the device got ([`Seen`]), and
//! a boot that runs out of time says which stage stalled and what to do ([`hung`], [`timed_out`]).

use std::fmt;
use std::sync::mpsc;
use std::time::Duration;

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

/// Why [`within`] has no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Overran {
    /// The deadline passed with the call still running; its thread is left to finish on its own.
    Deadline,
    /// The call's thread couldn't start, or panicked.
    Lost(String),
}

/// Runs `call` on its own thread and waits up to `timeout` for its answer. A call still running at
/// the deadline is abandoned, not stopped: its thread runs on (leaked) and drops its answer when
/// it comes. `call` must therefore own everything it touches and hold no lock a caller needs.
pub fn within<T: Send + 'static>(timeout: Duration, call: impl FnOnce() -> T + Send + 'static) -> Result<T, Overran> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("simee-watchdog".into())
        .spawn(move || {
            // The caller may have gone (the deadline passed): its answer is dropped.
            tx.send(call()).ok();
        })
        .map_err(|e| Overran::Lost(format!("couldn't start the watchdog thread: {e}")))?;
    match rx.recv_timeout(timeout) {
        Ok(answer) => Ok(answer),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(Overran::Deadline),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(Overran::Lost("the call panicked".into())),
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
        let started = Instant::now();
        let r = within(Duration::from_millis(50), move || service.boot());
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
        assert_eq!(within(Duration::from_secs(5), || 7), Ok(7));
    }

    #[test]
    fn a_call_that_panics_is_lost_not_a_timeout() {
        let r: Result<(), Overran> = within(Duration::from_secs(5), || panic!("boom"));
        assert!(matches!(r, Err(Overran::Lost(_))), "{r:?}");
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
