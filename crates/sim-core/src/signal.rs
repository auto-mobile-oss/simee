//! Signals named in a `kill` call: a number (0 to 64) or a name (`SIGSTOP`, `STOP`, `sigstop`).
//! Numbers differ by kernel for the job-control and a few other signals (`SIGSTOP` is 17 on the
//! simulator host's Darwin, 19 in an Android guest's Linux), so a name resolves against the
//! platform the signal is sent on. A value that is neither is refused, never sent as SIGTERM.

use serde_json::Value;

/// The kernel a signal is delivered on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kernel {
    /// An iOS simulator's processes, which are host (macOS) processes.
    Darwin,
    /// An Android guest.
    Linux,
}

/// Signals both kernels number alike (POSIX's fixed ones).
const COMMON: &[(&str, i64)] = &[
    ("HUP", 1),
    ("INT", 2),
    ("QUIT", 3),
    ("ILL", 4),
    ("TRAP", 5),
    ("ABRT", 6),
    ("FPE", 8),
    ("KILL", 9),
    ("SEGV", 11),
    ("PIPE", 13),
    ("ALRM", 14),
    ("TERM", 15),
];

/// `(name, Darwin, Linux)` for the ones that differ.
const DIFFERENT: &[(&str, i64, i64)] = &[
    ("BUS", 10, 7),
    ("SYS", 12, 31),
    ("URG", 16, 23),
    ("STOP", 17, 19),
    ("TSTP", 18, 20),
    ("CONT", 19, 18),
    ("CHLD", 20, 17),
    ("TTIN", 21, 21),
    ("TTOU", 22, 22),
    ("XCPU", 24, 24),
    ("XFSZ", 25, 25),
    ("VTALRM", 26, 26),
    ("PROF", 27, 27),
    ("WINCH", 28, 28),
    ("USR1", 30, 10),
    ("USR2", 31, 12),
];

/// `signal`'s number on `kernel`: a JSON integer 0 to 64, or a string holding one or a name with
/// or without `SIG`, in any case. Absent or null is `None` (the caller's default, SIGTERM).
pub fn parse(signal: Option<&Value>, kernel: Kernel) -> Result<Option<i64>, String> {
    let bad = |what: String| format!("bad signal {what}: give a number 0 to 64 or a name such as SIGSTOP or KILL");
    let text = match signal {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Number(n)) => return n.as_i64().filter(|n| (0..=64).contains(n)).map(Some).ok_or_else(|| bad(n.to_string())),
        Some(Value::String(s)) => s.trim(),
        Some(other) => return Err(bad(other.to_string())),
    };
    if let Ok(n) = text.parse::<i64>() {
        return if (0..=64).contains(&n) { Ok(Some(n)) } else { Err(bad(text.to_owned())) };
    }
    let upper = text.to_ascii_uppercase();
    let name = upper.strip_prefix("SIG").unwrap_or(&upper);
    COMMON
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, v)| *v)
        .or_else(|| {
            DIFFERENT.iter().find(|(n, ..)| *n == name).map(|&(_, darwin, linux)| if kernel == Kernel::Darwin { darwin } else { linux })
        })
        .map(Some)
        .ok_or_else(|| bad(format!("`{text}`")))
}

/// [`parse`], SIGTERM (15) when none is given.
pub fn parse_or_term(signal: Option<&Value>, kernel: Kernel) -> Result<i64, String> {
    parse(signal, kernel).map(|s| s.unwrap_or(15))
}

/// How a program ended, from the wait status the simulator service reports for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// It returned this exit code.
    Exited(i32),
    /// A signal ended it.
    Signaled(i32),
}

/// Decodes a `waitpid` status: the low 7 bits are the signal (0: it exited), the next byte the code.
pub fn decode_wait_status(status: i32) -> Ended {
    match status & 0x7f {
        0 => Ended::Exited((status >> 8) & 0xff),
        sig => Ended::Signaled(sig),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn num(v: Value, k: Kernel) -> Result<i64, String> {
        parse_or_term(Some(&v), k)
    }

    #[test]
    fn names_resolve_with_or_without_sig_in_any_case() {
        for v in ["SIGKILL", "KILL", "sigkill", "kill", " Kill "] {
            assert_eq!(num(json!(v), Kernel::Darwin), Ok(9), "{v}");
        }
        assert_eq!(num(json!("SIGHUP"), Kernel::Linux), Ok(1));
        assert_eq!(num(json!("TERM"), Kernel::Linux), Ok(15));
    }

    #[test]
    fn numbers_stay_numbers_as_integers_or_strings() {
        assert_eq!(num(json!(9), Kernel::Darwin), Ok(9));
        assert_eq!(num(json!("19"), Kernel::Linux), Ok(19));
        assert_eq!(num(json!(0), Kernel::Linux), Ok(0));
        assert_eq!(num(json!(64), Kernel::Linux), Ok(64));
    }

    #[test]
    fn a_name_resolves_on_the_kernel_it_is_sent_to() {
        assert_eq!(num(json!("SIGSTOP"), Kernel::Darwin), Ok(17));
        assert_eq!(num(json!("SIGSTOP"), Kernel::Linux), Ok(19));
        assert_eq!(num(json!("CONT"), Kernel::Darwin), Ok(19));
        assert_eq!(num(json!("CONT"), Kernel::Linux), Ok(18));
        assert_eq!(num(json!("USR1"), Kernel::Darwin), Ok(30));
        assert_eq!(num(json!("USR1"), Kernel::Linux), Ok(10));
        assert_eq!(num(json!("BUS"), Kernel::Darwin), Ok(10));
        assert_eq!(num(json!("BUS"), Kernel::Linux), Ok(7));
    }

    #[test]
    fn a_wait_status_is_an_exit_code_or_a_signal() {
        assert_eq!(decode_wait_status(0), Ended::Exited(0));
        assert_eq!(decode_wait_status(1 << 8), Ended::Exited(1));
        assert_eq!(decode_wait_status(127 << 8), Ended::Exited(127));
        assert_eq!(decode_wait_status(9), Ended::Signaled(9));
        assert_eq!(decode_wait_status(11 | 0x80), Ended::Signaled(11));
    }

    #[test]
    fn nothing_given_is_sigterm_and_nonsense_is_refused() {
        assert_eq!(parse_or_term(None, Kernel::Darwin), Ok(15));
        assert_eq!(parse_or_term(Some(&Value::Null), Kernel::Linux), Ok(15));
        for bad in [json!("NOPE"), json!("SIG"), json!(""), json!(65), json!(-1), json!(9.5), json!(true), json!("65"), json!(["KILL"])] {
            let e = num(bad.clone(), Kernel::Darwin).expect_err(&bad.to_string());
            assert!(e.starts_with("bad signal "), "{e}");
        }
    }
}
