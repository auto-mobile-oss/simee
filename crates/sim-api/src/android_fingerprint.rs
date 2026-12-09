//! `biometric {action: "enroll"}` on Android (#2473): `sim_core::fingerprint_enroll`'s plan over
//! adb and the console. Settings is opened and read (`uiautomator dump`) and tapped (`input tap`)
//! over adb, the sensor touched with the console's `finger touch <id>` and `finger remove` (simee's
//! emu and the stock emulator both have them), and the enrollment counted with `dumpsys
//! fingerprint`.
//!
//! The PIN is a secret: it is never in the result, an error or `help`, and `redact.rs` keeps only
//! its size in the audit log. The line that types it goes through `Guest::sh_unlisted`, so it is
//! on no host command line.

use std::time::{Duration, Instant};

use serde_json::Value;
use sim_a11y::A11yNode;
use sim_android::apps::Adb;
use sim_android::{Android, Device};
use sim_core::fingerprint_enroll::{self, COUNT_COMMAND, Enroll, Pin, Plan, START_COMMAND};

use crate::params::{opt_u64, str_param};

/// How long one shell line may take.
const COMMAND_LIMIT: Duration = Duration::from_secs(10);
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
    let adb = d.adb(android)?;
    run(&mut OverAdb { adb: &adb, sensor: d, start: Instant::now(), sleep: std::thread::sleep }, &plan)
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

/// The screen as uiautomator dumps it.
pub(crate) trait Screen {
    fn tree(&self) -> Result<A11yNode, String>;
}

impl Screen for Adb {
    fn tree(&self) -> Result<A11yNode, String> {
        self.a11y_tree()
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sim_a11y::uiautomator;
    use std::cell::RefCell;

    /// A guest in Settings' enroll flow: each read is the uiautomator dump of its page; the PIN
    /// moves it past the confirm screen, More and I agree past the intro, and 3 touches enroll.
    struct Phone {
        seen: RefCell<Vec<String>>,
        page: RefCell<usize>,
        touches: RefCell<u32>,
    }

    const PAGES: [&str; 4] = [
        r#"<node text="" resource-id="com.android.settings:id/password_entry" class="android.widget.EditText" bounds="[0,800][1080,900]" />"#,
        r#"<node text="More" resource-id="" class="android.widget.Button" clickable="true" bounds="[800,2100][1000,2200]" />"#,
        r#"<node text="I agree" resource-id="" class="android.widget.Button" clickable="true" bounds="[800,2100][1000,2200]" />"#,
        r#"<node text="Touch the sensor" resource-id="" class="android.widget.TextView" bounds="[0,300][1080,400]" />"#,
    ];

    impl Phone {
        fn new() -> Phone {
            Phone { seen: RefCell::default(), page: RefCell::new(0), touches: RefCell::new(0) }
        }

        fn run(&self, line: &str) -> Result<(bool, String), String> {
            let mut page = self.page.borrow_mut();
            match line {
                START_COMMAND => Ok((true, "Status: ok\n".into())),
                COUNT_COMMAND => {
                    Ok((true, format!("{{\"prints\":[{{\"id\":0,\"count\":{}}}]}}\n", u32::from(*self.touches.borrow() >= 3))))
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

    impl Guest for Phone {
        fn sh(&self, line: &str, _: Duration) -> Result<(bool, String), String> {
            self.seen.borrow_mut().push(line.to_owned());
            self.run(line)
        }

        fn sh_unlisted(&self, line: &str, _: Duration) -> Result<(bool, String), String> {
            self.seen.borrow_mut().push(format!("unlisted {line}"));
            self.run(line)
        }
    }

    impl Screen for Phone {
        fn tree(&self) -> Result<A11yNode, String> {
            let page = PAGES[*self.page.borrow()];
            uiautomator::parse(&format!(r#"<?xml version="1.0"?><hierarchy rotation="0">{page}</hierarchy>"#))
        }
    }

    impl Sensor for Phone {
        fn touch(&self, finger: u32) -> Result<(), String> {
            self.seen.borrow_mut().push(format!("finger touch {finger}"));
            *self.touches.borrow_mut() += 1;
            Ok(())
        }
    }

    #[test]
    fn settings_is_driven_to_one_more_enrollment() {
        let phone = Phone::new();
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
        let mut e = OverAdb { adb: &Broken, sensor: &Phone::new(), start: Instant::now(), sleep: |_| {} };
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
