use super::*;
use sim_a11y::{Bounds, Role};

fn node(role: Role, label: &str, id: Option<&str>, at: Option<(i32, i32)>) -> A11yNode {
    let mut n = A11yNode::new(role);
    if !label.is_empty() {
        n.label = Some(label.into());
    }
    n.identifier = id.map(Into::into);
    n.bounds = at.map(|(x, y)| Bounds::from_corners(x - 50, y - 20, x + 50, y + 20));
    n
}

fn screen(children: Vec<A11yNode>) -> A11yNode {
    let mut root = node(Role::Group, "", None, Some((540, 1200)));
    root.children = children;
    root
}

fn credential() -> A11yNode {
    screen(vec![
        node(Role::Text, "Re-enter your PIN", None, None),
        node(Role::TextField, "", Some("com.android.settings:id/password_entry"), Some((540, 900))),
    ])
}

fn intro() -> A11yNode {
    screen(vec![
        node(Role::Text, "Set up Fingerprint Unlock", None, None),
        node(Role::Button, "No thanks", None, Some((200, 2200))),
        node(Role::Button, "More", None, Some((880, 2200))),
    ])
}

fn consent() -> A11yNode {
    screen(vec![node(Role::Button, "Do it later", None, Some((200, 2200))), node(Role::Button, "I agree", None, Some((880, 2200)))])
}

fn find_sensor() -> A11yNode {
    screen(vec![node(Role::Text, "Touch the sensor", None, None), node(Role::Button, "Do it later", None, Some((200, 2200)))])
}

fn enrolling() -> A11yNode {
    screen(vec![node(Role::Image, "", Some("com.android.settings:id/fingerprint_progress_bar"), Some((540, 1200)))])
}

#[test]
fn screens_are_told_apart_by_id_first_then_text() {
    assert_eq!(classify(&credential()), Screen::Credential);
    assert_eq!(classify(&find_sensor()), Screen::TouchSensor);
    assert_eq!(classify(&enrolling()), Screen::TouchSensor);
    assert_eq!(classify(&intro()), Screen::Advance { label: "More", x: 880, y: 2200 });
    // "I agree" wins over a later label on the same screen.
    let both = screen(vec![node(Role::Button, "More", None, Some((880, 2200))), node(Role::Button, "I AGREE", None, Some((880, 2000)))]);
    assert_eq!(classify(&both), Screen::Advance { label: "I agree", x: 880, y: 2000 });
    // A label with no box can't be tapped.
    assert_eq!(classify(&screen(vec![node(Role::Button, "Next", None, None)])), Screen::Unknown { summary: "Next".into() });
    assert_eq!(classify(&screen(vec![])), Screen::Unknown { summary: "no readable text".into() });
    // Another language is named, not guessed at.
    let german = screen(vec![node(Role::Text, "Fingerabdruck einrichten", None, None), node(Role::Button, "Weiter", None, Some((1, 1)))]);
    assert_eq!(classify(&german), Screen::Unknown { summary: "Fingerabdruck einrichten | Weiter".into() });
    // An id that only ends like the field's isn't it.
    assert_ne!(classify(&screen(vec![node(Role::TextField, "", Some("x:id/old_password_entry"), Some((1, 1)))])), Screen::Credential);
}

#[test]
fn the_enrolled_count_is_read_from_the_json_line_for_user_0() {
    let dump = "Fingerprint Manager dump\n\
                {\"service\":\"Fingerprint Manager\",\"prints\":[{\"id\":0,\"count\":2,\"accept\":5,\"reject\":1},{\"id\":10,\"count\":7}]}\n\
                {\"prints\":[{\"id\":0,\"count\":1}]}\n\
                {not json \"prints\"\n";
    assert_eq!(enrolled_count(dump, USER), Some(2));
    assert_eq!(enrolled_count(dump, 10), Some(7));
    assert_eq!(enrolled_count("{\"prints\":[]}", USER), None);
    assert_eq!(enrolled_count("Can't find service: fingerprint", USER), None);
}

#[test]
fn a_stale_task_is_noticed() {
    assert!(stale_task("Warning: Activity not started, its current task has been brought to the front\nStatus: ok"));
    assert!(!stale_task("Starting: Intent { act=android.settings.FINGERPRINT_ENROLL }\nStatus: ok\nLaunchState: COLD"));
}

#[test]
fn parameters_are_refused_before_anything_runs_and_never_echoed() {
    assert!(Plan::new(None, None, None).expect_err("no pin").contains("`pin`"));
    for (pin, finger, t) in
        [(Some("48a1"), None, None), (Some("48"), None, None), (Some("4821"), Some(0), None), (Some("4821"), None, Some(0))]
    {
        let err = Plan::new(pin, finger, t.map(Duration::from_secs)).expect_err("refused");
        assert!(!err.contains("4821") && !err.contains("48a1"), "{err}");
    }
    let p = Plan::new(Some("4821"), None, None).expect("plan");
    assert_eq!((p.finger, p.timeout), (1, DEFAULT_TIMEOUT));
    assert!(!format!("{p:?}").contains("4821"));
}

/// Settings' flow on a fake device: the PIN screen (until the right PIN), the intro, the consent,
/// find the sensor, then `needed` touches of the enrolled finger before the count goes up.
struct Fake {
    pin: &'static str,
    page: usize,
    pages: Vec<A11yNode>,
    needed: u32,
    count: u64,
    clock: Duration,
    /// What one screen read takes, and how many reads after the PIN still see the confirm screen.
    read: Duration,
    lag: u32,
    log: Vec<String>,
    stale: bool,
    no_sensor: bool,
    /// After this many touches the page is the last one (Settings refusing the finger).
    refuse_after: Option<usize>,
    locale: Option<String>,
    front: Option<String>,
}

impl Fake {
    fn new(pin: &'static str) -> Fake {
        Fake {
            pin,
            page: 0,
            pages: vec![credential(), intro(), consent(), find_sensor(), enrolling()],
            needed: 12,
            count: 0,
            clock: Duration::ZERO,
            read: Duration::from_secs(2),
            lag: 0,
            log: Vec::new(),
            stale: false,
            no_sensor: false,
            refuse_after: None,
            locale: None,
            front: None,
        }
    }
}

impl Enroll for Fake {
    fn start(&mut self) -> Result<String, String> {
        self.log.push("start".into());
        Ok(if self.stale {
            "Warning: Activity not started, its current task has been brought to the front".into()
        } else {
            "Status: ok".into()
        })
    }

    fn dump(&mut self) -> Result<String, String> {
        self.clock += Duration::from_millis(300);
        Ok(if self.no_sensor { String::new() } else { format!("{{\"prints\":[{{\"id\":0,\"count\":{}}}]}}", self.count) })
    }

    fn screen(&mut self) -> Result<A11yNode, String> {
        self.clock += self.read;
        if self.page == 1 && self.lag > 0 {
            self.lag -= 1;
            return Ok(self.pages[0].clone());
        }
        if self.refuse_after.is_some_and(|n| self.log.iter().filter(|l| l.starts_with("touch")).count() >= n) {
            self.page = self.pages.len() - 1;
        }
        Ok(self.pages[self.page.min(self.pages.len() - 1)].clone())
    }

    fn enter(&mut self, pin: &Pin) -> Result<(), String> {
        self.log.push("pin".into());
        if pin.digits() == self.pin {
            self.page = 1;
        }
        Ok(())
    }

    fn touch(&mut self, finger: u32) -> Result<(), String> {
        self.log.push(format!("touch {finger}"));
        if self.page == 3 {
            self.page = 4;
        }
        self.needed = self.needed.saturating_sub(1);
        if self.needed == 0 {
            self.count += 1;
        }
        Ok(())
    }

    fn tap(&mut self, x: i32, y: i32) -> Result<(), String> {
        self.log.push(format!("tap {x},{y}"));
        let p = &self.pages[self.page];
        if let Screen::Advance { label, .. } = classify(p) {
            // The intro's More shows the consent; the consent's I agree, the sensor.
            self.page += usize::from(matches!(label, "More" | "I agree"));
        }
        Ok(())
    }

    fn home(&mut self) -> Result<(), String> {
        self.log.push("home".into());
        Ok(())
    }

    fn pause(&mut self, d: Duration) {
        self.clock += d;
    }

    fn elapsed(&self) -> Duration {
        self.clock
    }

    fn locale(&mut self) -> Option<String> {
        self.locale.clone()
    }

    fn foreground(&mut self) -> Option<String> {
        self.front.clone()
    }
}

fn plan(pin: &str) -> Plan {
    Plan::new(Some(pin), Some(3), None).expect("plan")
}

#[test]
fn a_finger_is_enrolled_through_the_whole_flow_and_settings_left() {
    let mut f = Fake::new("4821");
    let out = run(&mut f, &plan("4821")).expect("enrolled");
    assert_eq!((out.before, out.after, out.touches, out.pin_entries), (0, 1, 12, 1));
    assert_eq!(out.taps, ["More", "I agree"]);
    assert_eq!(f.log.first().map(String::as_str), Some("start"));
    assert_eq!(f.log.last().map(String::as_str), Some("home"));
    assert!(f.log.iter().filter(|l| l.starts_with("touch")).all(|l| l == "touch 3"));
    let json = out.to_json();
    assert_eq!((json["enrolled"].as_bool(), json["finger_id"].as_u64(), json["enrolled_count"].as_u64()), (Some(true), Some(3), Some(1)));
    assert!(!json.to_string().contains("4821"));
}

#[test]
fn a_wrong_pin_is_entered_twice_at_most() {
    let mut f = Fake::new("4821");
    let err = run(&mut f, &plan("1111")).expect_err("wrong pin");
    assert!(err.contains("right PIN") && !err.contains("1111"), "{err}");
    assert_eq!(f.log.iter().filter(|l| *l == "pin").count(), 2);
    assert_eq!(f.log.last().map(String::as_str), Some("home"), "a failed enroll leaves Settings");
}

#[test]
fn no_sensor_and_a_stale_task_stop_before_any_input() {
    let mut f = Fake::new("4821");
    f.no_sensor = true;
    assert!(run(&mut f, &plan("4821")).expect_err("no sensor").contains("no fingerprint sensor"));
    assert!(f.log.is_empty());
    let mut f = Fake::new("4821");
    f.stale = true;
    assert!(run(&mut f, &plan("4821")).expect_err("stale").contains("force-stop"));
    assert_eq!(f.log, ["start"]);
}

#[test]
fn an_unknown_screen_stops_the_flow_and_is_named() {
    let mut f = Fake::new("4821");
    f.pages = vec![screen(vec![node(Role::Text, "Choose a screen lock", None, None)])];
    let err = run(&mut f, &plan("4821")).expect_err("unknown");
    assert!(err.contains("Choose a screen lock") && !err.contains("English"), "no locale read, no advice: {err}");
    assert_eq!(f.log, ["start", "home"], "nothing was tapped or typed, and Settings was left");
}

/// A read of 0.3 s sees more of a page change than a dump of 2 s: a confirm screen on its way out
/// gets no second PIN, and an unknown page is waited for as long as before.
#[test]
fn a_fast_reader_waits_as_long_for_a_slow_page() {
    let read = Duration::from_millis(300);
    let mut f = Fake { read, lag: 2, ..Fake::new("4821") };
    assert_eq!(run(&mut f, &plan("4821")).expect("enrolled").pin_entries, 1);
    let mut f = Fake { read, ..Fake::new("4821") };
    assert!(run(&mut f, &plan("1111")).expect_err("wrong pin").contains("right PIN"));
    assert_eq!(f.log.iter().filter(|l| *l == "pin").count(), 2);
    let mut f = Fake { read, pages: vec![screen(vec![node(Role::Text, "Loading", None, None)])], ..Fake::new("4821") };
    run(&mut f, &plan("4821")).expect_err("unknown");
    assert!(f.clock >= UNKNOWN_FOR && f.clock < UNKNOWN_FOR * 2, "{:?}", f.clock);
}

#[test]
fn the_call_stops_at_its_limit() {
    let mut f = Fake::new("4821");
    f.needed = u32::MAX;
    let p = Plan::new(Some("4821"), None, Some(Duration::from_secs(30))).expect("plan");
    let err = run(&mut f, &p).expect_err("timed out");
    assert!(err.contains("ran out of its 30 s") && err.contains("still 0 enrolled"), "{err}");
    assert_eq!(f.log.last().map(String::as_str), Some("home"), "a timeout leaves Settings");
}

fn plan_any_finger(pin: &str) -> Plan {
    Plan::new(Some(pin), None, None).expect("plan")
}

/// #4426: a second enroll with no `finger_id` reads the count first and answers that the work is
/// done, opening nothing (it used to walk Settings to the launcher for 40 s).
#[test]
fn an_enrolled_device_answers_already_without_opening_settings() {
    let mut f = Fake::new("4821");
    f.count = 1;
    let out = run(&mut f, &plan_any_finger("4821")).expect("already");
    assert!(out.already && f.log.is_empty(), "nothing started, typed or touched: {:?}", f.log);
    let json = out.to_json();
    assert_eq!(
        (json["already"].as_bool(), json["enrolled"].as_bool(), json["enrolled_count"].as_u64()),
        (Some(true), Some(false), Some(1))
    );
    assert!(json["finger_id"].is_null(), "no finger was named: {json}");
    assert!(json["note"].as_str().expect("note").contains("finger_id"), "{json}");
    // The first enroll of a device still runs the flow and isn't `already`.
    let mut f = Fake::new("4821");
    let json = run(&mut f, &plan_any_finger("4821")).expect("enrolled").to_json();
    assert_eq!((json["enrolled"].as_bool(), json["finger_id"].as_u64()), (Some(true), Some(1)));
    assert!(json.get("already").is_none(), "{json}");
}

/// Another named finger is enrolled beside the first while the device takes more.
#[test]
fn a_named_finger_is_added_to_an_enrolled_device_until_it_is_full() {
    let mut f = Fake::new("4821");
    f.count = 1;
    let out = run(&mut f, &plan("4821")).expect("finger 3 added");
    assert_eq!((out.before, out.after, out.already), (1, 2, false));
    let mut f = Fake::new("4821");
    f.count = MAX_FINGERS;
    let err = run(&mut f, &plan("4821")).expect_err("full");
    assert!(err.contains("5 fingerprints are enrolled") && err.contains("unenroll"), "{err}");
    assert!(f.log.is_empty(), "Settings wasn't opened: {:?}", f.log);
}

fn cant_complete() -> A11yNode {
    screen(vec![
        node(Role::Text, "Can\u{2019}t complete fingerprint setup", Some("com.android.settings:id/alertTitle"), Some((360, 545))),
        node(Role::Text, "You can try again now or set up your fingerprint later.", Some("android:id/message"), None),
        node(Role::Button, "OK", Some("android:id/button2"), Some((390, 738))),
        node(Role::Button, "TRY AGAIN", Some("android:id/button1"), Some((550, 738))),
    ])
}

/// #4426: a named finger already enrolled is refused by Settings after its touches ("Can't complete
/// fingerprint setup", seen on an API 36 emulator); that is the work done, not a screen to tap OK on.
#[test]
fn settings_refusing_a_touched_finger_is_that_finger_already_enrolled() {
    assert_eq!(classify(&cant_complete()), Screen::Failed { title: "Can\u{2019}t complete fingerprint setup".into() });
    let mut over_touch = cant_complete();
    over_touch.children.push(node(Role::Text, "Lift, then touch again", None, None));
    assert!(matches!(classify(&over_touch), Screen::Failed { .. }), "the dialog over the enrolling page");
    let mut f = Fake::new("4821");
    f.count = 1;
    f.needed = u32::MAX;
    f.pages.push(cant_complete());
    f.refuse_after = Some(3);
    let out = run(&mut f, &plan("4821")).expect("already");
    assert!(out.already && out.touches == 3, "{out:?}");
    let json = out.to_json();
    assert_eq!((json["finger_id"].as_u64(), json["enrolled_count"].as_u64()), (Some(3), Some(1)));
    assert!(json["note"].as_str().expect("note").contains("already enrolled"), "{json}");
    assert_eq!(f.log.last().map(String::as_str), Some("home"));
    // Before any touch, the same dialog is a failure.
    let mut f = Fake::new("4821");
    f.pages = vec![cant_complete()];
    let err = run(&mut f, &plan("4821")).expect_err("gave up");
    assert!(err.contains("before the sensor was touched"), "{err}");
}

/// #4426 review: on a device with no fingerprint, Settings' failure dialog after touches is a real
/// failure (a timeout, a sensor error), never `already`.
#[test]
fn a_failure_after_touches_with_nothing_enrolled_is_an_error() {
    for finger in [plan("4821"), plan_any_finger("4821")] {
        let mut f = Fake::new("4821");
        f.needed = u32::MAX;
        f.pages.push(cant_complete());
        f.refuse_after = Some(3);
        let err = run(&mut f, &finger).expect_err("nothing enrolled");
        assert!(err.contains("Can\u{2019}t complete fingerprint setup") && err.contains("nothing is enrolled"), "{err}");
        assert_eq!(f.log.last().map(String::as_str), Some("home"), "Settings is left");
    }
}

/// #4426: the unknown-screen error names the app in front, and asks for English only on a device
/// whose language isn't English.
#[test]
fn an_unknown_screen_names_whats_in_front_and_asks_for_english_only_off_english() {
    let launcher = "com.google.android.apps.nexuslauncher/.NexusLauncherActivity";
    let why = unknown_screen("At a glance | Home", Some(launcher), Some("en-US"));
    assert!(why.contains("Settings closed") && why.contains(launcher) && why.contains("At a glance"), "{why}");
    assert!(!why.contains("English"), "{why}");
    let why = unknown_screen("Fingerabdruck", Some("com.android.settings/.SubSettings"), Some("de-DE"));
    assert!(why.contains("Settings screen it doesn't know") && why.contains("de-DE") && why.contains("English"), "{why}");
    assert!(!unknown_screen("x", None, None).contains("English"), "an unread locale asks for nothing");
    assert!(english("en-US") && english("en_GB") && english("EN") && !english("fr-FR") && !english("es-US"));
}

/// The walk asks the device for its locale and front app when it stops on an unknown screen.
#[test]
fn the_walk_reads_the_locale_and_front_app_where_it_stops() {
    let mut f = Fake::new("4821");
    f.pages = vec![screen(vec![node(Role::Text, "At a glance", None, None)])];
    (f.locale, f.front) = (Some("en-US".into()), Some("com.google.android.apps.nexuslauncher/.NexusLauncherActivity".into()));
    let err = run(&mut f, &plan("4821")).expect_err("unknown");
    assert!(err.contains("nexuslauncher") && err.contains("At a glance") && !err.contains("English"), "{err}");
}

/// #2114 review: a read through simee's UI server holds every window. Settings' own windows are
/// read when it has any, so the keyboard's "Next" key or a status bar text doesn't stand in for
/// Settings' button; without Settings on screen, every window but the keyboard's.
#[test]
fn settings_windows_are_read_before_the_keyboard_and_the_status_bar() {
    let window = |package: &str, kind: &str, children: Vec<A11yNode>| {
        let mut w = screen(children);
        w.native.insert("package".into(), serde_json::json!(package));
        w.native.insert("window_kind".into(), serde_json::json!(kind));
        w
    };
    let settings = window(SETTINGS_PACKAGE, "app", vec![node(Role::Button, "Continue", None, Some((880, 1100)))]);
    let keyboard = window("com.google.android.inputmethod.latin", "keyboard", vec![node(Role::Button, "Next", None, Some((660, 2300)))]);
    let status = window("com.android.systemui", "system", vec![node(Role::Text, "Touch & hold to edit", None, Some((300, 20)))]);
    let read = screen(vec![settings.clone(), keyboard.clone(), status.clone()]);
    assert_eq!(classify(&read), Screen::Advance { label: "Continue", x: 880, y: 1100 }, "not the keyboard's Next, not the bar's text");
    let elsewhere = window("com.example", "app", vec![node(Role::Text, "Hello", None, Some((300, 600)))]);
    assert_eq!(
        classify(&screen(vec![elsewhere, keyboard])),
        Screen::Unknown { summary: "Hello".into() },
        "the keyboard's key is no button"
    );
}
