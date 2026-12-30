use std::cell::RefCell;
use std::collections::BTreeMap;

use super::*;

/// A phone that keeps what the steps change.
#[derive(Default)]
struct Phone {
    log: RefCell<Vec<String>>,
    ops: RefCell<BTreeMap<String, String>>,
    lost: RefCell<Vec<String>>,
    asleep: std::cell::Cell<bool>,
    home: std::cell::Cell<bool>,
    unplugged: std::cell::Cell<bool>,
}

const CAMERA: &str = "android.permission.CAMERA";
const POST: &str = "android.permission.POST_NOTIFICATIONS";

impl Shell for Phone {
    fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
        let line = argv.join(" ");
        self.log.borrow_mut().push(line.clone());
        let words: Vec<&str> = line.split(' ').collect();
        let out = match words[..] {
            ["appops", "get", _, op] => match self.ops.borrow().get(op) {
                Some(mode) => mode.clone(),
                None => "No operations.\nDefault mode: allow\n".into(),
            },
            // Exact alarms are kept from an app that never asked for them.
            ["appops", "set", "--uid", _, "SCHEDULE_EXACT_ALARM", _] => String::new(),
            ["appops", "set", _, op, mode] => {
                self.ops.borrow_mut().insert(op.into(), format!("{op}: {mode}\n"));
                String::new()
            }
            ["pm", "revoke", _, p] => {
                self.lost.borrow_mut().push(p.into());
                String::new()
            }
            ["pm", "grant", _, p] => {
                self.lost.borrow_mut().retain(|l| l != p);
                String::new()
            }
            ["dumpsys", "package", p] => {
                let has = |n: &str| !self.lost.borrow().iter().any(|l| l == n);
                format!(
                    "  Package [{p}] (1):\n    User 0: installed=true stopped=false\n      runtime permissions:\n        {CAMERA}: granted={}\n        {POST}: granted={}\n",
                    has(CAMERA),
                    has(POST)
                )
            }
            ["dumpsys", "alarm"] => "Current Alarm Manager state:\n".into(),
            ["dumpsys", "power"] => format!("  mWakefulness={}\n", if self.asleep.get() { "Asleep" } else { "Awake" }),
            ["dumpsys", "activity", "activities"] => {
                let front = if self.home.get() { "com.launcher/.Home" } else { "a.b/.Main" };
                format!("Display #0 (activities from top to bottom):\n  topResumedActivity=ActivityRecord{{1 u0 {front} t1}}\n")
            }
            ["dumpsys", "battery", what] => {
                self.unplugged.set(what == "unplug");
                String::new()
            }
            ["input", "keyevent", key] => {
                match key {
                    "KEYCODE_SLEEP" => self.asleep.set(true),
                    "KEYCODE_WAKEUP" => self.asleep.set(false),
                    _ => self.home.set(true),
                }
                String::new()
            }
            ["am", "start", ..] => {
                self.home.set(true);
                String::new()
            }
            _ => String::new(),
        };
        Ok((out, Some(0)))
    }
}

fn go(phone: &Phone, path: &Path, id: &str, on: bool) -> Value {
    run_profile(phone, Some(path), core::profile(id).expect("profile"), "a.b", on).unwrap_or_else(|e| panic!("{id}: {e}"))
}

#[test]
fn ops_battery_and_permissions_are_taken_and_given_back() {
    let phone = Phone::default();
    let path = crate::TestStore::new("kill-profile", |dir| dir.join("fault.json"));
    let on = go(&phone, &path, "sony-stamina", true);
    assert_eq!(on["steps"], json!(["battery_unplug", "app_op", "app_op"]));
    assert!(phone.unplugged.get());
    assert_eq!(on["results"][1], json!({"op": "RUN_ANY_IN_BACKGROUND", "mode": "ignore"}));
    let kept = on["results"][2]["note"].as_str().expect("a note");
    assert!(kept.contains("Android keeps SCHEDULE_EXACT_ALARM at default"), "{kept}");
    // A second profile on the same app keeps the first one's modes to put back.
    go(&phone, &path, "samsung-auto-disable", true);
    let got = phone.lost.borrow().clone();
    assert_eq!(got, [CAMERA, POST]);
    let state = read_record(Some(&path)).expect("record");
    assert_eq!((state.packages[0].ops.len(), state.packages[0].revoked.len(), state.unplugged), (2, 2, true));

    let off = go(&phone, &path, "samsung-auto-disable", false);
    assert_eq!(off["steps"], json!(["hibernate", "permissions_revoke"]));
    assert!(phone.lost.borrow().is_empty());
    go(&phone, &path, "sony-stamina", false);
    assert_eq!(phone.ops.borrow()["RUN_ANY_IN_BACKGROUND"], "RUN_ANY_IN_BACKGROUND: default\n");
    assert!(!phone.unplugged.get() && read_record(Some(&path)).expect("record").is_empty());
}

#[test]
fn a_swipe_and_another_app_leave_before_the_stop() {
    let phone = Phone::default();
    let path = crate::TestStore::new("kill-profile-swipe", |dir| dir.join("fault.json"));
    for id in ["recents-swipe-force-stop", "samsung-foreground-kill"] {
        phone.home.set(false);
        let on = go(&phone, &path, id, true);
        assert_eq!((&on["results"][0]["front"], &on["steps"][1]), (&json!("com.launcher"), &json!("force_stop")), "{on}");
        assert_eq!(go(&phone, &path, id, false)["steps"], json!([]));
    }
    let boot = go(&phone, &path, "xiaomi-autostart-off", true)["results"][2]["boot"].clone();
    assert_eq!((&boot["would_run"], &boot["receivers"]), (&json!(false), &json!([])));
}

#[test]
fn the_screen_goes_off_for_its_time_and_wakes_only_if_it_was_on() {
    let phone = Phone::default();
    let path = crate::TestStore::new("kill-profile-screen", |dir| dir.join("fault.json"));
    let mut run = Run { sh: &phone, record_path: Some(&path), package: "a.b", ran: Vec::new(), wait: |_| {} };
    let act = Act::ScreenOff { seconds: 60 };
    run.step(act, true).expect("off");
    assert!(phone.asleep.get() && read_record(Some(&path)).expect("record").screen_off);
    // Off already: it isn't simee's to wake twice.
    run.step(act, true).expect("still off");
    run.step(act, false).expect("on");
    assert!(!phone.asleep.get());
    phone.asleep.set(true);
    run.step(act, true).expect("was off");
    run.step(act, false).expect("left off");
    assert!(phone.asleep.get());
}
