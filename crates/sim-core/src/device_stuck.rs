//! What `boot`, `shutdown` and `delete` do with an iOS device in a state none of them can act on
//! (`Creating`, `Shutting Down`, `Unknown`), and the refusal each gives (#2381): every one names
//! the state and a way out, so the user doesn't go round between three commands that all fail.

use std::time::Duration;

use crate::device::DeviceState;
use crate::park::{self, Proc, Row};

/// How long `boot` waits for a `Shutting Down` device to reach `Shutdown` before it gives up.
pub const BOOT_WAITS_FOR_SHUTDOWN: Duration = Duration::from_secs(20);

/// The command that restarts the simulator service (the last way out), and what it costs.
pub const SERVICE_RESTART: &str =
    "`launchctl kickstart -k user/$(id -u)/com.apple.CoreSimulator.CoreSimulatorService` (it shuts down every simulator on this Mac)";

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
            format!("{udid} --set {}", crate::apple_setup::quote(&set.to_string_lossy()))
        }
        _ => udid.to_owned(),
    }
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
        "{name} is still {} after a forced shutdown; restart the simulator service with {SERVICE_RESTART}, then `simee delete {udid}` \
         or `simee boot {udid}`",
        now.as_str()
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
         restart the simulator service with {SERVICE_RESTART}",
        state.as_str()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const UDID: &str = "5F0D";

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
                 service with `launchctl kickstart -k user/$(id -u)/com.apple.CoreSimulator.CoreSimulatorService` (it shuts down \
                 every simulator on this Mac)"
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
        assert!(why.starts_with("P is still Unknown after a forced shutdown; restart the simulator service with `launchctl kickstart -k"));
        assert!(why.ends_with("then `simee delete 5F0D` or `simee boot 5F0D`"), "{why}");
    }
}
