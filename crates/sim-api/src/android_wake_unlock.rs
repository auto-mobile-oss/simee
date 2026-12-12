//! `wake_and_unlock` on Android (#2450): `sim_core::wake_unlock`'s plan over `adb shell`. The
//! lock is read with `foreground`'s one shell (`sim_core::foreground::ANDROID_COMMAND`); the screen
//! is woken with `input keyevent KEYCODE_WAKEUP`, the keyguard dismissed with `wm
//! dismiss-keyguard`, and a PIN typed with `input text` and `KEYCODE_ENTER` once SystemUI says the
//! PIN bouncer is on screen (`sim_core::wake_unlock::ANDROID_BOUNCER_COMMAND`). Two backends
//! (#2428) run the same commands: native over simee's own adb client (no `adb` binary or server;
//! devices simee's emu runs), stock through the `adb` binary.
//!
//! The PIN is a secret: it is never in the result, an error or `help`, and `redact.rs` keeps only
//! its size in the audit log. It is on no host command line either: the line that types it goes
//! through [`Guest::sh_unlisted`] (native: simee's adb socket; stock: `adb shell`'s input), so
//! `ps` on the host never shows it. Inside the guest, `input text`'s own command line holds it
//! while it runs.

use std::time::{Duration, Instant};

use serde_json::Value;
use sim_android::apps::Adb;
use sim_android::{Android, Device};
use sim_core::foreground::{ANDROID_COMMAND, Foreground};
use sim_core::platform::Platform;
use sim_core::wake_unlock::{self, ANDROID_BOUNCER_COMMAND, Pin, Plan, Unlock};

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
    let mut plan = plan(Platform::Android, p)?;
    // No `pin` given: the one `screen_lock` set in this serve session (#3614), if any.
    if plan.pin.is_none() {
        plan.pin = crate::android_screen_lock::remembered_pin(d);
    }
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
    /// [`Guest::sh`] with `line` on no host process's command line: what types the PIN.
    fn sh_unlisted(&self, line: &str) -> Result<(bool, String), String>;
}

impl Guest for Adb {
    fn sh(&self, line: &str) -> Result<(bool, String), String> {
        self.shell_output(line, COMMAND_LIMIT)
    }

    fn sh_unlisted(&self, line: &str) -> Result<(bool, String), String> {
        self.shell_unlisted(line, COMMAND_LIMIT)
    }
}

/// Runs the plan on `g`.
pub(crate) fn unlock(g: &impl Guest, plan: &Plan) -> Result<Value, String> {
    wake_unlock::run(&mut OverShell { g, clock: Clock::Real(Instant::now()) }, plan).map(|o| o.to_json())
}

/// What [`OverShell`] pauses and reads the elapsed time on.
enum Clock {
    Real(Instant),
    /// A test's: `pause` adds to the time instead of sleeping.
    #[cfg(test)]
    Virtual(Duration),
}

struct OverShell<'a, G> {
    g: &'a G,
    clock: Clock,
}

impl<G: Guest> OverShell<'_, G> {
    /// Runs `line`; a failure names `shown`, never the line (which may hold the PIN).
    fn act(&self, line: &str, shown: &str) -> Result<(), String> {
        Self::checked(self.g.sh(line), shown)
    }

    fn checked(ran: Result<(bool, String), String>, shown: &str) -> Result<(), String> {
        match ran {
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

    fn pin_bouncer(&mut self) -> Result<Option<bool>, String> {
        // grep exits 1 when nothing matched: that is the read's answer (unknown), not a failure.
        let (_, out) = self.g.sh(ANDROID_BOUNCER_COMMAND)?;
        Ok(wake_unlock::android_pin_bouncer(&out))
    }

    fn enter(&mut self, pin: &Pin) -> Result<(), String> {
        // Digits only (`Pin::parse`): nothing in them for the shell to read. Off every host
        // command line: `sh_unlisted`.
        Self::checked(self.g.sh_unlisted(&format!("input text {}", pin.digits())), "input text ***").map_err(|e| pin.redact(&e))?;
        self.act("input keyevent KEYCODE_ENTER", "input keyevent KEYCODE_ENTER")
    }

    fn pause(&mut self, d: Duration) {
        match &mut self.clock {
            Clock::Real(_) => std::thread::sleep(d),
            #[cfg(test)]
            Clock::Virtual(t) => *t += d,
        }
    }

    fn elapsed(&self) -> Duration {
        match &self.clock {
            Clock::Real(start) => start.elapsed(),
            #[cfg(test)]
            Clock::Virtual(t) => *t,
        }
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
        /// Every line, in order; one sent through `sh_unlisted` as `unlisted <line>`.
        seen: RefCell<Vec<String>>,
        state: RefCell<(bool, bool, bool)>,
        pin: Option<&'static str>,
        /// Bouncer reads after the dismissal before the PIN bouncer shows.
        late: RefCell<u32>,
    }

    impl Phone {
        /// (awake, keyguard showing, bouncer up)
        fn new(awake: bool, locked: bool, pin: Option<&'static str>) -> Phone {
            Phone { seen: RefCell::default(), state: RefCell::new((awake, locked, false)), pin, late: RefCell::new(0) }
        }

        /// What reached the guest other than reads.
        fn acts(&self) -> Vec<String> {
            self.seen.borrow().iter().filter(|l| *l != ANDROID_COMMAND && *l != ANDROID_BOUNCER_COMMAND).cloned().collect()
        }
    }

    impl Guest for Phone {
        fn sh_unlisted(&self, line: &str) -> Result<(bool, String), String> {
            self.seen.borrow_mut().push(format!("unlisted {line}"));
            self.run(line)
        }

        fn sh(&self, line: &str) -> Result<(bool, String), String> {
            self.seen.borrow_mut().push(line.to_owned());
            self.run(line)
        }
    }

    impl Phone {
        fn run(&self, line: &str) -> Result<(bool, String), String> {
            let mut st = self.state.borrow_mut();
            if line == ANDROID_BOUNCER_COMMAND {
                let mut late = self.late.borrow_mut();
                if st.2 && *late > 0 {
                    *late -= 1;
                }
                let up = st.1 && st.2 && *late == 0;
                return Ok((
                    true,
                    format!(
                        "      isBouncerShowing(): {up}\n    com.android.keyguard.KeyguardPINView{{11163e8 {}.E...... ........ 0,16-720,1072}}\n",
                        if up { 'V' } else { 'G' }
                    ),
                ));
            }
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
                    if st.2 && *self.late.borrow() == 0 && Some(&l["input text ".len()..]) == self.pin {
                        st.1 = false;
                    }
                }
                other => return Ok((false, format!("unexpected {other}"))),
            }
            Ok((true, String::new()))
        }
    }

    /// [`unlock`] on a virtual clock: the waits add up without being slept.
    fn unlock_virtual(g: &Phone, plan: &Plan) -> Result<Value, String> {
        wake_unlock::run(&mut OverShell { g, clock: Clock::Virtual(Duration::ZERO) }, plan).map(|o| o.to_json())
    }

    #[test]
    fn the_guest_reads_parse_as_foreground_reads_them() {
        let f = OverShell { g: &Phone::new(false, true, Some("4821")), clock: Clock::Real(Instant::now()) }.read().expect("read");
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
        // The PIN goes only through the line that is on no host command line.
        assert_eq!(
            g.acts(),
            ["input keyevent KEYCODE_WAKEUP", "wm dismiss-keyguard", "unlisted input text 4821", "input keyevent KEYCODE_ENTER"]
        );
        assert!(g.seen.borrow().iter().filter(|l| !l.starts_with("unlisted ")).all(|l| !l.contains("4821")));
    }

    #[test]
    fn a_slow_bouncer_is_waited_for_before_the_pin_is_typed() {
        let g = Phone::new(true, true, Some("4821"));
        *g.late.borrow_mut() = 6;
        let plan = plan(Platform::Android, &json!({"pin": "4821"})).expect("plan");
        let out = unlock_virtual(&g, &plan).expect("unlocked");
        assert_eq!(out["steps"], json!(["dismiss", "enter_pin"]));
        let seen = g.seen.borrow();
        let typed = seen.iter().position(|l| l.starts_with("unlisted input text")).expect("typed");
        assert_eq!(seen[..typed].iter().filter(|l| *l == ANDROID_BOUNCER_COMMAND).count(), 6, "typed before the bouncer was up");
    }

    #[test]
    fn no_bouncer_means_nothing_is_typed() {
        let g = Phone::new(true, true, Some("4821"));
        *g.late.borrow_mut() = u32::MAX;
        let plan = plan(Platform::Android, &json!({"pin": "4821", "timeout_s": 2})).expect("plan");
        let err = unlock_virtual(&g, &plan).expect_err("no bouncer");
        assert!(err.contains("wasn't entered") && !err.contains("4821"), "{err}");
        assert_eq!(g.acts(), ["wm dismiss-keyguard"]);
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

            fn sh_unlisted(&self, line: &str) -> Result<(bool, String), String> {
                Err(format!("`adb shell` (input) {line}: timed out"))
            }
        }
        let err =
            OverShell { g: &Broken, clock: Clock::Real(Instant::now()) }.enter(&Pin::parse("4821").expect("pin")).expect_err("broken");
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
