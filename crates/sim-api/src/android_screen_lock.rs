//! `screen_lock` on Android (#2473): sets or clears the screen lock credential with
//! `locksettings set-pin|set-password|clear`. Native runs it over simee's own adb client (no
//! `adb` binary or server; the credential crosses a socket, never a host command line); stock
//! runs it through the `adb` binary (its words reach `adb shell` single-quoted,
//! `sim_core::intent::quote`'s rule, in the bridge's `exec`). Both run the same words through
//! [`apply`]; the `LockSettings` binder calls are not built.
//!
//! The credential is a secret: it is never logged, echoed in an error, a `commands` record or
//! `help`, and the credential `locksettings` echoes back (`Pin set to '1234'`) is never passed
//! on. `locksettings` exits 0 when it fails, so its output is read (`sim_core::screen_lock`).

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::platform::Platform;
use sim_core::screen_lock::Request;

use crate::android_fault::Shell;
use crate::params::{opt_bool, str_param};

/// The methods this module serves.
pub(crate) const METHODS: [&str; 1] = ["screen_lock"];

/// A call's request, its parameters checked before the device is touched.
pub(crate) fn parse(p: &Value) -> Result<Request, String> {
    // A wrong type is named by its field, never printed: it may be the credential.
    for field in ["pin", "password", "old"] {
        if p.get(field).is_some_and(|v| !v.is_null() && !v.is_string()) {
            return Err(format!("`{field}` must be a string"));
        }
    }
    Request::parse(str_param(p, "pin"), str_param(p, "password"), opt_bool(p, "none")?.unwrap_or(false), str_param(p, "old"))
}

pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let req = parse(p)?;
    crate::backend::run(
        "screen_lock",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| d.adb_native(), |_: &mut (), adb| apply(&adb, &req)),
        (|_: &mut ()| d.adb_stock(android), |_: &mut (), adb| apply(&adb, &req)),
    )
}

/// Runs the command and reads its output; `{lock, commands}` with the credentials masked.
pub(crate) fn apply(sh: &impl Shell, req: &Request) -> Result<Value, String> {
    let (out, code) = sh.run(&req.argv()).map_err(|e| req.redact(&e))?;
    match code {
        Some(0) => req.read(&out)?,
        Some(n) => return Err(format!("`{}` failed (exit {n}): {}", req.shown(), req.read(&out).err().unwrap_or_default())),
        None => return Err(format!("`{}` printed too much and was stopped", req.shown())),
    }
    Ok(json!({"lock": req.lock.kind(), "commands": [req.shown()]}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A guest whose `locksettings` prints `reply` (as the real one does, echoing the PIN) and exits `code`.
    struct Guest {
        seen: RefCell<Vec<Vec<String>>>,
        reply: &'static str,
        code: Option<i32>,
    }

    impl Shell for Guest {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            self.seen.borrow_mut().push(argv.to_vec());
            Ok((self.reply.to_owned(), self.code))
        }
    }

    fn guest(reply: &'static str, code: Option<i32>) -> Guest {
        Guest { seen: RefCell::default(), reply, code }
    }

    #[test]
    fn sets_a_pin_and_reports_without_the_credential() {
        let g = guest("Pin set to '4821'\n", Some(0));
        let req = parse(&json!({"device": "x", "pin": "4821", "old": "1111"})).expect("req");
        let out = apply(&g, &req).expect("set");
        assert_eq!(g.seen.borrow()[0], ["locksettings", "set-pin", "--old", "1111", "4821"]);
        assert_eq!(out, json!({"lock": "pin", "commands": ["locksettings set-pin --old *** ***"]}));
        assert!(!out.to_string().contains("4821") && !out.to_string().contains("1111"), "the result holds a credential");
    }

    #[test]
    fn clears_the_lock() {
        let g = guest("Lock credential cleared\n", Some(0));
        let out = apply(&g, &parse(&json!({"none": true, "old": "4821"})).expect("req")).expect("clear");
        assert_eq!(g.seen.borrow()[0], ["locksettings", "clear", "--old", "4821"]);
        assert_eq!(out["lock"], "none");
    }

    #[test]
    fn a_failure_that_exited_zero_is_an_error_with_no_credential() {
        let g = guest("Error: Lock credential verification failed for 4821\n", Some(0));
        let err = apply(&g, &parse(&json!({"pin": "4821", "old": "1111"})).expect("req")).expect_err("failed");
        assert!(err.contains("current credential"), "the exit-0 failure wasn't read as a wrong `old`");
        let g = guest("Something with 4821 and 1111\n", Some(1));
        let err = apply(&g, &parse(&json!({"pin": "4821", "old": "1111"})).expect("req")).expect_err("exit 1");
        assert!(!err.contains("4821") && !err.contains("1111"), "the exit-1 error holds a credential");
    }

    #[test]
    fn parameters_are_refused_before_anything_runs_and_never_echoed() {
        for (i, p) in
            [json!({}), json!({"pin": "12"}), json!({"pin": "1234", "none": true}), json!({"pin": 1234}), json!({"password": "-secretpw"})]
                .into_iter()
                .enumerate()
        {
            let Err(err) = parse(&p) else { panic!("case {i} was accepted") };
            for secret in ["1234", "-secretpw"] {
                assert!(!err.contains(secret), "case {i}'s error holds a credential");
            }
        }
    }
}
