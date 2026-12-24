//! Android Auto projection on an Android phone (#437), through `sim_android::dhu`:
//!
//! - `car_start {device, input?, resolution?, dpi?, headless?}`: runs Google's Desktop Head Unit
//!   against the phone (a console redirect to the head unit server in its Android Auto app) and
//!   supervises it; `car_stop` ends it and removes the redirect.
//! - `display: "car"` (or `"carplay"`, the name CarPlay's display has on iOS) on `screen`,
//!   `screenshot`, `tap` and `swipe`: the head unit's screen, in its pixels. The DHU's console has
//!   no hold or duration, so `hold_ms`, `duration_ms` and `settle` are ignored there.
//! - `vehicle` on a device with a head unit: `speed`, `gear`, `night` and `parking-brake` as the
//!   DHU's console commands (the same names Automotive's vehicle HAL takes).

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::dhu::{self, Command, Config, InputMode, Options, Resolution};
use sim_android::{Android, Device};
use sim_core::car_handshake::{self, Handshake};

use crate::android_fault::Shell;
use crate::params::{opt_bool, shaped_png_result, shot_path_ready, shot_shape, str_param};

/// The methods this module answers.
pub(crate) const METHODS: &[&str] = &["car_start", "car_stop"];

/// `car_start`'s options, read before any device is touched.
pub(crate) fn start_options(p: &Value) -> Result<Options, String> {
    let mut config = Config::default();
    if let Some(v) = str_param(p, "input") {
        config.input = InputMode::parse(v)?;
    } else if !matches!(p.get("input"), None | Some(Value::Null)) {
        return Err(format!("`input` must be one of {}", InputMode::NAMES));
    }
    if let Some(v) = str_param(p, "resolution") {
        config.resolution = Resolution::parse(v)?;
    } else if !matches!(p.get("resolution"), None | Some(Value::Null)) {
        return Err(format!("`resolution` must be one of {}", Resolution::NAMES));
    }
    match p.get("dpi") {
        None | Some(Value::Null) => {}
        Some(v) => config.dpi = v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or("`dpi` must be a whole number")?,
    }
    config.validate()?;
    Ok(Options { config, headless: opt_bool(p, "headless")?.unwrap_or(false), ..Options::default() })
}

/// How `car_start` waits for the handshake (#3353).
pub(crate) struct Waits {
    /// How long a started DHU gets to report `Connected`.
    pub handshake: Duration,
    /// The gap between two looks at the log and the phone.
    pub poll: Duration,
    /// How long a restarted head unit server gets to listen again.
    pub server: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        Waits { handshake: Duration::from_secs(15), poll: Duration::from_millis(500), server: Duration::from_secs(10) }
    }
}

/// Time, so a wait is tested with an explicit clock.
pub(crate) trait Clock {
    /// Time since the clock began.
    fn now(&self) -> Duration;
    fn sleep(&self, d: Duration);
}

struct Wall(Instant);

impl Clock for Wall {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }

    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// The head unit as `car_start` drives it: the same start `car_start` always made, its stop and
/// the DHU's log.
pub(crate) trait HeadUnit {
    fn start(&self) -> Result<dhu::Projection, String>;
    fn stop(&self) -> Result<(), String>;
    fn log(&self) -> String;
}

struct OnDevice<'a> {
    android: &'a Android,
    d: &'a Device,
    options: &'a Options,
}

impl HeadUnit for OnDevice<'_> {
    fn start(&self) -> Result<dhu::Projection, String> {
        self.d.car_start(self.android, self.options)
    }

    fn stop(&self) -> Result<(), String> {
        self.d.car_stop(self.android).map(|_| ())
    }

    fn log(&self) -> String {
        self.d.car_log_tail()
    }
}

/// A started head unit and how its handshake went.
pub(crate) struct Started {
    pub projection: dhu::Projection,
    /// `connected`, `pending` (no verdict within the wait) or `unchecked` (the DHU's log was empty).
    pub handshake: &'static str,
    pub restarted: bool,
    /// Each step taken, in order.
    pub steps: Vec<String>,
}

/// The phone's listening and connected sockets, as `ss` prints them (empty when it can't).
fn sockets(sh: &impl Shell) -> String {
    ["-ltn", "-tn"]
        .iter()
        .filter_map(|flags| sh.run(&["ss".to_owned(), (*flags).to_owned()]).ok())
        .map(|(out, _)| out)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Looks until the handshake has a verdict or `w.handshake` passes. `None` when the log is empty:
/// there is nothing to read a handshake from.
fn await_handshake(head: &impl HeadUnit, sh: &impl Shell, clock: &impl Clock, w: &Waits) -> Option<Handshake> {
    let began = clock.now();
    loop {
        let log = head.log();
        if log.trim().is_empty() {
            return None;
        }
        let verdict = car_handshake::classify(&log, &sockets(sh));
        if verdict != Handshake::Pending || clock.now().saturating_sub(began) >= w.handshake {
            return Some(verdict);
        }
        clock.sleep(w.poll);
    }
}

/// The last few lines of the DHU's log, for an error.
fn excerpt(log: &str) -> String {
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() { "it printed nothing".to_owned() } else { lines[lines.len().saturating_sub(5)..].join(" | ") }
}

/// Stops Android Auto and starts its head unit server service again (as root where the phone has
/// it), then waits for the server to listen. Each step is pushed to `steps`.
fn restart_server(sh: &impl Shell, clock: &impl Clock, w: &Waits, steps: &mut Vec<String>) {
    let argv = |words: &[&str]| words.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let stop = argv(&["am", "force-stop", dhu::ANDROID_AUTO]);
    steps.push(match sh.run(&stop) {
        Ok(_) => "stopped Android Auto on the phone (am force-stop)".to_owned(),
        Err(e) => format!("couldn't stop Android Auto: {e}"),
    });
    let mut start = sh.root_prefix().unwrap_or_default();
    start.extend(argv(&[
        "am",
        "startservice",
        "-W",
        &format!("{}/{}.companion.DeveloperHeadUnitNetworkService", dhu::ANDROID_AUTO, dhu::ANDROID_AUTO),
    ]));
    steps.push(match sh.run(&start) {
        Ok((out, _)) => format!("started the head unit server service: {}", out.trim()),
        Err(e) => format!("couldn't start the head unit server service: {e}"),
    });
    let began = clock.now();
    loop {
        let listening = sh.run(&argv(&["cat", "/proc/net/tcp", "/proc/net/tcp6"])).is_ok_and(|(out, _)| dhu::server_listening(&out));
        if listening {
            steps.push("the head unit server listens again".to_owned());
            return;
        }
        if clock.now().saturating_sub(began) >= w.server {
            steps.push(format!("the head unit server didn't listen again within {:?}", w.server));
            return;
        }
        clock.sleep(w.poll);
    }
}

/// `car_start` with a wait for the handshake. A stall restarts the head unit server and connects
/// again, once; a second stall is an error naming both attempts.
pub(crate) fn start_checked(head: &impl HeadUnit, sh: &impl Shell, clock: &impl Clock, w: &Waits) -> Result<Started, String> {
    let mut steps = vec!["started the DHU".to_owned()];
    let projection = head.start()?;
    let first = await_handshake(head, sh, clock, w);
    let done = |projection, verdict: Option<Handshake>, restarted, steps| Started {
        projection,
        handshake: match verdict {
            Some(Handshake::Connected) => "connected",
            Some(_) => "pending",
            None => "unchecked",
        },
        restarted,
        steps,
    };
    match first {
        Some(Handshake::Stalled) => {}
        Some(Handshake::Dropped) => {
            let log = head.log();
            let _ = head.stop();
            return Err(format!("the connection to the phone dropped right after it was made: {}", excerpt(&log)));
        }
        other => {
            steps.push(format!("handshake: {}", other.map_or("unchecked", Handshake::as_str)));
            return Ok(done(projection, other, false, steps));
        }
    }
    steps
        .push("attempt 1: the handshake stalled (connected, no protocol version, a connection waiting in the server's backlog)".to_owned());
    head.stop()?;
    steps.push("stopped the DHU".to_owned());
    restart_server(sh, clock, w, &mut steps);
    let projection = head.start().map_err(|e| {
        format!("the handshake stalled; after restarting the head unit server, starting again failed: {e} ({})", steps.join("; "))
    })?;
    steps.push("started the DHU again".to_owned());
    match await_handshake(head, sh, clock, w) {
        Some(Handshake::Stalled) => {
            let log = head.log();
            let _ = head.stop();
            Err(format!(
                "the handshake with the phone stalled twice: attempt 1 stalled; then {}; attempt 2 stalled too. The DHU's log ends: {}",
                steps[2..].join("; "),
                excerpt(&log)
            ))
        }
        Some(Handshake::Dropped) => {
            let log = head.log();
            let _ = head.stop();
            Err(format!(
                "the handshake with the phone stalled, and after the restart the connection dropped: attempt 1 stalled; then {}; attempt 2 dropped. The DHU's log ends: {}",
                steps[2..].join("; "),
                excerpt(&log)
            ))
        }
        verdict => {
            steps.push(format!("attempt 2: handshake {}", verdict.map_or("unchecked", Handshake::as_str)));
            Ok(done(projection, verdict, true, steps))
        }
    }
}

fn projection_json(p: &dhu::Projection) -> Value {
    let mut out = json!({
        "pid": p.pid,
        "serial": p.serial,
        "forward_port": p.forward_port,
        "forward": if p.redirect { "console_redir" } else { "adb_forward" },
        "resolution": p.config.resolution.as_str(),
        "dpi": p.config.dpi,
        "input": p.config.input.as_str(),
        "headless": p.headless,
    });
    // Said when the console refused `redir` and an adb forward stands in for it (#2336).
    if let Some(reason) = &p.fallback {
        out["redir_fallback"] = json!(reason);
    }
    out
}

#[cfg(test)]
thread_local! {
    /// A test's DHU startup window, in place of the production one (`call` runs on the test thread).
    static TEST_STARTUP: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// Answers one of [`METHODS`] for the running device `d`.
pub(crate) fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    if method == "car_start" {
        let mut options = start_options(p)?;
        if let Some(x) = &android.xserver {
            options.xserver = x.clone();
        }
        #[cfg(test)]
        if let Some(startup) = TEST_STARTUP.with(std::cell::Cell::get) {
            options.startup = startup;
        }
        let adb = d.adb(android)?;
        let head = OnDevice { android, d, options: &options };
        let started = start_checked(&head, &adb, &Wall(Instant::now()), &Waits::default())?;
        let mut out = projection_json(&started.projection);
        out["handshake"] = json!(started.handshake);
        out["server_restarted"] = json!(started.restarted);
        out["steps"] = json!(started.steps);
        return Ok(out);
    }
    d.car_stop(android).map(|s| json!({"pid": s.pid, "was_running": s.was_running, "forward_removed": s.forward_removed}))
}

/// A pixel coordinate `key` for the car display.
fn pixel(p: &Value, key: &str) -> Result<u32, String> {
    let v = crate::params::need_f64(p, key)?;
    if !v.is_finite() || v < 0.0 || v > f64::from(u32::MAX) {
        return Err(format!("`{key}` must be a pixel on the car display, not {v}"));
    }
    Ok(v.round() as u32)
}

/// `screen`, `screenshot`, `tap` and `swipe` with `display=car`.
pub(crate) fn display(d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    let projection = || d.head_unit()?.ok_or_else(dhu::no_head_unit);
    let null = |r: Result<(), String>| r.map(|()| Value::Null);
    match method {
        "screen" => {
            let (width, height) = projection()?.config.resolution.size();
            Ok(json!({"width": width, "height": height}))
        }
        "screenshot" => {
            projection()?;
            match str_param(p, "path") {
                Some(path) if shot_shape(p)?.is_default() => shot_path_ready(path).and_then(|()| {
                    d.car_screenshot_to(std::path::Path::new(path)).map(|(w, h)| json!({"path": path, "width": w, "height": h}))
                }),
                _ => d.car_screenshot().and_then(|(w, h, png)| shaped_png_result(w, h, png, p)),
            }
        }
        "tap" => null(d.car_command(&Command::Tap { x: pixel(p, "x")?, y: pixel(p, "y")? })),
        "swipe" => {
            if crate::params::opt_bool(p, "return")? == Some(true) {
                return Err("the head unit's screen takes a swipe one way: `return` works on the device's own screen".into());
            }
            null(d.car_command(&Command::Swipe { from: (pixel(p, "x1")?, pixel(p, "y1")?), to: (pixel(p, "x2")?, pixel(p, "y2")?) }))
        }
        other => Err(format!(
            "display=car is the Android Auto head unit's screen: it works with screen, screenshot, tap and swipe, not `{other}`"
        )),
    }
}

/// `vehicle` on a device whose head unit runs: `Some(result)`, else `None` (the vehicle HAL's).
pub(crate) fn vehicle(d: &Device, p: &Value) -> Option<Result<Value, String>> {
    d.head_unit().ok().flatten()?;
    Some(vehicle_on_head_unit(d, p))
}

fn vehicle_on_head_unit(d: &Device, p: &Value) -> Result<Value, String> {
    let property = str_param(p, "property").ok_or_else(|| {
        format!("this device has a head unit: give the `property` to set ({}) and its `value`", dhu::VEHICLE_PROPERTIES.join(", "))
    })?;
    let value = crate::params::vehicle_value(p)?.ok_or("the DHU's console sets a property but can't read one: give the `value` to set")?;
    d.car_command(&dhu::vehicle(property, &value)?).map(|()| Value::Null)
}

#[cfg(all(test, unix))]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn start_options_default_and_validate() {
        let o = start_options(&json!({"device": "phone"})).expect("defaults");
        assert_eq!((o.config.resolution, o.config.dpi, o.config.input, o.headless), (Resolution::R1280x720, 160, InputMode::Touch, false));
        let o = start_options(&json!({"input": "rotary", "resolution": "1920x1080", "dpi": 240, "headless": true})).expect("given");
        assert_eq!((o.config.resolution, o.config.dpi, o.config.input, o.headless), (Resolution::R1920x1080, 240, InputMode::Rotary, true));
        assert!(start_options(&json!({"input": "voice"})).expect_err("input").contains("touch, rotary or hybrid"));
        assert!(start_options(&json!({"input": 3})).expect_err("input").contains("`input` must be one of"));
        assert!(start_options(&json!({"resolution": "640x480"})).expect_err("res").contains("800x480"));
        assert!(start_options(&json!({"dpi": 9})).expect_err("dpi").contains("out of range"));
        assert!(start_options(&json!({"dpi": "big"})).is_err());
        assert!(start_options(&json!({"headless": "yes"})).is_err());
    }
}

/// The handshake wait and the one recovery, on a fake head unit, a fake phone shell and a clock the
/// test moves.
#[cfg(test)]
mod car_start_handshake {
    use std::cell::{Cell, RefCell};

    use sim_android::dhu::Projection;

    use super::*;

    const STALLED_SS: &str = "LISTEN 1 0 *:5277 *:*\ntcp6 1 0 ::ffff:10.0.2.15:5277 ::ffff:10.0.2.2:53189 ESTABLISHED\n";
    const HEALTHY_SS: &str = "LISTEN 0 0 *:5277 *:*\n";
    const LISTENING: &str = "  0: 00000000:149D 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1\n";

    struct Fake {
        /// The log each start prints, in order; the last repeats.
        logs: Vec<&'static str>,
        starts: Cell<usize>,
        stops: Cell<usize>,
        /// Whether `ss` shows a backlog while the first DHU runs.
        stalled_ss: bool,
        /// What the phone is asked, in order.
        asked: RefCell<Vec<String>>,
        /// Whether the server listens once Android Auto was force-stopped and the service started.
        server_returns: bool,
        restarted: Cell<bool>,
        clock: Cell<Duration>,
        fail_second_start: bool,
        /// The backlog stays after the restart.
        sticky: bool,
    }

    impl Fake {
        fn new(logs: Vec<&'static str>, stalled_ss: bool) -> Fake {
            Fake {
                logs,
                starts: Cell::new(0),
                stops: Cell::new(0),
                stalled_ss,
                asked: RefCell::new(Vec::new()),
                server_returns: true,
                restarted: Cell::new(false),
                clock: Cell::new(Duration::ZERO),
                fail_second_start: false,
                sticky: false,
            }
        }
    }

    impl Clock for Fake {
        fn now(&self) -> Duration {
            self.clock.get()
        }

        fn sleep(&self, d: Duration) {
            self.clock.set(self.clock.get() + d);
        }
    }

    impl Shell for Fake {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            let line = argv.join(" ");
            self.asked.borrow_mut().push(line.clone());
            let out = if line.starts_with("ss -ltn") {
                if self.stalled_ss && (self.sticky || !self.restarted.get()) { STALLED_SS } else { HEALTHY_SS }.to_owned()
            } else if line.starts_with("am startservice") {
                self.restarted.set(self.server_returns);
                "Starting service\n".to_owned()
            } else if line.starts_with("cat /proc/net/tcp") {
                if self.restarted.get() { LISTENING.to_owned() } else { String::new() }
            } else {
                String::new()
            };
            Ok((out, Some(0)))
        }
    }

    impl HeadUnit for Fake {
        fn start(&self) -> Result<Projection, String> {
            let n = self.starts.get();
            if n == 1 && self.fail_second_start {
                return Err("no head unit server is running on phone".into());
            }
            self.starts.set(n + 1);
            Ok(Projection {
                pid: 1,
                serial: "emulator-5554".into(),
                forward_port: 40000,
                redirect: true,
                fallback: None,
                config: Config::default(),
                headless: false,
                started: None,
            })
        }

        fn stop(&self) -> Result<(), String> {
            self.stops.set(self.stops.get() + 1);
            Ok(())
        }

        fn log(&self) -> String {
            let n = self.starts.get().saturating_sub(1);
            self.logs[n.min(self.logs.len() - 1)].to_owned()
        }
    }

    const STALL: &str = "connected.\nSSL negotiation finished successfully\n";
    const GOOD: &str = "connected.\nPhone reported protocol version 1.7\n";

    fn quick() -> Waits {
        Waits { handshake: Duration::from_secs(4), poll: Duration::from_secs(1), server: Duration::from_secs(3) }
    }

    #[test]
    fn a_working_handshake_starts_once_and_restarts_nothing() {
        let f = Fake::new(vec![GOOD], false);
        let s = start_checked(&f, &f, &f, &quick()).expect("start");
        assert_eq!((s.handshake, s.restarted, f.starts.get(), f.stops.get()), ("connected", false, 1, 0));
        assert!(!f.asked.borrow().iter().any(|c| c.starts_with("am ")), "{:?}", f.asked.borrow());
    }

    #[test]
    fn a_stalled_first_attempt_restarts_the_server_and_connects() {
        let f = Fake::new(vec![STALL, GOOD], true);
        let s = start_checked(&f, &f, &f, &quick()).expect("recovers");
        assert_eq!((s.handshake, s.restarted, f.starts.get(), f.stops.get()), ("connected", true, 2, 1));
        let asked = f.asked.borrow();
        let force = asked.iter().position(|c| c.starts_with("am force-stop com.google.android.projection.gearhead")).expect("force-stop");
        let service = asked.iter().position(|c| c.starts_with("am startservice -W")).expect("service");
        assert!(force < service, "{asked:?}");
        assert!(s.steps.iter().any(|x| x.contains("attempt 1: the handshake stalled")), "{:?}", s.steps);
        assert!(s.steps.iter().any(|x| x.contains("listens again")), "{:?}", s.steps);
        assert_eq!(s.steps.last().map(String::as_str), Some("attempt 2: handshake connected"));
    }

    #[test]
    fn a_second_stall_is_an_error_naming_both_attempts_and_stops_the_dhu() {
        let mut f = Fake::new(vec![STALL, STALL], true);
        f.sticky = true;
        let err = start_checked(&f, &f, &f, &quick()).err().expect("stalled twice");
        assert!(err.contains("stalled twice") && err.contains("attempt 1 stalled") && err.contains("attempt 2 stalled too"), "{err}");
        assert!(err.contains("force-stop") && err.contains("listens again"), "{err}");
        assert!(err.contains("SSL negotiation finished successfully"), "{err}");
        assert_eq!((f.starts.get(), f.stops.get()), (2, 2), "one restart only, and the DHU is left stopped");
    }

    #[test]
    fn a_drop_on_the_second_attempt_is_an_error_naming_both() {
        let f = Fake::new(vec![STALL, "connected.\nCAR.SERVICE: Critical error 3 detail: 52 msg: io error\n"], true);
        let err = start_checked(&f, &f, &f, &quick()).err().expect("dropped");
        assert!(err.contains("attempt 1 stalled") && err.contains("attempt 2 dropped") && err.contains("detail: 52"), "{err}");
        assert_eq!((f.starts.get(), f.stops.get()), (2, 2));
    }

    #[test]
    fn a_server_that_does_not_come_back_waits_its_bound_and_reports_it() {
        let mut f = Fake::new(vec![STALL, GOOD], true);
        f.server_returns = false;
        f.fail_second_start = true;
        let err = start_checked(&f, &f, &f, &quick()).err().expect("no server");
        assert!(err.contains("no head unit server is running on phone") && err.contains("didn't listen again within 3s"), "{err}");
        assert_eq!(f.starts.get(), 1);
    }

    #[test]
    fn the_wait_is_bounded_by_the_clock() {
        let f = Fake::new(vec!["connected.\n"], false);
        let s = start_checked(&f, &f, &f, &quick()).expect("pending is not an error");
        assert_eq!((s.handshake, s.restarted), ("pending", false));
        // 4 s of waiting, looked at every second.
        assert_eq!(f.clock.get(), Duration::from_secs(4));
        assert_eq!(f.starts.get(), 1);
    }

    #[test]
    fn a_verdict_that_arrives_ends_the_wait_early() {
        struct Late(Fake);
        impl HeadUnit for Late {
            fn start(&self) -> Result<Projection, String> {
                self.0.start()
            }
            fn stop(&self) -> Result<(), String> {
                self.0.stop()
            }
            fn log(&self) -> String {
                if self.0.clock.get() >= Duration::from_secs(2) { GOOD.to_owned() } else { "connected.\n".to_owned() }
            }
        }
        let l = Late(Fake::new(vec![], false));
        let s = start_checked(&l, &l.0, &l.0, &quick()).expect("connects");
        assert_eq!((s.handshake, l.0.clock.get()), ("connected", Duration::from_secs(2)));
    }

    #[test]
    fn an_empty_log_is_unchecked_and_a_drop_is_an_error() {
        let f = Fake::new(vec![""], false);
        let s = start_checked(&f, &f, &f, &quick()).expect("start");
        assert_eq!((s.handshake, f.clock.get()), ("unchecked", Duration::ZERO));

        let f = Fake::new(vec!["CAR.SERVICE: Critical error 3 detail: 52 msg: io error\n"], false);
        let err = start_checked(&f, &f, &f, &quick()).err().expect("dropped");
        assert!(err.contains("dropped") && err.contains("detail: 52"), "{err}");
        assert_eq!(f.stops.get(), 1);
    }
}

/// The whole path with a fake adb and a fake DHU (a shell script): `car_start`, the car display
/// on `screen`, `screenshot`, `tap` and `swipe`, `vehicle`, `car_stop`.
#[cfg(all(test, unix))]
mod path {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use sim_android::testing::{FakeAdb, FakeEmulator, fake_adb, fake_emulator, write_script};

    use crate::methods::{Session, call};

    const FAKE_DHU: &str = r#"d="$(dirname "$0")"
echo "$*" > "$d/dhu.argv"
while read -r line; do
  echo "$line" >> "$d/dhu.lines"
  case "$line" in
    "screenshot "*) cp "$d/shot.png" "${line#screenshot }";;
  esac
done
"#;

    struct Fixture {
        s: Session,
        root: sim_core::scratch::Scratch,
        adb: FakeAdb,
        _emulator: FakeEmulator,
    }

    /// A running AVD `phone` with the fake adb; the DHU is installed only with `dhu`.
    fn fixture(tag: &str, dhu: bool) -> Fixture {
        let root = sim_core::scratch::Scratch::short(&format!("sa-car-{tag}"));
        let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create("phone", "system-images;android-36;google_apis;x86_64", None).expect("create");
        let adb = fake_adb(&android);
        let emulator = fake_emulator(&android, "phone");
        if dhu {
            let auto = root.join("sdk/extras/google/auto");
            std::fs::create_dir_all(&auto).expect("auto dir");
            let png = sim_core::frame::encode_png(&sim_core::frame::Frame { width: 1280, height: 720, rgba: vec![5; 1280 * 720 * 4] })
                .expect("png");
            std::fs::write(auto.join("shot.png"), png).expect("png");
            write_script(&auto.join("desktop-head-unit"), FAKE_DHU);
            // A headless start on Linux runs the DHU on a private X server: a fake that reports a display.
            let xvfb = auto.join("Xvfb");
            write_script(&xvfb, "echo 321\nexec 1>/dev/null\nwhile :; do sleep 1; done\n");
            android.xserver = Some(sim_android::dhu::Xserver::Program(xvfb));
        }
        Fixture { s: Session::with_android(android), root, adb, _emulator: emulator }
    }

    fn run(f: &mut Fixture, method: &str, mut p: Value) -> Result<Value, String> {
        p["device"] = json!("phone");
        p["platform"] = json!("android");
        call(&mut f.s, method, &p)
    }

    fn lines(path: &Path, n: usize) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            let all: Vec<String> = text.lines().map(str::to_owned).collect();
            if all.len() >= n || Instant::now() > deadline {
                return all;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn the_methods_are_android_only_and_listed() {
        let help = call(&mut Session::default(), "help", &Value::Null).expect("help");
        for method in ["car_start", "car_stop"] {
            let row = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == method)).expect(method);
            assert_eq!(row["platforms"], json!(["android"]), "{method}");
        }
    }

    #[test]
    fn car_start_says_what_is_missing() {
        let mut f = fixture("missing", false);
        let err = run(&mut f, "car_start", json!({})).expect_err("no DHU");
        assert!(err.contains("Desktop Head Unit isn't installed") && err.contains("emu -provision-dhu"), "{err}");
        std::fs::remove_dir_all(&f.root).ok();

        let mut f = fixture("missing2", true);
        let err = run(&mut f, "car_start", json!({})).expect_err("no Android Auto");
        assert!(err.contains("Android Auto isn't installed on phone") && err.contains("com.google.android.projection.gearhead"), "{err}");
        f.adb.android_auto(Some("5.2.1"));
        let err = run(&mut f, "car_start", json!({})).expect_err("too old");
        assert!(err.contains("Android Auto 5.2.1 on phone is too old") && err.contains("6.0 or newer"), "{err}");
        f.adb.android_auto(Some("14.2.640004-rc"));
        let err = run(&mut f, "car_start", json!({})).expect_err("no server");
        assert!(
            err.contains("no head unit server is running on phone") && err.contains("5277") && err.contains("Start head unit server"),
            "{err}"
        );
        assert!(
            !f.adb.calls().iter().any(|c| c.starts_with("forward")),
            "nothing is forwarded before the checks pass: {:?}",
            f.adb.calls()
        );
        assert_eq!(run(&mut f, "car_stop", json!({})).expect_err("none"), "no head unit is running for this device (nothing to stop)");
        let err = run(&mut f, "screenshot", json!({"display": "car"})).expect_err("none");
        assert_eq!(err, "no head unit is running for this device: start one with `car_start`");
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn a_whole_session_with_a_fake_dhu() {
        crate::android_car::TEST_STARTUP.with(|t| t.set(Some(Duration::from_millis(50))));
        let mut f = fixture("whole", true);
        f.adb.android_auto(Some("14.2.640004-rc"));
        f.adb.head_unit_server(true);
        let started =
            run(&mut f, "car_start", json!({"input": "hybrid", "resolution": "800x480", "dpi": 200, "headless": true})).expect("start");
        let port = started["forward_port"].as_u64().expect("port");
        assert_eq!(
            (started["resolution"].as_str(), started["dpi"].as_u64(), started["input"].as_str(), started["headless"].as_bool()),
            (Some("800x480"), Some(200), Some("hybrid"), Some(true))
        );
        assert!(started["pid"].as_u64().is_some() && started["serial"].as_str().is_some_and(|s| s.starts_with("emulator-")), "{started}");
        // The phone's own console holds the redirect (#2336); adb's forward table is untouched.
        assert_eq!(started["forward"], "console_redir");
        assert!(started.get("redir_fallback").is_none(), "{started}");
        assert!(f._emulator.console.lock().expect("console").contains(&format!("redir add tcp:{port}:5277")));
        assert!(!f.adb.calls().iter().any(|c| c.starts_with("forward")), "{:?}", f.adb.calls());
        let auto = f.root.join("sdk/extras/google/auto");
        assert!(lines(&auto.join("dhu.argv"), 1)[0].starts_with(&format!("--adb={port} -i hybrid -c ")));
        assert!(run(&mut f, "car_start", json!({})).expect_err("twice").contains("already running"));

        // The car display is its own screen: its size, its PNG, its taps.
        assert_eq!(run(&mut f, "screen", json!({"display": "car"})), Ok(json!({"width": 800, "height": 480})));
        let shot = run(&mut f, "screenshot", json!({"display": "car"})).expect("screenshot");
        assert_eq!((shot["width"].as_u64(), shot["height"].as_u64()), (Some(1280), Some(720)));
        assert!(shot["png"].is_string(), "{shot}");
        let path = f.root.join("car.png");
        let shot = run(&mut f, "screenshot", json!({"display": "carplay", "path": path})).expect("to path");
        assert_eq!(shot["path"], json!(path));
        assert!(path.is_file());
        assert_eq!(run(&mut f, "tap", json!({"x": 400, "y": 240.4, "display": "car"})), Ok(Value::Null));
        assert_eq!(run(&mut f, "swipe", json!({"x1": 10, "y1": 20, "x2": 700, "y2": 20, "display": "car"})), Ok(Value::Null));
        let err = run(&mut f, "tap", json!({"x": 900, "y": 1, "display": "car"})).expect_err("off screen");
        assert!(err.contains("off the 800x480 car display"), "{err}");
        let err = run(&mut f, "tap", json!({"x": -1, "y": 1, "display": "car"})).expect_err("negative");
        assert!(err.contains("must be a pixel"), "{err}");
        let err = run(&mut f, "button", json!({"button": "home", "display": "car"})).expect_err("not a car method");
        assert!(err.contains("works with screen, screenshot, tap and swipe, not `button`"), "{err}");

        // `vehicle` goes to the DHU while it runs.
        for (property, value) in [("speed", json!(12.5)), ("gear", json!("drive")), ("night", json!(true)), ("parking-brake", json!(false))]
        {
            assert_eq!(run(&mut f, "vehicle", json!({"property": property, "value": value})), Ok(Value::Null), "{property}");
        }
        let err = run(&mut f, "vehicle", json!({"property": "fuel", "value": 1})).expect_err("unmapped");
        assert!(err.contains("speed, gear, night, parking-brake"), "{err}");
        assert!(run(&mut f, "vehicle", json!({})).expect_err("no property").contains("give the `property` to set"));
        assert!(run(&mut f, "vehicle", json!({"property": "speed"})).expect_err("no value").contains("can't read one"));

        let sent = lines(&auto.join("dhu.lines"), 8);
        assert!(sent[0].starts_with("screenshot ") && sent[1].starts_with("screenshot "), "{sent:?}");
        assert_eq!(sent[2..], ["tap 400 240", "swipe 10 20 700 20", "speed 12.5", "gear drive", "night", "parking_brake off"], "{sent:?}");

        let stopped = run(&mut f, "car_stop", json!({})).expect("stop");
        assert_eq!((stopped["was_running"].as_bool(), stopped["forward_removed"].as_bool()), (Some(true), Some(true)));
        assert!(f._emulator.console.lock().expect("console").contains(&format!("redir del tcp:{port}")));
        assert!(!f.adb.calls().iter().any(|c| c.starts_with("forward")), "{:?}", f.adb.calls());
        assert!(run(&mut f, "tap", json!({"x": 1, "y": 1, "display": "car"})).expect_err("stopped").contains("no head unit is running"));
        // Without a head unit, `vehicle` is the HAL's again (and a phone has none).
        assert!(run(&mut f, "vehicle", json!({"property": "speed", "value": 1})).expect_err("HAL").contains("vehicle HAL"));
        std::fs::remove_dir_all(&f.root).ok();
    }
}
