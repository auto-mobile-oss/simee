//! Whether `exec {root: true}` can run as root on an Android device (#2474), and the line that
//! does it. Root is never assumed and never faked: a user build has no `su` the shell may use, and
//! a call that asked for root must not run as the shell user instead.
//!
//! Two ways exist on an image that has root: adbd already runs as root (`id -u` is 0, as after
//! `adb root`), or `su 0` (google_apis images, userdebug and eng builds) runs a command as it.

use crate::intent::quote;

/// How a command gets root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// adbd is root: the line runs as it is.
    Adbd,
    /// `su 0 sh -c '<line>'`.
    Su,
}

/// The one refusal for a device with no root: what is known about its build, `why` (the probe's
/// reason) and what to do.
pub fn refusal(build_type: &str, debuggable: &str, why: &str) -> String {
    let build = match build_type.trim() {
        "" => "an unknown build type".to_owned(),
        t => format!("ro.build.type={t}"),
    };
    let how = if debuggable.trim() == "1" {
        "this build is debuggable but `su` refused the shell user".to_owned()
    } else {
        "a user build has no `su` for the shell user".to_owned()
    };
    format!(
        "exec root: this device can't run a program as root ({build}; {how}; {why}). Nothing ran, and it was not run as the shell \
         user instead. Use a userdebug or eng image (a google_apis one, not google_apis_playstore), or call exec without root"
    )
}

/// Whether `text` is adb's own failure to reach the device (`error: device offline`, `device
/// 'X' not found`, `device unauthorized`, ...) and not what a command on it printed. A command
/// that isn't there (`su: inaccessible or not found`) is no adb failure: it means no root.
pub fn is_adb_failure(text: &str) -> bool {
    text.lines().map(str::trim).any(|l| {
        let l = l.strip_prefix("adb: ").unwrap_or(l);
        let l = l.strip_prefix("error: ").unwrap_or(l);
        l.starts_with("device offline")
            || l.starts_with("device unauthorized")
            || l.starts_with("device still authorizing")
            || (l.starts_with("device '") && l.ends_with("' not found"))
            || l.starts_with("no devices/emulators found")
            || l.starts_with("more than one device")
            || l.starts_with("closed")
            || l.starts_with("protocol fault")
            || l.starts_with("cannot connect to daemon")
            || l.starts_with("failed to check server version")
    })
}

/// The refusal for `exec {root: true}` on an iOS simulator: it has no root to ask for, and the
/// program must not run as the host user instead. `root: false` is fine.
pub fn refuse_on_ios(root: bool) -> Result<(), String> {
    if root {
        return Err(
            "exec root: root is Android only; an iOS simulator's programs run as the host user. Nothing ran. Call exec without root"
                .to_owned(),
        );
    }
    Ok(())
}

/// `line` as a command that runs as root by `access`.
pub fn wrap(access: Access, line: &str) -> String {
    match access {
        Access::Adbd => line.to_owned(),
        Access::Su => format!("su 0 sh -c {}", quote(line)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_refusal_says_nothing_ran_and_what_to_use() {
        let e = refusal("user", "0", "su answered: not found");
        assert!(e.contains("ro.build.type=user") && e.contains("user build") && e.contains("not run as the shell user"), "{e}");
        assert!(refusal("userdebug", "1", "x").contains("debuggable"));
        assert!(refusal("", "", "x").contains("unknown build type"));
    }

    #[test]
    fn adbs_own_failures_are_told_from_a_command_that_is_missing() {
        for t in [
            "error: device offline",
            "adb: device offline",
            "error: device 'emulator-5554' not found",
            "error: device unauthorized.\nThis adb server's $ADB_VENDOR_KEYS is not set",
            "error: no devices/emulators found",
            "error: more than one device/emulator",
        ] {
            assert!(is_adb_failure(t), "{t}");
        }
        for t in ["", "0", "2000", "/system/bin/sh: su: inaccessible or not found", "su: not found", "uid=2000(shell)"] {
            assert!(!is_adb_failure(t), "{t}");
        }
    }

    #[test]
    fn ios_refuses_root_and_runs_without_it() {
        let e = refuse_on_ios(true).expect_err("root on iOS");
        assert!(e.contains("root is Android only") && e.contains("Nothing ran"), "{e}");
        assert_eq!(refuse_on_ios(false), Ok(()));
    }

    #[test]
    fn su_gets_the_line_as_one_quoted_word() {
        assert_eq!(wrap(Access::Adbd, "id"), "id");
        assert_eq!(wrap(Access::Su, "echo 'a b'"), r"su 0 sh -c 'echo '\''a b'\'''");
    }
}
