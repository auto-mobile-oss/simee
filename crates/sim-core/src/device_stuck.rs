//! What `boot`, `shutdown` and `delete` do with an iOS device in a state none of them can act on
//! (`Creating`, `Shutting Down`, `Unknown`), and the refusal each gives (#2381): every one names
//! the state and a way out, so the user doesn't go round between three commands that all fail.

use std::time::Duration;

use crate::device::DeviceState;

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
    format!("{name} can't boot: it was still shutting down after {} s; {}", waited.as_secs(), stuck(udid, now))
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
        assert!(why.starts_with("P can't boot: it was still shutting down after 20 s; it is in state Shutting Down;"), "{why}");
        assert!(why.contains("`simee shutdown 5F0D --force`"), "{why}");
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
