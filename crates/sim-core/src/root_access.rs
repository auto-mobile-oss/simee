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

/// What `id -u` (the shell's) and `su 0 id -u` answered. `su` is `None` when `id -u` was already 0
/// and `su` wasn't asked.
pub fn decide(id: &str, su: Option<(bool, &str)>) -> Result<Access, String> {
    if id.trim() == "0" {
        return Ok(Access::Adbd);
    }
    match su {
        Some((true, out)) if out.trim() == "0" => Ok(Access::Su),
        Some((_, out)) => Err(format!("su answered: {}", out.trim().lines().next().unwrap_or("nothing"))),
        None => Err("su wasn't tried".to_owned()),
    }
}

/// The error for a device with no root: what is known about its build and what to do.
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
    fn adbd_root_needs_no_su() {
        assert_eq!(decide("0\n", None), Ok(Access::Adbd));
    }

    #[test]
    fn su_must_answer_zero() {
        assert_eq!(decide("2000\n", Some((true, "0\n"))), Ok(Access::Su));
        // Magisk-style prompts, a refusal on a zero exit, and a missing su are all no root.
        for su in [(true, "uid=2000\n"), (false, "/system/bin/sh: su: inaccessible or not found\n"), (true, "")] {
            assert!(decide("2000", Some(su)).is_err(), "{su:?}");
        }
        assert!(decide("2000", Some((false, "su: inaccessible or not found"))).expect_err("e").contains("inaccessible"));
    }

    #[test]
    fn the_refusal_says_nothing_ran_and_what_to_use() {
        let e = refusal("user", "0", "su answered: not found");
        assert!(e.contains("ro.build.type=user") && e.contains("user build") && e.contains("not run as the shell user"), "{e}");
        assert!(refusal("userdebug", "1", "x").contains("debuggable"));
        assert!(refusal("", "", "x").contains("unknown build type"));
    }

    #[test]
    fn su_gets_the_line_as_one_quoted_word() {
        assert_eq!(wrap(Access::Adbd, "id"), "id");
        assert_eq!(wrap(Access::Su, "echo 'a b'"), r"su 0 sh -c 'echo '\''a b'\'''");
    }
}
