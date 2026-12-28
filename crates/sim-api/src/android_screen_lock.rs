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
//!
//! The credential a call set is remembered in this process's memory (#3614), per device serial,
//! so `wake_and_unlock` and a later `screen_lock` can leave out `pin` / `old`. It is never written
//! to disk, the journal or a log, and its `Debug` shows `<redacted>`. An explicit `pin` or `old`
//! wins; a failed set records nothing; clearing, shutdown, erase and delete drop it.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::platform::Platform;
use sim_core::screen_lock::{Lock, Request};
use sim_core::wake_unlock::Pin;

use crate::android_fault::Shell;
use crate::params::{opt_bool, str_param};

/// The methods this module serves.
pub(crate) const METHODS: [&str; 1] = ["screen_lock"];

/// A call's request, its parameters checked before the device is touched.
pub(crate) fn parse(p: &Value) -> Result<Request, String> {
    // A wrong type is named by its field, never printed: it may be the credential.
    for field in ["pin", "password", "pattern", "old"] {
        if p.get(field).is_some_and(|v| !v.is_null() && !v.is_string()) {
            return Err(format!("`{field}` must be a string"));
        }
    }
    let none = opt_bool(p, "none")?.unwrap_or(false);
    Request::parse(str_param(p, "pin"), str_param(p, "password"), str_param(p, "pattern"), none, str_param(p, "old"))
}

/// The credential in force on one device, as `screen_lock` last set it.
struct Remembered {
    /// The AVD, so a serial a later device reuses never inherits it.
    udid: String,
    lock: Lock,
}

impl std::fmt::Debug for Remembered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Remembered {{ udid: {:?}, credential: <redacted> }}", self.udid)
    }
}

/// Per `simee serve` process, in memory only: serial to credential.
static REMEMBERED: Mutex<Option<HashMap<String, Remembered>>> = Mutex::new(None);

fn with_store<T>(f: impl FnOnce(&mut HashMap<String, Remembered>) -> T) -> T {
    f(REMEMBERED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new))
}

/// The credential remembered for the device, when it was set on this AVD.
fn recall(serial: &str, udid: &str) -> Option<Lock> {
    with_store(|m| m.get(serial).filter(|r| r.udid == udid).map(|r| r.lock.clone()))
}

/// Whether this process set the lock in force on `udid`.
pub(crate) fn remembers(udid: &str) -> bool {
    with_store(|m| m.values().any(|r| r.udid == udid))
}

fn remember(serial: &str, udid: &str, lock: &Lock) {
    with_store(|m| match lock {
        Lock::None => {
            m.remove(serial);
        }
        _ => {
            m.insert(serial.to_owned(), Remembered { udid: udid.to_owned(), lock: lock.clone() });
        }
    });
}

/// Drops everything remembered for `d`: its shutdown, erase or delete.
pub(crate) fn forget(d: &Device) {
    with_store(|m| m.retain(|_, r| r.udid != d.info.udid));
}

/// The PIN `wake_and_unlock` types when the call gave none: the remembered one, if it is a PIN.
pub(crate) fn remembered_pin(d: &Device) -> Option<Pin> {
    recalled_pin(&d.running.as_ref()?.serial(), &d.info.udid)
}

fn recalled_pin(serial: &str, udid: &str) -> Option<Pin> {
    match recall(serial, udid)? {
        Lock::Pin(c) => Pin::parse(&c).ok(),
        _ => None,
    }
}

/// `req` with the remembered credential as `old` when the call gave none.
fn with_remembered_old(mut req: Request, serial: &str, udid: &str) -> Request {
    if req.old.is_none() {
        req.old = match recall(serial, udid) {
            Some(Lock::Pin(c) | Lock::Password(c) | Lock::Pattern(c)) => Some(c),
            _ => None,
        };
    }
    req
}

/// Runs `req` through `run` and records what it set when it succeeded.
fn run_remembering(
    serial: Option<&str>,
    udid: &str,
    req: Request,
    run: impl FnOnce(&Request) -> Result<Value, String>,
) -> Result<Value, String> {
    let explicit_old = req.old.is_some();
    let req = match serial {
        Some(s) => with_remembered_old(req, s, udid),
        None => req,
    };
    let used_remembered = serial.is_some() && !explicit_old && req.old.is_some();
    let out = match run(&req) {
        Ok(out) => out,
        Err(e) if used_remembered => {
            // The lock may have changed outside simee: a stale entry must not fail every later call.
            if let Some(s) = serial {
                with_store(|m| m.remove(s));
            }
            return Err(format!(
                "{e}; the remembered credential was dropped (the lock may have changed outside simee): pass `old` if there is one, or call again for none"
            ));
        }
        Err(e) => return Err(e),
    };
    if let Some(s) = serial {
        remember(s, udid, &req.lock);
    }
    Ok(out)
}

pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let req = parse(p)?;
    let serial = d.running.as_ref().map(|r| r.serial());
    run_remembering(serial.as_deref(), &d.info.udid, req, |req| run_backends(android, d, p, req))
}

fn run_backends(android: &Android, d: &Device, p: &Value, req: &Request) -> Result<Value, String> {
    crate::backend::run(
        "screen_lock",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| d.adb_native(), |_: &mut (), adb| apply(&adb, req)),
        (|_: &mut ()| d.adb_stock(android), |_: &mut (), adb| apply(&adb, req)),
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

    fn set(g: &Guest, serial: &str, p: Value) -> Result<Value, String> {
        run_remembering(Some(serial), "avd-x", parse(&p)?, |req| apply(g, req))
    }

    #[test]
    fn a_set_pin_is_remembered_for_old_and_an_explicit_one_wins() {
        let g = guest("Pin set to x\nLock credential cleared\n", Some(0));
        set(&g, "emulator-9001", json!({"pin": "4821"})).expect("set");
        // Changing the PIN passes the remembered one as `old`.
        set(&g, "emulator-9001", json!({"pin": "7777"})).expect("change");
        assert_eq!(g.seen.borrow()[1], ["locksettings", "set-pin", "--old", "4821", "7777"]);
        // An explicit `old` wins over the remembered 7777.
        set(&g, "emulator-9001", json!({"pin": "5555", "old": "7777"})).expect("explicit");
        set(&g, "emulator-9001", json!({"pin": "6666", "old": "1234"})).expect("explicit again");
        assert_eq!(g.seen.borrow()[3], ["locksettings", "set-pin", "--old", "1234", "6666"]);
        // Clearing without `old` uses the remembered one, then forgets it.
        set(&g, "emulator-9001", json!({"none": true})).expect("clear");
        assert_eq!(g.seen.borrow()[4], ["locksettings", "clear", "--old", "6666"]);
        assert!(recall("emulator-9001", "avd-x").is_none());
        set(&g, "emulator-9001", json!({"none": true})).expect("clear again");
        assert_eq!(g.seen.borrow()[5], ["locksettings", "clear"]);
    }

    #[test]
    fn wake_and_unlock_gets_the_remembered_pin_but_not_a_password() {
        let g = guest("Pin set to x\nPassword set to x\n", Some(0));
        set(&g, "emulator-9005", json!({"pin": "4821"})).expect("set");
        assert_eq!(recalled_pin("emulator-9005", "avd-x").expect("pin").digits(), "4821");
        assert!(recalled_pin("emulator-9005", "avd-other").is_none());
        set(&g, "emulator-9005", json!({"password": "hunter22"})).expect("password");
        assert!(recalled_pin("emulator-9005", "avd-x").is_none());
    }

    #[test]
    fn a_failed_call_with_a_remembered_old_drops_the_stale_entry() {
        let ok = guest("Pin set to x\nLock credential cleared\n", Some(0));
        set(&ok, "emulator-9009", json!({"pin": "4821"})).expect("set");
        let bad = guest("Error: Lock credential verification failed\n", Some(0));
        let err = set(&bad, "emulator-9009", json!({"none": true})).expect_err("stale");
        assert_eq!(bad.seen.borrow()[0], ["locksettings", "clear", "--old", "4821"]);
        assert!(err.contains("remembered credential was dropped") && !err.contains("4821"), "{err}");
        assert!(recall("emulator-9009", "avd-x").is_none());
        set(&ok, "emulator-9009", json!({"none": true})).expect("retry without old");
        assert_eq!(ok.seen.borrow()[1], ["locksettings", "clear"]);
    }

    #[test]
    fn a_failed_set_records_nothing() {
        let g = guest("Error: Lock credential verification failed\n", Some(0));
        set(&g, "emulator-9002", json!({"pin": "4821", "old": "1111"})).expect_err("failed");
        assert!(recall("emulator-9002", "avd-x").is_none());
    }

    #[test]
    fn a_remembered_credential_belongs_to_its_device_and_is_forgotten() {
        let g = guest("Pin set to x\nLock credential cleared\n", Some(0));
        set(&g, "emulator-9003", json!({"pin": "4821"})).expect("set");
        assert!(matches!(recall("emulator-9003", "avd-x"), Some(Lock::Pin(c)) if c == "4821"));
        assert!(recall("emulator-9003", "avd-other").is_none(), "another AVD on the same serial inherited it");
        assert!(recall("emulator-9999", "avd-x").is_none());
    }

    #[test]
    fn the_credential_is_in_no_debug_output_or_error() {
        let g = guest("Error: 4821 failed\n", Some(0));
        remember("emulator-9004", "avd-x", &Lock::Pin("4821".into()));
        let shown = with_store(|m| format!("{:?} {:?}", m.get("emulator-9004"), m));
        assert!(shown.contains("<redacted>") && !shown.contains("4821"), "{shown}");
        let err = set(&g, "emulator-9004", json!({"pin": "7777"})).expect_err("failed");
        assert!(!err.contains("4821") && !err.contains("7777"), "{err}");
        let pin = Pin::parse("4821").expect("pin");
        assert!(!format!("{pin:?}").contains("4821"));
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
