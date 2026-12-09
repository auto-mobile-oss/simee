//! What `boot`, `shutdown` and `delete` do with an iOS device in a state none of them can act on
//! (`Creating`, `Shutting Down`, `Unknown`), and the refusal each gives (#2381): every one names
//! the state and a way out, so the user doesn't go round between three commands that all fail.

use std::time::Duration;

use crate::device::DeviceState;
use crate::park::{self, Proc, Row};

/// How long `boot` waits for a `Shutting Down` device to reach `Shutdown` before it gives up.
pub const BOOT_WAITS_FOR_SHUTDOWN: Duration = Duration::from_secs(20);

/// The command that restarts the simulator service (the last way out, [`RESTART_SERVICE`]), and
/// what it costs.
///
/// [`RESTART_SERVICE`]: crate::boot_watch::RESTART_SERVICE
pub fn service_restart() -> String {
    format!("`{}` (it shuts down every simulator on this Mac)", crate::boot_watch::RESTART_SERVICE)
}

/// What `boot` does first, by the device's state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootStart {
    /// Booted already: only the wait for its display.
    Booted,
    /// Ask the service to boot it (`Shutdown`, or `Booting`, which the service answers itself).
    Boot,
    /// Wait up to [`BOOT_WAITS_FOR_SHUTDOWN`] for it to reach `Shutdown`, then boot.
    WaitForShutdown,
    /// Refuse with this message: the service would only answer "current state".
    Refuse(String),
}

/// `boot`'s first step for device `name` (`udid`) in `state`.
pub fn boot_start(name: &str, udid: &str, state: DeviceState) -> BootStart {
    match state {
        DeviceState::Booted => BootStart::Booted,
        DeviceState::Shutdown | DeviceState::Booting => BootStart::Boot,
        DeviceState::ShuttingDown => BootStart::WaitForShutdown,
        DeviceState::Creating | DeviceState::Unknown => BootStart::Refuse(format!("{name} can't boot: {}", stuck(udid, state))),
    }
}

/// `boot`'s refusal when a `Shutting Down` device is still not shut down after `waited`; `now` is
/// its state then.
pub fn boot_gave_up(name: &str, udid: &str, waited: Duration, now: DeviceState) -> String {
    format!("{name} can't boot: it was still shutting down after {:.1} s; {}", waited.as_secs_f32(), stuck(udid, now))
}

/// How a command names device `udid` whose data directory is `data_path` (`<set>/<UDID>/data`):
/// the UDID alone in the default set (`<home>/Library/Developer/CoreSimulator/Devices`), else the
/// UDID and `--set <set>`, so advice to run a command finds the device in a custom set.
pub fn device_arg(udid: &str, data_path: &str, home: Option<&str>) -> String {
    let set = std::path::Path::new(data_path).parent().and_then(std::path::Path::parent);
    let default = home.map(|h| std::path::Path::new(h).join("Library/Developer/CoreSimulator/Devices"));
    match set {
        Some(set) if !set.as_os_str().is_empty() && default.as_deref() != Some(set) => {
            format!("{udid} --set {}", crate::shell::quote(&set.to_string_lossy()))
        }
        _ => udid.to_owned(),
    }
}

/// How long `shutdown --force` gives a step that calls into the device before the sweep (CarPlay's
/// detach before a shutdown) to answer before it goes on without it (#2800): a stopped or wedged
/// `launchd_sim` never answers the service's synchronous calls, and the sweep that stops it must
/// still run.
pub const FORCE_BEFORE_SWEEP: Duration = Duration::from_secs(5);

/// Runs `step` on its own thread and waits up to `within` for its answer: `None` when it hasn't
/// answered by then, or no thread could be started (#2800). A step that overran is left running
/// on its thread and its late answer is dropped: `shutdown --force` goes on to the sweep, which
/// stops the process the step was waiting on.
pub fn bounded<T: Send + 'static>(within: Duration, step: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("simee-force-step".into())
        .spawn(move || {
            let _ = tx.send(step());
        })
        .ok()?;
    rx.recv_timeout(within).ok()
}

/// How long `shutdown --force` gives a device's `launchd_sim` to exit after SIGTERM before every
/// process recorded from its tree that still runs gets SIGKILL.
pub const FORCE_TERM_GRACE: Duration = Duration::from_secs(2);

/// What `shutdown --force` records before it signals the device's `launchd_sim` (`root`): the
/// root and each of its descendants in `table`, root first, by pid and start time, so the kill
/// after the grace period reaches the processes SIGKILL on the root alone would leave running
/// (re-parented to the host's launchd), and only them. Empty when `root` isn't in `table` (it
/// has exited) or is pid 1 or below. Never by name.
pub fn force_kill_record(table: &[Row], root: i32) -> Vec<Proc> {
    let Some(r) = table.iter().find(|r| r.pid == root).filter(|_| root > 1) else {
        return Vec::new();
    };
    std::iter::once(Proc::from(r)).chain(park::descendants(table, root).iter().filter(|d| d.pid > 1).map(Proc::from)).collect()
}

/// Of the processes `recorded` ([`force_kill_record`]), the pids to SIGKILL after the grace
/// period: each one a fresh read (`now`) shows still running with the same start time. A pid that
/// exited, or was reused by a process started since, is left alone.
pub fn force_kill_survivors(recorded: &[Proc], mut now: impl FnMut(i32) -> Option<Row>) -> Vec<i32> {
    recorded.iter().filter(|p| p.pid > 1 && now(p.pid).is_some_and(|r| r.start == p.start)).map(|p| p.pid).collect()
}

/// A signal `shutdown --force` sends to a recorded process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sig {
    Term,
    Kill,
}

/// What `shutdown --force` ([`force_stop`]) does on the host: the device's service calls and the
/// host's process table. The real one is the simulator service and the kernel; the tests' is a
/// fake.
pub trait ForceHost {
    /// The answer of the service's own shutdown call.
    type Asked;
    /// One read of the host's process table.
    fn table(&mut self) -> Vec<Row>;
    /// A fresh read of one process, `None` once it has exited.
    fn row(&mut self, pid: i32) -> Option<Row>;
    /// Sends `sig` to `pid` (a failure, such as the process having exited, is ignored).
    fn signal(&mut self, pid: i32, sig: Sig);
    /// Waits `d`.
    fn pause(&mut self, d: Duration);
    /// The service's own shutdown call, bounded.
    fn ask_service(&mut self) -> Self::Asked;
    /// Whether the device reaches Shutdown within the host's settle bound.
    fn settled(&mut self) -> bool;
}

/// What a sweep of a device's recorded process tree did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    /// Processes recorded from the tree before the service was asked.
    pub recorded: usize,
    /// Of those, the ones still running (same pid and start time) after the service's call: each got SIGTERM.
    pub swept: usize,
    /// Of the swept, the ones still running after [`FORCE_TERM_GRACE`]: each got SIGKILL.
    pub killed: usize,
}

/// What `shutdown --force` did: the service's answer, the sweep, and whether the device reached
/// Shutdown.
#[derive(Debug)]
pub struct Forced<A> {
    pub asked: A,
    pub swept: Swept,
    pub shut_down: bool,
}

/// `shutdown --force` on a device whose `launchd_sim` is `root` (`None`: none found): records the
/// tree by pid and start time BEFORE the service is asked, because a service that shuts the device
/// down itself takes `launchd_sim` with it and leaves its SpringBoard, apps and daemons running,
/// re-parented to the host's launchd, where no parent link finds them again. Then asks the
/// service, gives the device the settle bound to reach Shutdown, and whatever the service
/// answered (done, an error or a timeout) sweeps every recorded process still running with the
/// same start time ([`sweep`]). A device not yet shut down gets the settle bound once more after
/// a sweep that found something.
pub fn force_stop<H: ForceHost>(host: &mut H, root: Option<i32>) -> Forced<H::Asked> {
    let recorded = match root {
        Some(root) => force_kill_record(&host.table(), root),
        None => Vec::new(),
    };
    let asked = host.ask_service();
    let settled = host.settled();
    let swept = sweep(host, &recorded);
    let shut_down = settled || (swept.swept > 0 && host.settled());
    Forced { asked, swept, shut_down }
}

/// Stops each process of `recorded` ([`force_kill_record`]) still running with the same start
/// time: SIGTERM, up to [`FORCE_TERM_GRACE`] for them to exit, then SIGKILL to each still running
/// as recorded. A pid that exited, or was reused by a process started since, is left alone.
pub fn sweep(host: &mut impl ForceHost, recorded: &[Proc]) -> Swept {
    const STEP: Duration = Duration::from_millis(100);
    let alive = force_kill_survivors(recorded, |pid| host.row(pid));
    for &pid in &alive {
        host.signal(pid, Sig::Term);
    }
    let mut left = alive.clone();
    let mut waited = Duration::ZERO;
    while !left.is_empty() && waited < FORCE_TERM_GRACE {
        host.pause(STEP);
        waited += STEP;
        left = force_kill_survivors(recorded, |pid| host.row(pid));
    }
    for &pid in &left {
        host.signal(pid, Sig::Kill);
    }
    Swept { recorded: recorded.len(), swept: alive.len(), killed: left.len() }
}

/// Why `delete` refuses device `name` (`udid`) in `state`; `None` once it is shut down.
pub fn delete_refusal(name: &str, udid: &str, state: DeviceState) -> Option<String> {
    match state {
        DeviceState::Shutdown => None,
        DeviceState::Booted | DeviceState::Booting => {
            Some(format!("{name} is {}; shut it down first: `simee shutdown {udid}`", state.as_str().to_lowercase()))
        }
        DeviceState::ShuttingDown | DeviceState::Creating | DeviceState::Unknown => {
            Some(format!("{name} can't be deleted yet: {}", stuck(udid, state)))
        }
    }
}

/// Advice to add to a failed plain `shutdown` of device `udid`, now in `state`: `None` when the
/// state isn't one `--force` is for.
pub fn shutdown_advice(udid: &str, state: DeviceState) -> Option<String> {
    is_stuck(state).then(|| stuck(udid, state))
}

/// `shutdown --force`'s error when device `name` (`udid`) is still not shut down after the service
/// was asked and its `launchd_sim` stopped; `now` is its state then.
pub fn force_failed(name: &str, udid: &str, now: DeviceState) -> String {
    format!(
        "{name} is still {} after a forced shutdown; restart the simulator service with {}, then `simee delete {udid}` \
         or `simee boot {udid}`",
        now.as_str(),
        service_restart()
    )
}

/// Whether `state` is one only `shutdown --force` (or a service restart) gets a device out of.
pub fn is_stuck(state: DeviceState) -> bool {
    matches!(state, DeviceState::Creating | DeviceState::ShuttingDown | DeviceState::Unknown)
}

/// The state and the way out: force it down, then delete it, or restart the service.
fn stuck(udid: &str, state: DeviceState) -> String {
    let wait = if state == DeviceState::ShuttingDown { "wait for it to finish, or if it stays there run " } else { "run " };
    format!(
        "it is in state {}; {wait}`simee shutdown {udid} --force`, then `simee delete {udid}` if you want it gone. If that fails, \
         restart the simulator service with {}",
        state.as_str(),
        service_restart()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const UDID: &str = "5F0D";

    #[test]
    fn a_step_that_never_answers_is_abandoned_at_its_bound() {
        // A device call blocked on a stopped launchd_sim (#2800): it answers only once released.
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let started = std::time::Instant::now();
        let answer = bounded(Duration::from_millis(200), move || blocked.recv().is_ok());
        let took = started.elapsed();
        assert_eq!(answer, None);
        assert!(took >= Duration::from_millis(200) && took < Duration::from_secs(5), "{took:?}");
        drop(release);
    }

    #[test]
    fn a_step_that_answers_in_time_gives_its_answer() {
        assert_eq!(bounded(Duration::from_secs(5), || 7), Some(7));
        assert!(FORCE_BEFORE_SWEEP < Duration::from_secs(10), "the bound stays a few seconds");
    }

    #[test]
    fn boot_waits_only_for_shutting_down_and_refuses_creating_and_unknown() {
        assert_eq!(boot_start("P", UDID, DeviceState::Booted), BootStart::Booted);
        assert_eq!(boot_start("P", UDID, DeviceState::Shutdown), BootStart::Boot);
        assert_eq!(boot_start("P", UDID, DeviceState::Booting), BootStart::Boot);
        assert_eq!(boot_start("P", UDID, DeviceState::ShuttingDown), BootStart::WaitForShutdown);
        for state in [DeviceState::Creating, DeviceState::Unknown] {
            let BootStart::Refuse(why) = boot_start("P", UDID, state) else { panic!("{state:?} boots") };
            assert!(
                why.starts_with(&format!("P can't boot: it is in state {}; run `simee shutdown 5F0D --force`", state.as_str())),
                "{why}"
            );
            assert!(why.contains("simee delete 5F0D") && why.contains("CoreSimulatorService"), "{why}");
        }
    }

    #[test]
    fn a_boot_that_waited_says_how_long_and_the_way_out() {
        let why = boot_gave_up("P", UDID, BOOT_WAITS_FOR_SHUTDOWN, DeviceState::ShuttingDown);
        assert!(why.starts_with("P can't boot: it was still shutting down after 20.0 s; it is in state Shutting Down;"), "{why}");
        assert!(why.contains("`simee shutdown 5F0D --force`"), "{why}");
        // Less than a second of the boot's budget left reads as what was waited, not "0 s".
        let why = boot_gave_up("P", UDID, Duration::from_millis(400), DeviceState::ShuttingDown);
        assert!(why.contains("after 0.4 s;"), "{why}");
    }

    #[test]
    fn device_arg_adds_set_only_outside_the_default_set() {
        let home = Some("/Users/me");
        assert_eq!(device_arg(UDID, "/Users/me/Library/Developer/CoreSimulator/Devices/5F0D/data", home), "5F0D");
        assert_eq!(device_arg(UDID, "/farm/sets/a/5F0D/data", home), "5F0D --set /farm/sets/a");
        assert_eq!(device_arg(UDID, "/farm/my sets/5F0D/data", home), "5F0D --set '/farm/my sets'");
        // No HOME: every set is named, the default one too.
        assert_eq!(
            device_arg(UDID, "/Users/me/Library/Developer/CoreSimulator/Devices/5F0D/data", None),
            "5F0D --set /Users/me/Library/Developer/CoreSimulator/Devices"
        );
        assert_eq!(device_arg(UDID, "", home), "5F0D");
        // The advice built from it carries the set into every command it names.
        let why = shutdown_advice(&device_arg(UDID, "/farm/a/5F0D/data", home), DeviceState::Unknown).expect("advice");
        assert!(why.contains("`simee shutdown 5F0D --set /farm/a --force`") && why.contains("`simee delete 5F0D --set /farm/a`"), "{why}");
    }

    fn row(pid: i32, ppid: i32, s: u64) -> Row {
        Row { pid, ppid, start: park::Start { s, us: 0 }, stopped: false }
    }

    /// Two devices' trees under the host's launchd (1): device A's launchd_sim 100 with
    /// SpringBoard 110 and an app 120 under it, device B's launchd_sim 200 with its SpringBoard
    /// 210, and an unrelated host process 300.
    fn table() -> Vec<Row> {
        vec![row(1, 0, 1), row(100, 1, 10), row(110, 100, 11), row(120, 110, 12), row(200, 1, 20), row(210, 200, 21), row(300, 1, 30)]
    }

    #[test]
    fn force_kill_records_the_root_and_its_descendants_only() {
        let pids: Vec<i32> = force_kill_record(&table(), 100).iter().map(|p| p.pid).collect();
        assert_eq!(pids, [100, 110, 120], "device B's tree and host processes are left out");
        let b: Vec<i32> = force_kill_record(&table(), 200).iter().map(|p| p.pid).collect();
        assert_eq!(b, [200, 210]);
        assert_eq!(force_kill_record(&table(), 999), [], "a root that has exited records nothing");
        assert_eq!(force_kill_record(&table(), 1), [], "never the host's launchd");
    }

    #[test]
    fn force_kill_survivors_skip_exited_and_reused_pids() {
        let recorded = force_kill_record(&table(), 100);
        // After the grace: the root exited, SpringBoard 110 re-parented to launchd and still
        // runs, and pid 120 now names a process started later (reused).
        let after = [row(1, 0, 1), row(110, 1, 11), row(120, 1, 99), row(200, 1, 20), row(210, 200, 21)];
        let now = |pid: i32| after.iter().find(|r| r.pid == pid).copied();
        assert_eq!(force_kill_survivors(&recorded, now), [110]);
        // Everything still running as recorded: all of it, root first.
        let same = table();
        assert_eq!(force_kill_survivors(&recorded, |pid| same.iter().find(|r| r.pid == pid).copied()), [100, 110, 120]);
        assert_eq!(force_kill_survivors(&recorded, |_| None), [] as [i32; 0]);
    }

    /// A host for [`force_stop`]: `procs` is the process table, `log` what was called in order.
    /// `service_shuts_down`: the service's call shuts the device down itself, taking only its
    /// launchd_sim (100) and re-parenting the rest of the tree to launchd, as #2381's device
    /// showed. `ignores_term`: pids SIGTERM leaves running.
    struct Fake {
        procs: Vec<Row>,
        log: Vec<String>,
        service_shuts_down: bool,
        shut_down: bool,
        ignores_term: Vec<i32>,
    }

    impl Fake {
        fn new(service_shuts_down: bool) -> Fake {
            Fake { procs: table(), log: Vec::new(), service_shuts_down, shut_down: false, ignores_term: Vec::new() }
        }

        fn exit(&mut self, pid: i32) {
            self.procs.retain(|r| r.pid != pid);
            for r in &mut self.procs {
                if r.ppid == pid {
                    r.ppid = 1;
                }
            }
            if pid == 100 {
                self.shut_down = true;
            }
        }
    }

    impl ForceHost for Fake {
        type Asked = Result<(), &'static str>;
        fn table(&mut self) -> Vec<Row> {
            self.log.push("table".into());
            self.procs.clone()
        }
        fn row(&mut self, pid: i32) -> Option<Row> {
            self.procs.iter().find(|r| r.pid == pid).copied()
        }
        fn signal(&mut self, pid: i32, sig: Sig) {
            self.log.push(format!("{sig:?} {pid}"));
            if sig == Sig::Kill || !self.ignores_term.contains(&pid) {
                self.exit(pid);
            }
        }
        fn pause(&mut self, _: Duration) {}
        fn ask_service(&mut self) -> Self::Asked {
            self.log.push("ask".into());
            if self.service_shuts_down {
                self.exit(100);
                Ok(())
            } else {
                Err("timed out")
            }
        }
        fn settled(&mut self) -> bool {
            self.shut_down
        }
    }

    #[test]
    fn force_records_the_tree_before_asking_and_sweeps_orphans_after_an_ok() {
        let mut host = Fake::new(true);
        let forced = force_stop(&mut host, Some(100));
        assert_eq!(forced.asked, Ok(()));
        assert!(forced.shut_down);
        assert_eq!(host.log[..2], ["table", "ask"], "recorded before the service call");
        // The service took launchd_sim; SpringBoard and the app, re-parented to launchd, are swept.
        assert_eq!(forced.swept, Swept { recorded: 3, swept: 2, killed: 0 });
        assert_eq!(host.log[2..], ["Term 110", "Term 120"]);
        assert!(host.procs.iter().all(|r| r.pid != 110 && r.pid != 120), "{:?}", host.procs);
        // Device B's tree and the host process are untouched.
        assert!([200, 210, 300].iter().all(|p| host.procs.iter().any(|r| r.pid == *p)));
    }

    #[test]
    fn force_kills_what_sigterm_leaves_and_skips_reused_pids() {
        let mut host = Fake::new(true);
        host.ignores_term = vec![110];
        // Recorded before the call; then 120 exits and its pid is reused by an unrelated process.
        let recorded = force_kill_record(&host.table(), 100);
        host.procs.retain(|r| r.pid != 120);
        host.procs.push(row(120, 1, 99));
        let _ = host.ask_service();
        assert_eq!(sweep(&mut host, &recorded), Swept { recorded: 3, swept: 1, killed: 1 });
        assert!(host.log.ends_with(&["Term 110".to_string(), "Kill 110".to_string()]), "{:?}", host.log);
        assert!(host.procs.iter().any(|r| r.pid == 120 && r.start.s == 99), "the reused pid is left alone");
    }

    #[test]
    fn force_stops_the_tree_when_the_service_fails_and_settles_again() {
        let mut host = Fake::new(false);
        let forced = force_stop(&mut host, Some(100));
        assert_eq!(forced.asked, Err("timed out"));
        assert!(forced.shut_down, "stopping launchd_sim shut it down");
        assert_eq!(forced.swept, Swept { recorded: 3, swept: 3, killed: 0 });
        assert_eq!(host.log, ["table", "ask", "Term 100", "Term 110", "Term 120"]);
        // No launchd_sim found: nothing recorded, nothing signaled, still asked.
        let mut host = Fake::new(false);
        let forced = force_stop(&mut host, None);
        assert_eq!((forced.swept, forced.shut_down), (Swept::default(), false));
        assert_eq!(host.log, ["ask"]);
    }

    #[test]
    fn delete_names_the_real_state_and_a_fix_for_each() {
        assert_eq!(delete_refusal("P", UDID, DeviceState::Shutdown), None);
        assert_eq!(
            delete_refusal("P", UDID, DeviceState::Booted).as_deref(),
            Some("P is booted; shut it down first: `simee shutdown 5F0D`")
        );
        assert_eq!(
            delete_refusal("P", UDID, DeviceState::Booting).as_deref(),
            Some("P is booting; shut it down first: `simee shutdown 5F0D`")
        );
        assert_eq!(
            delete_refusal("P", UDID, DeviceState::ShuttingDown).as_deref(),
            Some(
                "P can't be deleted yet: it is in state Shutting Down; wait for it to finish, or if it stays there run \
                 `simee shutdown 5F0D --force`, then `simee delete 5F0D` if you want it gone. If that fails, restart the simulator \
                 service with `killall -9 com.apple.CoreSimulator.CoreSimulatorService` (it shuts down every simulator on this Mac)"
            )
        );
        for state in [DeviceState::Creating, DeviceState::Unknown] {
            let why = delete_refusal("P", UDID, state).expect("refused");
            assert!(
                why.starts_with(&format!("P can't be deleted yet: it is in state {}; run `simee shutdown 5F0D --force`", state.as_str()))
            );
            assert!(!why.contains("is running"), "{why}");
        }
    }

    #[test]
    fn a_failed_shutdown_gets_advice_only_in_a_stuck_state() {
        for state in [DeviceState::Shutdown, DeviceState::Booting, DeviceState::Booted] {
            assert_eq!(shutdown_advice(UDID, state), None, "{state:?}");
            assert!(!is_stuck(state));
        }
        for state in [DeviceState::Creating, DeviceState::ShuttingDown, DeviceState::Unknown] {
            assert!(shutdown_advice(UDID, state).expect("advice").contains("`simee shutdown 5F0D --force`"), "{state:?}");
            assert!(is_stuck(state));
        }
    }

    #[test]
    fn a_failed_force_names_the_service_restart() {
        let why = force_failed("P", UDID, DeviceState::Unknown);
        assert!(why.starts_with("P is still Unknown after a forced shutdown; restart the simulator service with `killall -9 com"));
        assert!(why.contains(crate::boot_watch::RESTART_SERVICE) && why.contains("every simulator on this Mac"), "{why}");
        assert!(why.ends_with("then `simee delete 5F0D` or `simee boot 5F0D`"), "{why}");
    }
}
