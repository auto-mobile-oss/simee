#![allow(clippy::unwrap_used)]

use super::*;
use crate::by_selector::Io;

const CLOSED_PX: (i64, i64) = (1080, 2092);
const OPEN_PX: (i64, i64) = (2208, 1840);

#[derive(Clone, Copy, Default, PartialEq)]
enum App {
    #[default]
    Good,
    /// Ends when the hinge turns around while moving.
    CrashesOnReversal,
    /// Keeps the first screen's layout after the n-th swap of screens.
    StaleAfter(u32),
    /// Is late to lay out, but gets there.
    Slow,
    /// Laid out wrong from the start.
    Broken,
}

/// A foldable with one app, on a clock that only sleeping moves.
#[derive(Default)]
struct Fake {
    now: u64,
    angle: f64,
    way: f64,
    app: App,
    pid: Option<i64>,
    swaps: u32,
    swapped_at: u64,
    /// The closed screen stays in use until then, whatever the hinge says.
    opens_at: u64,
    /// A plain fold's pose: until then an angle has no effect, and the same one again has none after it.
    held_until: u64,
    told: Option<f64>,
    /// Whether `fold` says that it is held, as it does of simee's own.
    says_held: bool,
    stale: bool,
    locks: bool,
    locked: bool,
    cancel_at: Option<u64>,
    sent: Vec<(String, Value)>,
}

impl Fake {
    fn new(app: App) -> Fake {
        Fake { angle: 180.0, app, ..Fake::default() }
    }

    fn px(&self, closed: bool) -> (i64, i64) {
        if closed { CLOSED_PX } else { OPEN_PX }
    }

    fn turn(&mut self, to: f64) {
        let way = (to - self.angle).signum();
        if to != self.angle {
            if self.way != 0.0 && way != self.way && self.angle > 0.0 && self.angle < 180.0 && self.app == App::CrashesOnReversal {
                self.pid = None;
            }
            self.way = way;
        }
        let was = self.angle < 30.0;
        self.angle = to;
        if was != (to < 30.0) {
            self.swaps += 1;
            self.swapped_at = self.now;
            self.stale = matches!(self.app, App::StaleAfter(n) if self.swaps >= n && self.pid.is_some());
            self.locked |= self.locks && !was;
        }
        if to <= 0.0 || to >= 180.0 {
            self.way = 0.0;
        }
    }
}

impl Io for Fake {
    fn observe(&mut self) -> Result<Value, String> {
        let closed = self.angle < 30.0 || self.now < self.opens_at;
        let (w, h) = self.px(closed);
        let late = self.app == App::Slow && self.now < self.swapped_at + 900;
        let (cw, ch) = self.px(closed != (self.stale || late));
        let content = json!({"key": "a/page", "role": "group", "bounds": {"x": 0, "y": 0, "width": cw, "height": ch}, "children": []});
        // Wrong with no fold at all: a window of half the screen.
        let h = if self.app == App::Broken { h / 2 } else { h };
        let bounds = json!({"x": 0, "y": 0, "width": w, "height": h});
        Ok(
            json!({"wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1, "device_uptime_ms": 1, "source": "uiautomation", "read_ms": 1,
            "displays": [], "windows": [{"id": 1, "kind": "app", "app": "com.example", "display": 0, "layer": 1, "active": true, "focused": true, "pip": false, "hash": "",
            "bounds": bounds, "root": {"key": "a", "role": "group", "bounds": bounds, "children": [content]}}]}),
        )
    }

    fn send(&mut self, method: &str, call: Value) -> Result<Value, String> {
        assert_eq!(call["device"], "phone", "{method} names the device");
        self.sent.push((method.to_owned(), call.clone()));
        match method {
            "fold" => {
                let to = call["angle"].as_f64().unwrap();
                if self.told.replace(to) != Some(to) && self.now >= self.held_until {
                    self.turn(to);
                }
            }
            "console" => self.turn(call["command"].as_str().unwrap().strip_prefix("sensor set hinge-angle0 ").unwrap().parse().unwrap()),
            "launch" => self.pid = Some(41),
            "wake_and_unlock" => self.locked = false,
            _ => {}
        }
        let (w, h) = match call["display"].as_str() {
            Some(which) => self.px(which == "outer"),
            // The swap to the open screen takes a while.
            None => self.px(self.angle < 30.0 || self.now < self.opens_at),
        };
        Ok(match method {
            "fold" if self.says_held && self.now < self.held_until => json!({"held_s": (self.held_until - self.now).div_ceil(1_000)}),
            "screen" => json!({"width": w, "height": h}),
            "info" => json!({"profile": {"fold": {"angle": self.angle}}}),
            "app_state" => {
                json!({"pid": self.pid, "state": if self.pid.is_none() { "not_running" } else if self.locked { "background" } else { "foreground" }})
            }
            "foreground" => json!({"keyguard_showing": self.locked, "screen_on": true}),
            "crash_reports" => json!([{"at": null, "summary": "boom"}]),
            _ => json!({}),
        })
    }

    fn now_ms(&mut self) -> u64 {
        self.now
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.now += ms;
    }

    fn canceled(&mut self) -> bool {
        self.cancel_at.is_some_and(|at| self.now >= at)
    }
}

fn stress(io: &mut Fake, platform: Platform, more: Value) -> Result<Value, String> {
    let mut p = json!({"device": "phone", "bundle_id": "com.example", "cycles": 6, "seed": 7});
    p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    let dir = std::env::temp_dir().join(format!("simee-fold-stress-{}", std::process::id()));
    let r = run(io, platform, Some(dir.join("phone.png")), &p, &Request::parse(&p)?);
    let _ = std::fs::remove_dir_all(dir);
    r
}

#[test]
fn a_good_app_passes_and_the_hinge_goes_back() {
    for platform in [Platform::Android, Platform::Ios] {
        let mut io = Fake { locks: platform == Platform::Android, ..Fake::new(App::Good) };
        let r = stress(&mut io, platform, json!({})).unwrap();
        assert_eq!((&r["passed"], &r["steps"], &r["seed"], &r["hinge"]), (&json!(true), &json!(12), &json!(7), &json!(180.0)), "{r}");
        assert_eq!(r["screens"], json!({"closed": {"width": 1080, "height": 2092}, "open": {"width": 2208, "height": 1840}}));
        assert!(r.get("failure").is_none() && r.get("again").is_none() && io.angle == 180.0);
        let moved = io.sent.iter().filter(|(m, _)| m == if platform == Platform::Ios { "fold" } else { "console" }).count();
        assert!(moved > 50, "the hinge is swept, not set: {moved}");
    }
    // An app that is in front is left on the screen it shows.
    let mut io = Fake { pid: Some(9), ..Fake::new(App::Good) };
    stress(&mut io, Platform::Ios, json!({"cycles": 1})).unwrap();
    assert!(!io.sent.iter().any(|(m, _)| m == "launch"));
    // A device that starts half closed is left that way.
    let mut io = Fake { angle: 75.0, ..Fake::new(App::Slow) };
    let r = stress(&mut io, Platform::Android, json!({"cycles": 1})).unwrap();
    assert_eq!((&r["passed"], io.angle), (&json!(true), 75.0), "{r}");
}

#[test]
fn a_crash_on_a_reversal_is_found_with_its_step_and_report() {
    let mut io = Fake::new(App::CrashesOnReversal);
    let r = stress(&mut io, Platform::Android, json!({})).unwrap();
    let f = &r["failure"];
    assert_eq!(
        (&r["passed"], &f["id"], &f["kind"], &f["crash"]["summary"]),
        (&json!(false), &json!("not_running"), &json!("reversal"), &json!("boom")),
        "{r}"
    );
    assert!(f["screenshot"].as_str().unwrap().ends_with("phone.png") && f["moves"].as_array().unwrap().len() >= 3);
    assert_eq!(io.angle, 180.0);
    // The parameters it answers find the same step again.
    let again = stress(&mut Fake::new(App::CrashesOnReversal), Platform::Android, r["again"].clone()).unwrap();
    assert_eq!((&again["failure"]["step"], &again["failure"]["moves"]), (&f["step"], &f["moves"]));
}

#[test]
fn a_slow_first_swap_is_not_taken_for_the_open_screen() {
    let mut io = Fake { angle: 0.0, opens_at: 2_500, ..Fake::new(App::Good) };
    let r = stress(&mut io, Platform::Ios, json!({"cycles": 2})).unwrap();
    assert_eq!((&r["passed"], &r["hinge"]), (&json!(true), &json!(0.0)), "{r}");
    assert_eq!(r["screens"]["open"], json!({"width": 2208, "height": 1840}));
}

#[test]
fn a_plain_fold_just_before_is_waited_out() {
    let mut io = Fake { angle: 0.0, held_until: 9_000, told: Some(180.0), ..Fake::new(App::Good) };
    let r = stress(&mut io, Platform::Ios, json!({"cycles": 1})).unwrap();
    assert_eq!((&r["passed"], &r["hinge"]), (&json!(true), &json!(0.0)), "{r}");
    // One that left it open shows only when the first close does nothing, unless it is asked after.
    let mut io = Fake { held_until: 9_000, told: Some(180.0), says_held: true, ..Fake::new(App::Good) };
    let r = stress(&mut io, Platform::Ios, json!({"cycles": 1})).unwrap();
    assert_eq!((&r["passed"], &r["hinge"]), (&json!(true), &json!(180.0)), "{r}");
}

#[test]
fn a_layout_for_the_other_screen_is_found() {
    let r = stress(&mut Fake::new(App::StaleAfter(3)), Platform::Ios, json!({})).unwrap();
    assert_eq!(r["failure"]["id"], "other_screen", "{r}");
    assert!(r["failure"]["step"].as_u64() > Some(1));
    assert!(r["failure"]["crash"].is_null());
    let e = stress(&mut Fake::new(App::Broken), Platform::Ios, json!({})).unwrap_err();
    assert!(e.contains("before any fold"), "{e}");
}

#[test]
fn a_canceled_run_ends_and_puts_the_hinge_back() {
    let mut io = Fake { cancel_at: Some(1), ..Fake::new(App::Good) };
    let r = stress(&mut io, Platform::Android, json!({})).unwrap();
    assert_eq!((&r["canceled"], &r["passed"], io.angle), (&json!(true), &json!(false), 180.0), "{r}");
    assert!(r["steps"].as_u64().unwrap() < 12);
}

#[test]
fn bad_parameters_are_refused() {
    for (p, says) in [
        (json!({}), "bundle_id"),
        (json!({"bundle_id": "a", "cycles": 0}), "1 to 1000"),
        (json!({"bundle_id": "a", "cycles": 1001}), "1 to 1000"),
        (json!({"bundle_id": "a", "seed": u64::MAX}), "2^53"),
    ] {
        let e = Request::parse(&p).err().unwrap();
        assert!(e.contains(says), "{e}");
    }
    assert_eq!(picture("../a b").unwrap_or_default().file_name(), Some(std::ffi::OsStr::new(".._a_b.png")));
}
