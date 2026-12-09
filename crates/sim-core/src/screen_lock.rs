//! Android's screen lock credential (#2473): `locksettings set-pin|set-password|clear`. The
//! parameters, the commands and the reading of what they print are pure; running them is
//! `sim-api`'s `android_screen_lock`.
//!
//! A credential is a secret. [`Lock`] and [`Request`] print none of it in `Debug`, and every string
//! this module returns for a caller (an error, a recorded command) has it replaced by
//! [`MASK`]: `locksettings` echoes the PIN it set (`Pin set to '1234'`), so its output is
//! never passed on, only read.

use crate::android_settings::Argv;

/// What stands for a credential in every command line and message shown to a caller.
pub const MASK: &str = "***";
/// The shortest PIN or password the framework accepts.
pub const MIN_LEN: usize = 4;
/// The longest a credential may be (the framework's own limit is 16 for the settings UI; the
/// shell command takes more, so this is only a sanity bound).
pub const MAX_LEN: usize = 64;

/// A screen lock: a PIN, a password, or none.
#[derive(Clone, PartialEq, Eq)]
pub enum Lock {
    Pin(String),
    Password(String),
    None,
}

impl std::fmt::Debug for Lock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.kind())
    }
}

impl Lock {
    /// `pin`, `password` or `none`: what `screen_lock` reports.
    pub fn kind(&self) -> &'static str {
        match self {
            Lock::Pin(_) => "pin",
            Lock::Password(_) => "password",
            Lock::None => "none",
        }
    }
}

/// A call's request: the lock to set and the credential in force now, if any.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub lock: Lock,
    pub old: Option<String>,
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Request {{ lock: {:?}, old: {} }}", self.lock, if self.old.is_some() { MASK } else { "none" })
    }
}

/// A credential word checked: printable ASCII, no leading `-` (`locksettings` would read it as
/// an option), `MIN_LEN..=MAX_LEN` long. The error names the field, never the value.
fn check(field: &str, v: &str) -> Result<(), String> {
    if v.len() < MIN_LEN || v.len() > MAX_LEN {
        return Err(format!("`{field}` must be {MIN_LEN} to {MAX_LEN} characters"));
    }
    if v.starts_with('-') {
        return Err(format!("`{field}` can't start with `-` (`locksettings` would read it as an option)"));
    }
    if !v.chars().all(|c| c.is_ascii_graphic()) {
        return Err(format!("`{field}` must be printable ASCII with no spaces"));
    }
    Ok(())
}

impl Request {
    /// Exactly one of `pin`, `password` or `none: true`; `old` is the current credential, which
    /// the framework needs to change or clear one that is set.
    pub fn parse(pin: Option<&str>, password: Option<&str>, none: bool, old: Option<&str>) -> Result<Request, String> {
        let lock = match (pin, password, none) {
            (Some(p), None, false) => {
                check("pin", p)?;
                if !p.chars().all(|c| c.is_ascii_digit()) {
                    return Err("`pin` must be digits only (use `password` for letters)".into());
                }
                Lock::Pin(p.to_owned())
            }
            (None, Some(p), false) => {
                check("password", p)?;
                Lock::Password(p.to_owned())
            }
            (None, None, true) => Lock::None,
            (None, None, false) => return Err("give one of `pin`, `password` or `none: true`".into()),
            _ => return Err("give only one of `pin`, `password` and `none`".into()),
        };
        if let Some(o) = old {
            check("old", o)?;
        }
        Ok(Request { lock, old: old.map(str::to_owned) })
    }

    /// The `locksettings` command, with the real credentials: only for the guest. Each word is
    /// quoted by the shell bridge (`sim_core::intent::quote`'s rule) on its way to `adb shell`.
    pub fn argv(&self) -> Argv {
        self.build(|s| s.to_owned())
    }

    /// The same command with each credential masked: what is recorded and shown.
    pub fn shown(&self) -> String {
        self.build(|_| MASK.to_owned()).join(" ")
    }

    fn build(&self, word: impl Fn(&str) -> String) -> Argv {
        let mut v = vec!["locksettings".to_owned()];
        v.push(
            match self.lock {
                Lock::Pin(_) => "set-pin",
                Lock::Password(_) => "set-password",
                Lock::None => "clear",
            }
            .to_owned(),
        );
        if let Some(o) = &self.old {
            v.push("--old".to_owned());
            v.push(word(o));
        }
        match &self.lock {
            Lock::Pin(c) | Lock::Password(c) => v.push(word(c)),
            Lock::None => {}
        }
        v
    }

    /// `text` with every credential of this request replaced by [`MASK`].
    pub fn redact(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for secret in [self.old.as_deref(), self.secret()].into_iter().flatten() {
            out = out.replace(secret, MASK);
        }
        out
    }

    fn secret(&self) -> Option<&str> {
        match &self.lock {
            Lock::Pin(c) | Lock::Password(c) => Some(c),
            Lock::None => None,
        }
    }

    /// Reads `locksettings`' output, which is `0`-exit whatever happened. Ok when it says the
    /// credential was set or cleared; otherwise a reason that holds none of the output's text
    /// beyond a redacted first line.
    pub fn read(&self, output: &str) -> Result<(), String> {
        let lower = output.to_ascii_lowercase();
        let done = match self.lock {
            Lock::Pin(_) => lower.contains("pin set to"),
            Lock::Password(_) => lower.contains("password set to"),
            Lock::None => lower.contains("lock credential cleared"),
        };
        let failed = lower.contains("error") || lower.contains("exception") || lower.contains("failed") || lower.contains("not ");
        if done && !failed {
            return Ok(());
        }
        let why = if lower.contains("old password provided but user has no password") {
            "no screen lock is set, so `old` isn't needed: leave it out".to_owned()
        } else if lower.contains("old password") || lower.contains("verification failed") || lower.contains("incorrect") {
            "the screen lock needs its current credential: give it as `old`, and check it".to_owned()
        } else if lower.contains("unknown command") || lower.contains("no shell command implementation") {
            "this image has no `locksettings` command for that".to_owned()
        } else if lower.contains("password too short") || lower.contains("too short") {
            "the device's policy refused the credential as too short or too weak".to_owned()
        } else {
            let first = output.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("it printed nothing");
            format!(
                "`locksettings` didn't say it {}: {}",
                if matches!(self.lock, Lock::None) { "cleared" } else { "set it" },
                self.redact(first)
            )
        };
        Err(why)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pin(p: &str) -> Request {
        Request::parse(Some(p), None, false, None).expect("pin")
    }

    #[test]
    fn exactly_one_lock_is_asked_for() {
        assert!(Request::parse(None, None, false, None).is_err());
        assert!(Request::parse(Some("1234"), Some("abcd"), false, None).is_err());
        assert!(Request::parse(Some("1234"), None, true, None).is_err());
        assert_eq!(Request::parse(None, None, true, None).expect("none").lock, Lock::None);
    }

    #[test]
    fn credentials_are_checked_and_never_named_in_the_error() {
        for (r, field) in [
            (Request::parse(Some("12"), None, false, None), "pin"),
            (Request::parse(Some("12a4"), None, false, None), "pin"),
            (Request::parse(None, Some("-abcd"), false, None), "password"),
            (Request::parse(None, Some("ab cd"), false, None), "password"),
            (Request::parse(Some("1234"), None, false, Some("x")), "old"),
        ] {
            let err = r.expect_err(field);
            assert!(err.contains(field), "{err}");
            for secret in ["12a4", "-abcd", "ab cd", "1234"] {
                assert!(!err.contains(secret), "{err}");
            }
        }
    }

    #[test]
    fn commands_carry_the_credential_and_the_record_masks_it() {
        let r = Request::parse(Some("4821"), None, false, Some("9999")).expect("req");
        assert_eq!(r.argv(), ["locksettings", "set-pin", "--old", "9999", "4821"]);
        assert_eq!(r.shown(), "locksettings set-pin --old *** ***");
        assert_eq!(Request::parse(None, None, true, Some("9999")).expect("clear").shown(), "locksettings clear --old ***");
        assert_eq!(Request::parse(None, Some("hunter22"), false, None).expect("pw").argv(), ["locksettings", "set-password", "hunter22"]);
    }

    #[test]
    fn debug_never_prints_a_credential() {
        let r = Request::parse(Some("4821"), None, false, Some("9999")).expect("req");
        let text = format!("{r:?} {:?}", r.lock);
        assert!(!text.contains("4821") && !text.contains("9999"), "{text}");
    }

    #[test]
    fn exit_zero_failures_are_read_from_the_output() {
        let r = pin("4821");
        assert_eq!(r.read("Pin set to '4821'\n"), Ok(()));
        assert_eq!(Request::parse(None, Some("hunter22"), false, None).expect("pw").read("Password set to 'hunter22'\n"), Ok(()));
        assert_eq!(Request::parse(None, None, true, None).expect("clear").read("Lock credential cleared\n"), Ok(()));
        let err = r.read("Old password provided but user has no password\n").expect_err("no lock");
        assert!(err.contains("leave it out"), "{err}");
        let err = r.read("Error: Lock credential verification failed\n").expect_err("old");
        assert!(err.contains("current credential"), "{err}");
        assert!(r.read("").is_err());
    }

    #[test]
    fn unrecognized_output_is_redacted_in_the_error() {
        let r = Request::parse(Some("4821"), None, false, Some("9999")).expect("req");
        let err = r.read("Something odd with 4821 and 9999\n").expect_err("odd");
        assert!(!err.contains("4821") && !err.contains("9999"), "{err}");
        assert!(err.contains(MASK), "{err}");
        // A success line that also says an error isn't taken as one.
        assert!(r.read("Pin set to '4821'\nError: nope\n").is_err());
    }
}
