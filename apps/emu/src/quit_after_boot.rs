//! `-quit-after-boot <timeout>` (#3594): stock's boot test. The emulator quits with status 0 as
//! soon as the guest reports boot completed, so a CI script can time a boot or check that an image
//! boots at all. Builds and tests on any host.
//!
//! What stock 37.2.13 does, measured on lane AVDs of API 36 (`emulator -avd <name> -no-window
//! -no-snapshot -quit-after-boot N`): with N = 300 it logged `Boot completed in 90931 ms` and exited
//! 0 two seconds later; with N = 15 and N = 1 the boots took 28.5 s and 19.6 s and each still ran
//! to boot completed and exited 0. Its help's "or after timeout in seconds" never ended a boot
//! early, so emu doesn't either: a script that passes a short value expecting a quit at boot keeps
//! working. The value is checked as stock checks it (a positive number, else stock's error and
//! status 1).
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// How often the watcher looks at the boot flag: it only runs until the boot completes.
const TICK: Duration = Duration::from_millis(100);

/// Stock's error for a value that isn't a positive number of seconds (`-quit-after-boot 0`,
/// `-quit-after-boot abc`), word for word.
pub const BAD_VALUE: &str = "-quit-after-boot must be followed by a positive timeout in seconds";

/// The exit status when it quits: stock's.
pub const CODE: i32 = 0;

/// Whether the watcher stopped the machine, so the exit takes [`CODE`].
static QUIT: AtomicBool = AtomicBool::new(false);

/// Parses the value: whole seconds above 0, else [`BAD_VALUE`].
pub fn parse(value: &str) -> Result<u32, String> {
    value.parse::<u32>().ok().filter(|&s| s > 0).ok_or_else(|| BAD_VALUE.to_string())
}

/// Software mode's guest has no boot-completed event to emu yet, so the flag can't be honored
/// there: `Ok` after a line on stderr, or with `-strict-flags` an error, since booting anyway would
/// leave the script that asked waiting on a guest that never exits.
#[cfg_attr(not(soft), allow(dead_code))]
pub fn in_software_mode(asked: bool, strict: bool) -> Result<(), String> {
    match (asked, strict) {
        (false, _) => Ok(()),
        (true, true) => Err(SOFTWARE_STRICT.to_string()),
        (true, false) => {
            eprintln!("emu: not implemented in software mode, ignored: -quit-after-boot");
            Ok(())
        }
    }
}

/// The `-strict-flags` refusal in software mode.
const SOFTWARE_STRICT: &str = "-strict-flags: emu doesn't implement -quit-after-boot in software mode (docs/android.md, SDK emulator flags; without -strict-flags it is ignored with a warning)";

/// What ended the wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The guest booted: quit.
    Booted,
    /// The machine stopped for another reason first (a signal, `kill`, power-off).
    Stopped,
}

/// Waits until `booted` or `stopped` says so, looking every `tick`.
pub fn wait(booted: impl Fn() -> bool, stopped: impl Fn() -> bool, tick: Duration) -> Outcome {
    loop {
        if booted() {
            return Outcome::Booted;
        }
        if stopped() {
            return Outcome::Stopped;
        }
        std::thread::sleep(tick);
    }
}

/// The exit status the quit chose, if it stopped the machine.
pub fn code() -> Option<i32> {
    QUIT.load(Ordering::SeqCst).then_some(CODE)
}

/// Starts the watcher: once the guest boots (`booted`) it says so on stderr, marks the exit as
/// its own and calls `stop` (the console's `kill` path). `stopping` ends it without a quit.
pub fn start(
    booted: std::sync::Arc<AtomicBool>,
    stopping: std::sync::Arc<AtomicBool>,
    stop: impl FnOnce() + Send + 'static,
) -> std::io::Result<()> {
    std::thread::Builder::new().name("quit-after-boot".into()).spawn(move || {
        if wait(|| booted.load(Ordering::Acquire), || stopping.load(Ordering::SeqCst), TICK) == Outcome::Booted {
            QUIT.store(true, Ordering::SeqCst);
            eprintln!("emu: -quit-after-boot: boot completed, quitting");
            stop();
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// Software mode can't honor the flag: `-strict-flags` refuses it rather than booting a guest
    /// that never exits; without it the flag is ignored.
    #[test]
    fn strict_flags_refuses_it_in_software_mode() {
        assert_eq!(in_software_mode(true, true), Err(SOFTWARE_STRICT.to_string()));
        assert!(SOFTWARE_STRICT.starts_with("-strict-flags: emu doesn't implement -quit-after-boot"));
        assert_eq!(in_software_mode(true, false), Ok(()));
        assert_eq!(in_software_mode(false, true), Ok(()));
    }

    /// Stock 37.2.13 refused `0` (and `abc`) with this text and status 1.
    #[test]
    fn the_value_is_a_positive_number_of_seconds() {
        assert_eq!(parse("5"), Ok(5));
        assert_eq!(parse("300"), Ok(300));
        for bad in ["0", "abc", "-1", "1.5", "", " 5", "5s"] {
            assert_eq!(parse(bad), Err(BAD_VALUE.to_string()), "{bad:?}");
        }
        assert_eq!(BAD_VALUE, "-quit-after-boot must be followed by a positive timeout in seconds");
    }

    #[test]
    fn the_wait_ends_when_the_guest_boots() {
        let looks = Cell::new(0);
        let booted = || {
            looks.set(looks.get() + 1);
            looks.get() > 3
        };
        assert_eq!(wait(booted, || false, Duration::ZERO), Outcome::Booted);
        assert_eq!(looks.get(), 4);
    }

    #[test]
    fn a_boot_and_a_stop_seen_together_count_as_the_boot() {
        assert_eq!(wait(|| true, || true, Duration::ZERO), Outcome::Booted);
    }

    #[test]
    fn another_stop_ends_the_wait_without_a_quit() {
        assert_eq!(wait(|| false, || true, Duration::ZERO), Outcome::Stopped);
    }

    #[test]
    fn the_quit_exits_with_stocks_success_status() {
        assert_eq!(CODE, 0);
    }
}
