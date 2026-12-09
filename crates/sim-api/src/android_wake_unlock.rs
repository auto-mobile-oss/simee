//! `wake_and_unlock` on Android (#2450): `sim_core::wake_unlock`'s plan over `adb shell`. The
//! lock is read with `foreground`'s one shell (`sim_core::foreground::ANDROID_COMMAND`); the screen
//! is woken with `input keyevent KEYCODE_WAKEUP`, the keyguard dismissed with `wm
//! dismiss-keyguard`, and a PIN typed with `input text` and `KEYCODE_ENTER` once the bouncer is up.
//! Two backends (#2428) run the same commands: native over simee's own adb client (no `adb`
//! binary or server; devices simee's emu runs), stock through the `adb` binary.
//!
//! The PIN is a secret: it is never in the result, an error or `help`, and `redact.rs` keeps only
//! its size in the audit log.

use std::time::{Duration, Instant};

use serde_json::Value;
use sim_android::apps::Adb;
use sim_android::{Android, Device};
use sim_core::foreground::{ANDROID_COMMAND, Foreground};
use sim_core::platform::Platform;
use sim_core::wake_unlock::{self, Pin, Plan, Unlock};

use crate::params::{opt_u64, str_param};

/// The methods this module serves.
pub(crate) const METHODS: [&str; 1] = ["wake_and_unlock"];

/// How long one shell command may take.
const COMMAND_LIMIT: Duration = Duration::from_secs(10);

/// A call's plan, its parameters checked before the device is touched. Shared with iOS.
pub(crate) fn plan(platform: Platform, p: &Value) -> Result<Plan, String> {
    // A wrong type is named by its field, never printed: it may be the PIN.
    if p.get("pin").is_some_and(|v| !v.is_null() && !v.is_string()) {
        return Err("`pin` must be a string of digits".into());
    }
    let timeout = match p.get("timeout_s").filter(|v| !v.is_null()) {
        None => None,
        Some(_) => Some(Duration::from_secs(opt_u64(p, "timeout_s").ok_or("`timeout_s` must be a whole number of seconds")?)),
    };
    Plan::new(platform, str_param(p, "pin"), timeout)
}

pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let plan = plan(Platform::Android, p)?;
    crate::backend::run(
        "wake_and_unlock",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| d.adb_native(), |_: &mut (), adb: Adb| unlock(&adb, &plan)),
        (|_: &mut ()| d.adb_stock(android), |_: &mut (), adb: Adb| unlock(&adb, &plan)),
    )
}

/// Runs one shell line in the guest: `(exited 0, output)`.
pub(crate) trait Guest {
    fn sh(&self, line: &str) -> Result<(bool, String), String>;
}

impl Guest for Adb {
    fn sh(&self, line: &str) -> Result<(bool, String), String> {
        self.shell_output(line, COMMAND_LIMIT)
    }
}

/// Runs the plan on `g`.
pub(crate) fn unlock(g: &impl Guest, plan: &Plan) -> Result<Value, String> {
    wake_unlock::run(&mut OverShell { g, start: Instant::now() }, plan).map(|o| o.to_json())
}

struct OverShell<'a, G> {
    g: &'a G,
    start: Instant,
}

impl<G: Guest> OverShell<'_, G> {
    /// Runs `line`; a failure names `shown`, never the line (which may hold the PIN).
    fn act(&self, line: &str, shown: &str) -> Result<(), String> {
        match self.g.sh(line) {
            Ok((true, _)) => Ok(()),
            Ok((false, out)) => Err(format!("`{shown}` failed: {}", out.trim())),
            Err(e) => Err(format!("`{shown}`: {e}")),
        }
    }
}

impl<G: Guest> Unlock for OverShell<'_, G> {
    fn read(&mut self) -> Result<Foreground, String> {
        let (_, out) = self.g.sh(ANDROID_COMMAND)?;
        Ok(sim_core::foreground::android(&out))
    }

    fn wake(&mut self) -> Result<(), String> {
        self.act("input keyevent KEYCODE_WAKEUP", "input keyevent KEYCODE_WAKEUP")
    }

    fn dismiss(&mut self) -> Result<(), String> {
        self.act("wm dismiss-keyguard", "wm dismiss-keyguard")
    }

    fn enter(&mut self, pin: &Pin) -> Result<(), String> {
        // Digits only (`Pin::parse`): nothing in them for the shell to read.
        self.act(&format!("input text {}", pin.digits()), "input text ***").map_err(|e| pin.redact(&e))?;
        self.act("input keyevent KEYCODE_ENTER", "input keyevent KEYCODE_ENTER")
    }

    fn pause(&mut self, d: Duration) {
        std::thread::sleep(d);
    }

    fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    /// A guest whose keyguard is a PIN lock (or a swipe lock with `pin: None`), answering the
    /// read with the `dumpsys` sections `foreground` parses.
    struct Phone {
        seen: RefCell<Vec<String>>,
        state: RefCell<(bool, bool, bool)>,
        pin: Option<&'static str>,
    }

    impl Phone {
        /// (awake, keyguard showing, bouncer up)
        fn new(awake: bool, locked: bool, pin: Option<&'static str>) -> Phone {
            Phone { seen: RefCell::default(), state: RefCell::new((awake, locked, false)), pin }
        }
    }

    impl Guest for Phone {
        fn sh(&self, line: &str) -> Result<(bool, String), String> {
            self.seen.borrow_mut().push(line.to_owned());
            let mut st = self.state.borrow_mut();
            if line == ANDROID_COMMAND {
                let (awake, showing, _) = *st;
                return Ok((
                    true,
                    format!(
                        "@@simee-foreground:policy\n    KeyguardServiceDelegate\n      showing={showing}\n      showingAndNotOccluded={showing}\n      \
                         secure={}\n@@simee-foreground:power\n  mWakefulness={}\n@@simee-foreground:end\n",
                        self.pin.is_some(),
                        if awake { "Awake" } else { "Asleep" }
                    ),
                ));
            }
            match line {
                "input keyevent KEYCODE_WAKEUP" => st.0 = true,
                "wm dismiss-keyguard" if self.pin.is_some() => st.2 = true,
                "wm dismiss-keyguard" => st.1 = false,
                "input keyevent KEYCODE_ENTER" => {}
                l if l.starts_with("input text ") => {
                    if st.2 && Some(&l["input text ".len()..]) == self.pin {
                        st.1 = false;
                    }
                }
                other => return Ok((false, format!("unexpected {other}"))),
            }
            Ok((true, String::new()))
        }
    }

    #[test]
    fn the_guest_reads_parse_as_foreground_reads_them() {
        let f = OverShell { g: &Phone::new(false, true, Some("4821")), start: Instant::now() }.read().expect("read");
        assert_eq!((f.screen_on, f.keyguard_showing, f.locked, f.secure), (Some(false), Some(true), Some(true), Some(true)));
    }

    #[test]
    fn an_asleep_pin_locked_phone_is_woken_dismissed_and_unlocked() {
        let g = Phone::new(false, true, Some("4821"));
        let plan = plan(Platform::Android, &json!({"device": "x", "pin": "4821"})).expect("plan");
        let out = unlock(&g, &plan).expect("unlocked");
        assert_eq!(out["unlocked"], true, "{out}");
        assert_eq!(out["steps"], json!(["wake", "dismiss", "enter_pin"]));
        assert_eq!(out["state"]["keyguard_showing"], false);
        assert!(!out.to_string().contains("4821"), "the result holds the PIN: {out}");
        let acts: Vec<String> = g.seen.borrow().iter().filter(|l| *l != ANDROID_COMMAND).cloned().collect();
        assert_eq!(acts, ["input keyevent KEYCODE_WAKEUP", "wm dismiss-keyguard", "input text 4821", "input keyevent KEYCODE_ENTER"]);
    }

    #[test]
    fn a_swipe_locked_phone_is_only_dismissed() {
        let g = Phone::new(true, true, None);
        let out = unlock(&g, &plan(Platform::Android, &json!({})).expect("plan")).expect("unlocked");
        assert_eq!(out["steps"], json!(["dismiss"]));
        assert_eq!(out["was_asleep"], false);
        assert_eq!(out["was_locked"], true);
    }

    #[test]
    fn a_failed_pin_entry_names_no_pin() {
        struct Broken;
        impl Guest for Broken {
            fn sh(&self, line: &str) -> Result<(bool, String), String> {
                Ok((false, format!("error: {line}")))
            }
        }
        let err = OverShell { g: &Broken, start: Instant::now() }.enter(&Pin::parse("4821").expect("pin")).expect_err("broken");
        assert!(!err.contains("4821") && err.contains("input text ***"), "{err}");
    }

    #[test]
    fn parameters_are_refused_before_anything_runs_and_never_echoed() {
        for p in [json!({"pin": 4821}), json!({"pin": "48a1"}), json!({"pin": "48"}), json!({"timeout_s": "x"}), json!({"timeout_s": 0})] {
            let err = plan(Platform::Android, &p).expect_err(&p.to_string());
            assert!(!err.contains("4821") && !err.contains("48a1"), "{err}");
        }
        assert!(plan(Platform::Ios, &json!({"pin": "4821"})).is_err());
        assert!(plan(Platform::Ios, &json!({"timeout_s": 5})).is_ok());
    }
}
