//! Android's screen lock credential (#2473): `locksettings set-pin|set-password|set-pattern|clear`. The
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

/// A screen lock: a PIN, a password, a pattern (its dots 1 to 9, row by row), or none.
#[derive(Clone, PartialEq, Eq)]
pub enum Lock {
    Pin(String),
    Password(String),
    Pattern(String),
    None,
}

impl std::fmt::Debug for Lock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.kind())
    }
}

impl Lock {
    /// `pin`, `password`, `pattern` or `none`: what `screen_lock` reports.
    pub fn kind(&self) -> &'static str {
        match self {
            Lock::Pin(_) => "pin",
            Lock::Password(_) => "password",
            Lock::Pattern(_) => "pattern",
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
    /// Exactly one of `pin`, `password`, `pattern` or `none: true`; `old` is the current credential, which
    /// the framework needs to change or clear one that is set.
    pub fn parse(
        pin: Option<&str>,
        password: Option<&str>,
        pattern: Option<&str>,
        none: bool,
        old: Option<&str>,
    ) -> Result<Request, String> {
        let lock = match (pin, password, pattern, none) {
            (Some(p), None, None, false) => {
                check("pin", p)?;
                if !p.chars().all(|c| c.is_ascii_digit()) {
                    return Err("`pin` must be digits only (use `password` for letters)".into());
                }
                Lock::Pin(p.to_owned())
            }
            (None, Some(p), None, false) => {
                check("password", p)?;
                Lock::Password(p.to_owned())
            }
            (None, None, Some(p), false) => {
                let dots = p.as_bytes();
                let each_once = dots.iter().enumerate().all(|(i, d)| matches!(d, b'1'..=b'9') && !dots[..i].contains(d));
                if dots.len() < MIN_LEN || !each_once {
                    return Err("`pattern` must be 4 to 9 different digits, 1 to 9: the dots it joins, row by row".into());
                }
                Lock::Pattern(p.to_owned())
            }
            (None, None, None, true) => Lock::None,
            (None, None, None, false) => return Err("give one of `pin`, `password`, `pattern` or `none: true`".into()),
            _ => return Err("give only one of `pin`, `password`, `pattern` and `none`".into()),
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
                Lock::Pattern(_) => "set-pattern",
                Lock::None => "clear",
            }
            .to_owned(),
        );
        if let Some(o) = &self.old {
            v.push("--old".to_owned());
            v.push(word(o));
        }
        match &self.lock {
            Lock::Pin(c) | Lock::Password(c) | Lock::Pattern(c) => v.push(word(c)),
            Lock::None => {}
        }
        v
    }

    /// `text` with every credential of this request replaced by [`MASK`].
    pub fn redact(&self, text: &str) -> String {
        let mut secrets: Vec<&str> = [self.old.as_deref(), self.secret()].into_iter().flatten().collect();
        // The longer first: when one is a prefix of the other, replacing the shorter first
        // would leave the rest of the longer one in the text.
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        let mut out = text.to_owned();
        for secret in secrets {
            out = out.replace(secret, MASK);
        }
        out
    }

    fn secret(&self) -> Option<&str> {
        match &self.lock {
            Lock::Pin(c) | Lock::Password(c) | Lock::Pattern(c) => Some(c),
            Lock::None => None,
        }
    }

    /// Reads `locksettings`' output, which is `0`-exit whatever happened. Ok when it says the
    /// credential was set or cleared; otherwise a reason that holds none of the output's text
    /// beyond a redacted first line.
    pub fn read(&self, output: &str) -> Result<(), String> {
        // The success phrase is read from the output as printed (no credential holds a space, so
        // none can spell it, and masking a password like `assword` would break it); everything
        // else without the credentials, so a password like `noerror1` isn't a failure.
        let printed = output.to_ascii_lowercase();
        let done = match self.lock {
            Lock::Pin(_) => printed.contains("pin set to"),
            Lock::Password(_) => printed.contains("password set to"),
            Lock::Pattern(_) => printed.contains("pattern set to"),
            Lock::None => printed.contains("lock credential cleared"),
        };
        let lower = self.redact(output).to_ascii_lowercase();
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
        Request::parse(Some(p), None, None, false, None).expect("pin")
    }

    #[test]
    fn exactly_one_lock_is_asked_for() {
        assert!(Request::parse(None, None, None, false, None).is_err());
        assert!(Request::parse(Some("1234"), Some("abcd"), None, false, None).is_err());
        assert!(Request::parse(Some("1234"), None, None, true, None).is_err());
        assert_eq!(Request::parse(None, None, None, true, None).expect("none").lock, Lock::None);
    }

    #[test]
    fn a_pattern_joins_dots_once_each() {
        let r = Request::parse(None, None, Some("1236"), false, Some("4821")).expect("pattern");
        assert_eq!(r.argv(), ["locksettings", "set-pattern", "--old", "4821", "1236"]);
        assert!(r.read("Pattern set to '1236'\n").is_ok() && !r.shown().contains("1236") && r.lock.kind() == "pattern");
        for bad in ["123", "1123", "1230", "12a4", "1234567891"] {
            let e = Request::parse(None, None, Some(bad), false, None).expect_err(bad);
            assert!(e.contains("`pattern`") && !e.contains(bad), "{e}");
        }
        assert!(Request::parse(Some("1234"), None, Some("1236"), false, None).is_err());
    }

    #[test]
    fn credentials_are_checked_and_never_named_in_the_error() {
        for (r, field) in [
            (Request::parse(Some("12"), None, None, false, None), "pin"),
            (Request::parse(Some("12a4"), None, None, false, None), "pin"),
            (Request::parse(None, Some("-abcd"), None, false, None), "password"),
            (Request::parse(None, Some("ab cd"), None, false, None), "password"),
            (Request::parse(Some("1234"), None, None, false, Some("x")), "old"),
        ] {
            let err = r.expect_err(field);
            assert!(err.contains(field), "the error for `{field}` doesn't name it");
            for secret in ["12a4", "-abcd", "ab cd", "1234"] {
                assert!(!err.contains(secret), "the error for `{field}` holds a credential");
            }
        }
    }

    #[test]
    fn commands_carry_the_credential_and_the_record_masks_it() {
        let r = Request::parse(Some("4821"), None, None, false, Some("9999")).expect("req");
        assert_eq!(r.argv(), ["locksettings", "set-pin", "--old", "9999", "4821"]);
        assert_eq!(r.shown(), "locksettings set-pin --old *** ***");
        assert_eq!(Request::parse(None, None, None, true, Some("9999")).expect("clear").shown(), "locksettings clear --old ***");
        assert_eq!(
            Request::parse(None, Some("hunter22"), None, false, None).expect("pw").argv(),
            ["locksettings", "set-password", "hunter22"]
        );
    }

    #[test]
    fn debug_never_prints_a_credential() {
        let r = Request::parse(Some("4821"), None, None, false, Some("9999")).expect("req");
        let text = format!("{r:?} {:?}", r.lock);
        assert!(!text.contains("4821") && !text.contains("9999"), "Debug printed a credential");
    }

    #[test]
    fn exit_zero_failures_are_read_from_the_output() {
        let r = pin("4821");
        assert_eq!(r.read("Pin set to '4821'\n"), Ok(()));
        assert_eq!(Request::parse(None, Some("hunter22"), None, false, None).expect("pw").read("Password set to 'hunter22'\n"), Ok(()));
        assert_eq!(Request::parse(None, None, None, true, None).expect("clear").read("Lock credential cleared\n"), Ok(()));
        let err = r.read("Old password provided but user has no password\n").expect_err("no lock");
        assert!(err.contains("leave it out"), "the no-lock refusal was misread");
        let err = r.read("Error: Lock credential verification failed\n").expect_err("old");
        assert!(err.contains("current credential"), "the wrong-`old` refusal was misread");
        assert!(r.read("").is_err());
    }

    #[test]
    fn unrecognized_output_is_redacted_in_the_error() {
        let r = Request::parse(Some("4821"), None, None, false, Some("9999")).expect("req");
        let err = r.read("Something odd with 4821 and 9999\n").expect_err("odd");
        assert!(!err.contains("4821") && !err.contains("9999"), "the error holds a credential");
        assert!(err.contains(MASK), "the error isn't masked");
        // A success line that also says an error isn't taken as one.
        assert!(r.read("Pin set to '4821'\nError: nope\n").is_err());
    }

    #[test]
    fn a_password_holding_a_failure_word_still_reads_as_set() {
        for (i, pw) in ["noerror1", "failed99", "exception", "assword"].into_iter().enumerate() {
            let r = Request::parse(None, Some(pw), None, false, None).expect("pw");
            assert!(r.read(&format!("Password set to '{pw}'\n")).is_ok(), "case {i} read as a failure");
        }
    }

    #[test]
    fn the_longer_credential_is_masked_first_when_one_prefixes_the_other() {
        for (new, old) in [("12345678", "1234"), ("1234", "12345678")] {
            let r = Request::parse(Some(new), None, None, false, Some(old)).expect("req");
            let out = r.redact(&format!("a {new} b {old}"));
            assert!(out == "a *** b ***", "case new.len()={} left part of a credential", new.len());
        }
    }
}
