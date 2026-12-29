//! `biometric {action: "enroll"}` on Android (#2473): `sim_core::fingerprint_enroll`'s plan over
//! adb and the console. Settings is opened and tapped (`input tap`) over adb and read through
//! simee's UI server (#2114, #5160: the one `observe` runs, or one started for each read; else a
//! `uiautomator dump`), the sensor touched with the console's `finger touch <id>` and `finger remove` (simee's
//! emu and the stock emulator both have them), and the enrollment counted with `dumpsys
//! fingerprint`. A device that already counts an enrollment answers `already: true` before
//! Settings is opened, unless `finger_id` names another finger (#4426).
//!
//! The PIN is a secret: it is never in the result, an error or `help`, and `redact.rs` keeps only
//! its size in the audit log. The line that types it goes through `Guest::sh_unlisted`, so it is
//! on no host command line.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_a11y::A11yNode;
use sim_android::apps::Adb;
use sim_android::{Android, Device};
use sim_core::fingerprint_enroll::{self, COUNT_COMMAND, Enroll, Pin, Plan, START_COMMAND};

use crate::params::{opt_u64, str_param};

/// How long one shell line may take.
const COMMAND_LIMIT: Duration = Duration::from_secs(10);
/// The device's language: the user's choice, else the image's.
const LOCALE_COMMAND: &str = "getprop persist.sys.locale; getprop ro.product.locale";
/// The activity in front (`sim_core::foreground::resumed`).
const FRONT_COMMAND: &str = "dumpsys activity activities";
/// How long `am start -W` may take: it waits for Settings' cold start, slow on a loaded guest.
const START_LIMIT: Duration = Duration::from_secs(30);

/// Runs one shell line in the guest within `limit`: `(exited 0, output)`.
pub(crate) trait Guest {
    fn sh(&self, line: &str, limit: Duration) -> Result<(bool, String), String>;
    /// [`Guest::sh`] with `line` on no host process's command line: what types the PIN.
    fn sh_unlisted(&self, line: &str, limit: Duration) -> Result<(bool, String), String>;
}

impl Guest for Adb {
    fn sh(&self, line: &str, limit: Duration) -> Result<(bool, String), String> {
        self.shell_output(line, limit)
    }

    fn sh_unlisted(&self, line: &str, limit: Duration) -> Result<(bool, String), String> {
        self.shell_unlisted(line, limit)
    }
}

/// A call's plan, its parameters checked before the device is touched.
pub(crate) fn plan(p: &Value) -> Result<Plan, String> {
    // A wrong type is named by its field, never printed: it may be the PIN.
    if p.get("pin").is_some_and(|v| !v.is_null() && !v.is_string()) {
        return Err("`pin` must be a string of digits".into());
    }
    let finger = match p.get("finger_id").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or("finger_id must be an integer, at least 1")?),
    };
    let timeout = match p.get("timeout_s").filter(|v| !v.is_null()) {
        None => None,
        Some(_) => Some(Duration::from_secs(opt_u64(p, "timeout_s").ok_or("`timeout_s` must be a whole number of seconds")?)),
    };
    Plan::new(str_param(p, "pin"), finger, timeout)
}

/// Enrolls one fingerprint on the running device `d`.
pub(crate) fn enroll(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let plan = plan(p)?;
    let phone = Phone { adb: d.adb(android)?, device: &d.info.udid, sdk: android.env.sdk_root.as_deref() };
    run(&mut OverAdb { adb: &phone, sensor: d, start: Instant::now(), sleep: std::thread::sleep }, &plan)
}

/// How many fingerprints user 0 has.
fn count(guest: &impl Guest) -> Result<u64, String> {
    let (_, out) = guest.sh(COUNT_COMMAND, COMMAND_LIMIT)?;
    fingerprint_enroll::enrolled_count(&out, 0)
        .ok_or_else(|| "`dumpsys fingerprint` gave no enrolled count: this image may have no fingerprint sensor".into())
}

/// How many fingerprints the running device `d` has.
pub(crate) fn enrolled(android: &Android, d: &Device) -> Result<u64, String> {
    count(&d.adb(android)?)
}

/// `biometric {action: "status"}` (#4785): what is enrolled; changes nothing.
pub(crate) fn status(android: &Android, d: &Device) -> Result<Value, String> {
    let n = enrolled(android, d)?;
    Ok(json!({"action": "status", "enrolled": n > 0, "enrolled_count": n}))
}

/// `biometric {action: "unenroll"}` (#4785), as AutoMobile does it: the system drops every
/// fingerprint when the screen lock goes, so the lock is cleared with `pin` and the same PIN set
/// again. With none enrolled the lock isn't touched.
pub(crate) fn unenroll(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let pin = str_param(p, "pin").ok_or("give `pin`, the screen lock's PIN: the fingerprints go when the lock is cleared and set again")?;
    sim_core::wake_unlock::Pin::parse(pin)?;
    let adb = d.adb(android)?;
    unenroll_over(&adb, pin, |lock| crate::android_screen_lock::call(android, d, &lock).map(drop), std::thread::sleep)
}

fn unenroll_over(
    guest: &impl Guest,
    pin: &str,
    mut lock: impl FnMut(Value) -> Result<(), String>,
    sleep: fn(Duration),
) -> Result<Value, String> {
    let answer = |before: u64, already: bool| json!({"action": "unenroll", "enrolled": false, "enrolled_before": before, "enrolled_count": 0, "already": already});
    let before = count(guest)?;
    if before == 0 {
        return Ok(answer(0, true));
    }
    lock(json!({"none": true, "old": pin}))?;
    // The fingerprint service hears of the lock's end a moment later.
    let mut left = count(guest);
    for _ in 0..20 {
        if left == Ok(0) {
            break;
        }
        sleep(Duration::from_millis(500));
        left = count(guest);
    }
    lock(json!({"pin": pin})).map_err(|e| format!("the screen lock was cleared, but setting its PIN again failed: {e}"))?;
    match left? {
        0 => Ok(answer(before, false)),
        n => Err(format!("{n} of {before} fingerprints are still enrolled 10 s after the screen lock was cleared (its PIN is set again)")),
    }
}

/// The sensor: the console's `finger touch` then `finger remove`.
pub(crate) trait Sensor {
    fn touch(&self, finger: u32) -> Result<(), String>;
}

impl Sensor for Device {
    fn touch(&self, finger: u32) -> Result<(), String> {
        self.finger_touch(finger)
    }
}

/// The screen's accessibility tree.
pub(crate) trait Screen {
    fn tree(&self) -> Result<A11yNode, String>;
}

/// A device's shell and its screen.
struct Phone<'a> {
    adb: Adb,
    /// What `observe` calls the device.
    device: &'a str,
    sdk: Option<&'a std::path::Path>,
}

impl Guest for Phone<'_> {
    fn sh(&self, line: &str, limit: Duration) -> Result<(bool, String), String> {
        self.adb.sh(line, limit)
    }

    fn sh_unlisted(&self, line: &str, limit: Duration) -> Result<(bool, String), String> {
        self.adb.sh_unlisted(line, limit)
    }
}

impl Screen for Phone<'_> {
    fn tree(&self) -> Result<A11yNode, String> {
        crate::observe::android_screen_auto(self.device, &self.adb, self.sdk, false).map(|((tree, ..), _)| tree)
    }
}

pub(crate) fn run<G: Guest + Screen, S: Sensor>(e: &mut OverAdb<'_, G, S>, plan: &Plan) -> Result<Value, String> {
    fingerprint_enroll::run(e, plan).map(|o| o.to_json())
}

pub(crate) struct OverAdb<'a, G, S> {
    pub(crate) adb: &'a G,
    pub(crate) sensor: &'a S,
    pub(crate) start: Instant,
    /// How a settle pause is waited out (`std::thread::sleep`; tests skip it).
    pub(crate) sleep: fn(Duration),
}

impl<G: Guest, S> OverAdb<'_, G, S> {
    /// Runs `line`, whose output is the answer; a failure names `line` (never the PIN's).
    fn out(&self, line: &str) -> Result<String, String> {
        self.within(line, COMMAND_LIMIT)
    }

    fn within(&self, line: &str, limit: Duration) -> Result<String, String> {
        match self.adb.sh(line, limit)? {
            (true, out) => Ok(out),
            (false, out) => Err(format!("`{line}` failed: {}", out.trim())),
        }
    }
}

impl<G: Guest + Screen, S: Sensor> Enroll for OverAdb<'_, G, S> {
    fn start(&mut self) -> Result<String, String> {
        self.within(START_COMMAND, START_LIMIT)
    }

    fn dump(&mut self) -> Result<String, String> {
        self.out(COUNT_COMMAND)
    }

    fn screen(&mut self) -> Result<A11yNode, String> {
        self.adb.tree()
    }

    fn enter(&mut self, pin: &Pin) -> Result<(), String> {
        // Digits only (`Pin::parse`): nothing in them for the shell to read. Off every host
        // command line: `sh_unlisted`.
        match self.adb.sh_unlisted(&format!("input text {}", pin.digits()), COMMAND_LIMIT) {
            Ok((true, _)) => {}
            Ok((false, out)) => return Err(pin.redact(&format!("`input text ***` failed: {}", out.trim()))),
            Err(e) => return Err(pin.redact(&format!("`input text ***`: {e}"))),
        }
        self.out("input keyevent KEYCODE_ENTER").map(drop)
    }

    fn touch(&mut self, finger: u32) -> Result<(), String> {
        self.sensor.touch(finger)
    }

    fn tap(&mut self, x: i32, y: i32) -> Result<(), String> {
        self.out(&format!("input tap {x} {y}")).map(drop)
    }

    fn home(&mut self) -> Result<(), String> {
        self.out("input keyevent KEYCODE_HOME").map(drop)
    }

    fn pause(&mut self, d: Duration) {
        (self.sleep)(d);
    }

    fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    fn locale(&mut self) -> Option<String> {
        let out = self.out(LOCALE_COMMAND).ok()?;
        out.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_owned)
    }

    fn foreground(&mut self) -> Option<String> {
        let r = sim_core::foreground::resumed(&self.out(FRONT_COMMAND).ok()?, 0)?;
        Some(format!("{}/{}", r.package, r.activity))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sim_a11y::uiautomator;
    use std::cell::RefCell;

    /// A guest in Settings' enroll flow: each read is the uiautomator dump of its page; the PIN
    /// moves it past the confirm screen, More and I agree past the intro, and 3 touches enroll.
    struct Fake {
        seen: RefCell<Vec<String>>,
        page: RefCell<usize>,
        touches: RefCell<u32>,
        /// Fingerprints enrolled before the call.
        enrolled: u32,
    }

    const PAGES: [&str; 4] = [
        r#"<node text="" resource-id="com.android.settings:id/password_entry" class="android.widget.EditText" bounds="[0,800][1080,900]" />"#,
        r#"<node text="More" resource-id="" class="android.widget.Button" clickable="true" bounds="[800,2100][1000,2200]" />"#,
        r#"<node text="I agree" resource-id="" class="android.widget.Button" clickable="true" bounds="[800,2100][1000,2200]" />"#,
        r#"<node text="Touch the sensor" resource-id="" class="android.widget.TextView" bounds="[0,300][1080,400]" />"#,
    ];

    impl Fake {
        fn new() -> Fake {
            Fake { seen: RefCell::default(), page: RefCell::new(0), touches: RefCell::new(0), enrolled: 0 }
        }

        fn run(&self, line: &str) -> Result<(bool, String), String> {
            let mut page = self.page.borrow_mut();
            match line {
                START_COMMAND => Ok((true, "Status: ok\n".into())),
                COUNT_COMMAND => {
                    let count = self.enrolled + u32::from(*self.touches.borrow() >= 3);
                    Ok((true, format!("{{\"prints\":[{{\"id\":0,\"count\":{count}}}]}}\n")))
                }
                "input text 4821" if *page == 0 => {
                    *page = 1;
                    Ok((true, String::new()))
                }
                "input tap 900 2150" if (1..=2).contains(&*page) => {
                    *page += 1;
                    Ok((true, String::new()))
                }
                "input keyevent KEYCODE_ENTER" | "input keyevent KEYCODE_HOME" => Ok((true, String::new())),
                other => Ok((false, format!("unexpected {other}"))),
            }
        }
    }

    impl Guest for Fake {
        fn sh(&self, line: &str, _: Duration) -> Result<(bool, String), String> {
            self.seen.borrow_mut().push(line.to_owned());
            self.run(line)
        }

        fn sh_unlisted(&self, line: &str, _: Duration) -> Result<(bool, String), String> {
            self.seen.borrow_mut().push(format!("unlisted {line}"));
            self.run(line)
        }
    }

    impl Screen for Fake {
        fn tree(&self) -> Result<A11yNode, String> {
            let page = PAGES[*self.page.borrow()];
            uiautomator::parse(&format!(r#"<?xml version="1.0"?><hierarchy rotation="0">{page}</hierarchy>"#))
        }
    }

    impl Sensor for Fake {
        fn touch(&self, finger: u32) -> Result<(), String> {
            self.seen.borrow_mut().push(format!("finger touch {finger}"));
            *self.touches.borrow_mut() += 1;
            Ok(())
        }
    }

    #[test]
    fn settings_is_driven_to_one_more_enrollment() {
        let phone = Fake::new();
        let plan = plan(&json!({"device": "x", "action": "enroll", "pin": "4821", "finger_id": 2})).expect("plan");
        let mut e = OverAdb { adb: &phone, sensor: &phone, start: Instant::now(), sleep: |_| {} };
        let out = run(&mut e, &plan).expect("enrolled");
        assert_eq!(out["enrolled"], true, "{out}");
        assert_eq!((out["finger_id"].as_u64(), out["enrolled_count"].as_u64(), out["touches"].as_u64()), (Some(2), Some(1), Some(3)));
        assert_eq!(out["taps"], json!(["More", "I agree"]));
        assert!(!out.to_string().contains("4821"), "{out}");
        let seen = phone.seen.borrow();
        assert_eq!(seen.first().map(String::as_str), Some(COUNT_COMMAND));
        assert_eq!(seen.last().map(String::as_str), Some("input keyevent KEYCODE_HOME"));
        // The PIN went only through the line on no host command line.
        assert!(seen.contains(&"unlisted input text 4821".to_owned()));
        assert!(seen.iter().filter(|l| !l.starts_with("unlisted ")).all(|l| !l.contains("4821")));
    }

    /// #4426: the second enroll of a device (no `finger_id`) reads the count and stops there.
    #[test]
    fn a_second_enroll_answers_already_and_opens_nothing() {
        let phone = Fake { enrolled: 1, ..Fake::new() };
        let plan = plan(&json!({"device": "x", "action": "enroll", "pin": "4821"})).expect("plan");
        let mut e = OverAdb { adb: &phone, sensor: &phone, start: Instant::now(), sleep: |_| {} };
        let out = run(&mut e, &plan).expect("already");
        assert_eq!(
            (out["already"].as_bool(), out["enrolled"].as_bool(), out["enrolled_count"].as_u64()),
            (Some(true), Some(false), Some(1))
        );
        assert_eq!(*phone.seen.borrow(), [COUNT_COMMAND], "only the count was read");
        // A named finger is enrolled beside it.
        let phone = Fake { enrolled: 1, ..Fake::new() };
        let plan = super::plan(&json!({"pin": "4821", "finger_id": 2})).expect("plan");
        let mut e = OverAdb { adb: &phone, sensor: &phone, start: Instant::now(), sleep: |_| {} };
        let out = run(&mut e, &plan).expect("enrolled");
        assert_eq!((out["enrolled"].as_bool(), out["enrolled_count"].as_u64(), out["finger_id"].as_u64()), (Some(true), Some(2), Some(2)));
    }

    /// #4785: every finger goes with the screen lock, whose PIN is set again.
    #[test]
    fn unenroll_clears_the_lock_and_sets_the_same_pin_again() {
        struct Lock(RefCell<Vec<Value>>, u32);
        impl Guest for Lock {
            fn sh(&self, line: &str, _: Duration) -> Result<(bool, String), String> {
                assert_eq!(line, COUNT_COMMAND);
                // Gone once the lock is, when this guest drops them at all.
                let n = if self.0.borrow().is_empty() || self.1 > 5 { self.1 } else { 0 };
                Ok((true, format!("{{\"prints\":[{{\"id\":0,\"count\":{n}}}]}}\n")))
            }
            fn sh_unlisted(&self, _: &str, _: Duration) -> Result<(bool, String), String> {
                Err("nothing is typed".into())
            }
        }
        let go = |guest: &Lock| {
            super::unenroll_over(
                guest,
                "4821",
                |l| {
                    guest.0.borrow_mut().push(l);
                    Ok(())
                },
                |_| {},
            )
        };
        let phone = Lock(RefCell::default(), 2);
        let out = go(&phone).expect("removed");
        assert_eq!(
            (out["enrolled_before"].as_u64(), out["enrolled_count"].as_u64(), out["already"].as_bool()),
            (Some(2), Some(0), Some(false))
        );
        assert!(!out.to_string().contains("4821"));
        assert_eq!(*phone.0.borrow(), [json!({"none": true, "old": "4821"}), json!({"pin": "4821"})]);
        let bare = Lock(RefCell::default(), 0);
        assert_eq!(go(&bare).expect("none")["already"], true);
        assert!(bare.0.borrow().is_empty(), "the lock wasn't touched");
        let stuck = Lock(RefCell::default(), 6);
        assert!(go(&stuck).expect_err("stuck").contains("6 of 6 fingerprints are still enrolled"));
        assert_eq!(stuck.0.borrow().len(), 2, "the PIN is back all the same");
    }

    #[test]
    fn the_locale_and_the_front_activity_are_read_over_the_shell() {
        struct Front;
        impl Guest for Front {
            fn sh(&self, line: &str, _: Duration) -> Result<(bool, String), String> {
                Ok(match line {
                    LOCALE_COMMAND => (true, "\nen-US\n".into()),
                    FRONT_COMMAND => (
                        true,
                        "Display #0 (activities from top to bottom):\n  topResumedActivity=ActivityRecord{8a u0 \
                         com.google.android.apps.nexuslauncher/.NexusLauncherActivity t2}\n"
                            .into(),
                    ),
                    _ => (false, String::new()),
                })
            }

            fn sh_unlisted(&self, _: &str, _: Duration) -> Result<(bool, String), String> {
                Ok((false, String::new()))
            }
        }
        impl Screen for Front {
            fn tree(&self) -> Result<A11yNode, String> {
                Err("not read".into())
            }
        }
        let mut e = OverAdb { adb: &Front, sensor: &Fake::new(), start: Instant::now(), sleep: |_| {} };
        assert_eq!(e.locale().as_deref(), Some("en-US"), "the image's when the user chose none");
        assert_eq!(
            e.foreground().as_deref(),
            Some("com.google.android.apps.nexuslauncher/com.google.android.apps.nexuslauncher.NexusLauncherActivity")
        );
    }

    #[test]
    fn a_failed_pin_entry_names_no_pin() {
        struct Broken;
        impl Guest for Broken {
            fn sh(&self, line: &str, _: Duration) -> Result<(bool, String), String> {
                Ok((false, format!("error: {line}")))
            }

            fn sh_unlisted(&self, line: &str, _: Duration) -> Result<(bool, String), String> {
                Err(format!("`adb shell` (input) {line}: timed out"))
            }
        }
        impl Screen for Broken {
            fn tree(&self) -> Result<A11yNode, String> {
                Err("no screen".into())
            }
        }
        let mut e = OverAdb { adb: &Broken, sensor: &Fake::new(), start: Instant::now(), sleep: |_| {} };
        let err = e.enter(&Pin::parse("4821").expect("pin")).expect_err("broken");
        assert!(!err.contains("4821") && err.contains("input text ***"), "{err}");
    }

    #[test]
    fn parameters_are_refused_before_anything_runs_and_never_echoed() {
        for p in [
            json!({"action": "enroll"}),
            json!({"pin": 4821}),
            json!({"pin": "48a1"}),
            json!({"pin": "4821", "finger_id": 0}),
            json!({"pin": "4821", "finger_id": "1"}),
            json!({"pin": "4821", "timeout_s": "x"}),
        ] {
            let err = plan(&p).expect_err(&p.to_string());
            assert!(!err.contains("4821") && !err.contains("48a1"), "{err}");
        }
    }
}
