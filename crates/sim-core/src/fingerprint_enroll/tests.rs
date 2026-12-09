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
    log: Vec<String>,
    stale: bool,
    no_sensor: bool,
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
            log: Vec::new(),
            stale: false,
            no_sensor: false,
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
        self.clock += Duration::from_secs(2);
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
    assert!(err.contains("Choose a screen lock") && err.contains("English"), "{err}");
    assert_eq!(f.log, ["start", "home"], "nothing was tapped or typed, and Settings was left");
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
