#![allow(clippy::unwrap_used)]

use super::*;

/// A form a reader walks: a name, a password and a switch, the last two reads apart from the move.
struct Form {
    reader: sr::Reader,
    /// Where the reader's focus is: an index into the three, or none.
    at: Option<usize>,
    /// Where it goes `lag` reads after a gesture.
    next: Option<(usize, u32)>,
    lag: u32,
    on: bool,
    /// How far the page is scrolled, and how far it goes.
    page: usize,
    pages: usize,
    /// Where the last double tap went, and how far the whole form is moved to the right.
    tapped: Option<(f64, f64)>,
    shift: i64,
    /// The gestures and actions, as sent.
    log: Vec<String>,
    unread: Option<&'static str>,
    /// Reads that work before one fails.
    reads: Option<u32>,
    refuses: Option<Acted>,
    /// A row put in above the form after each gesture, which moves every key: how many.
    above: Option<usize>,
    /// Whether the page scrolls when a tap moves the focus.
    scrolls: bool,
    /// The element a tap moves the focus to when it isn't the one under the finger.
    lands: Option<usize>,
    /// Whether that tap presses the app too: VoiceOver isn't there to take it.
    tap_presses: bool,
    /// Whether an action the app refuses runs all the same.
    late: bool,
    /// Whether a double tap's taps come too far apart.
    slow: bool,
    /// Whether the reads leave out the element with the focus, until that moves.
    left_out: bool,
    /// The third element's label; whether all three are switches; one more element; a banner over it all.
    third: &'static str,
    all_switches: bool,
    extra: bool,
    banner: bool,
    clock: Duration,
}

fn form(reader: sr::Reader, at: Option<usize>) -> Form {
    Form {
        reader,
        at,
        next: None,
        lag: 2,
        on: false,
        page: 0,
        pages: 2,
        tapped: None,
        shift: 0,
        log: Vec::new(),
        unread: None,
        reads: None,
        refuses: None,
        above: None,
        scrolls: false,
        lands: None,
        tap_presses: false,
        late: false,
        slow: false,
        left_out: false,
        third: "Wi-Fi",
        all_switches: false,
        extra: false,
        banner: false,
        clock: Duration::ZERO,
    }
}

impl Form {
    fn go(&mut self, to: usize) {
        self.next = Some((to, self.lag));
    }

    fn press(&mut self) {
        if self.at == Some(2) {
            self.on = !self.on;
        }
    }
}

impl Remote for Form {
    fn read(&mut self) -> Result<(ObserveFrame, Option<String>), String> {
        if let Some(n) = &mut self.reads {
            *n = n.checked_sub(1).ok_or("the reader went away")?;
        }
        if let Some((to, left)) = self.next {
            self.next = (left > 0).then(|| (to, left - 1));
            if left == 0 {
                self.at = Some(to);
                self.left_out = false;
            }
        }
        let node = |i: usize, role: &str, label: &str, more: Value| {
            let mut n = json!({"key": format!("k{}", i + self.above.unwrap_or(0)), "role": role, "label": label, "enabled": true, "actions": ["click", "accessibility_focus"],
                "bounds": {"x": self.shift, "y": 100 * i as i64 - 50 * self.page as i64, "width": 400, "height": 80},
                "native": {"flags": ["focusable"]}, "children": []});
            for (k, v) in more.as_object().unwrap() {
                n[k.as_str()] = v.clone();
            }
            if self.at == Some(i) && self.unread.is_none() && !self.left_out {
                n["native"]["flags"] = json!(["focusable", sr::FOCUS_FLAG]);
                match self.reader {
                    // As Android lists them: the node that has the focus can only clear it.
                    sr::Reader::TalkBack => n["actions"] = json!(["click", "clear_accessibility_focus"]),
                    sr::Reader::VoiceOver => n["native"][sr::ELEMENT] = json!(format!("e{i}")),
                }
            }
            n
        };
        let nodes = [
            node(0, "text_field", "Name", json!({"value": "Ada"})),
            node(1, "text_field", "Password", json!({"hint": "At least 8 letters"})),
            node(2, "switch", self.third, json!({"checked": self.on})),
        ];
        let mut nodes = nodes.to_vec();
        if self.all_switches {
            nodes.iter_mut().for_each(|n| n["role"] = json!("switch"));
        }
        if self.extra {
            nodes.push(json!({"key": "more", "role": "text", "label": "New", "bounds": {"x": 0, "y": 1900, "width": 10, "height": 10}, "children": []}));
        }
        let banner = json!({"id": 9, "kind": "alert", "bounds": {"x": 0, "y": 0, "width": 1000, "height": 2000}, "display": 0, "layer": 9,
            "active": false, "focused": false, "pip": false, "hash": "b", "root": {"key": "banner", "role": "group", "label": "Low battery",
                "bounds": {"x": 0, "y": 0, "width": 1000, "height": 700}, "children": []}});
        let mut v = json!({
            "wire": 1, "frame": "observe", "platform": if self.reader == sr::Reader::TalkBack { "android" } else { "ios" }, "epoch": "e", "seq": 1, "device_uptime_ms": 0, "source": "test",
            "read_ms": 0, "displays": [{"id": 0, "width": 1000, "height": 2000, "scale": 2.0, "rotation": 0}],
            "windows": [{"id": 1, "kind": "app", "bounds": {"x": 0, "y": 0, "width": 1000, "height": 2000}, "display": 0, "layer": 0,
                "active": true, "focused": true, "pip": false, "hash": "h", "root": {"key": "root", "role": "group", "children": nodes}}]
        });
        if self.banner {
            v["windows"].as_array_mut().unwrap().insert(0, banner);
        }
        let unread = self.unread.or(self.left_out.then_some(sr::LEFT_OUT));
        Ok((ObserveFrame::from_value(&v).map_err(|e| e.to_string())?, unread.map(str::to_owned)))
    }

    fn gesture(&mut self, gesture: Gesture, size: (f64, f64), at: (f64, f64)) -> Result<Option<String>, String> {
        assert_eq!(size, (1000.0, 2000.0));
        self.log.push(gesture.name());
        self.above = self.above.map(|n| n + 1);
        match gesture {
            Gesture::Swipe { fingers: 1, toward: Toward::Right } => self.go(self.at.map_or(0, |i| (i + 1).min(2))),
            Gesture::Swipe { fingers: 1, toward: Toward::Left } => self.go(self.at.map_or(0, |i| i.saturating_sub(1))),
            Gesture::Swipe { toward: Toward::Up, .. } => self.page = (self.page + 1).min(self.pages),
            Gesture::Swipe { .. } => self.page = self.page.saturating_sub(1),
            Gesture::DoubleTap | Gesture::DoubleTapHold { .. } => {
                self.tapped = Some(at);
                self.press();
            }
            Gesture::TopTap { .. } => self.go(0),
        }
        Ok(self.slow.then(|| "the two taps started 400 ms apart".into()))
    }

    fn tap(&mut self, (_, y): (f64, f64)) -> Result<(), String> {
        self.log.push("tap".into());
        self.page += usize::from(self.scrolls);
        self.on |= self.tap_presses;
        self.go(self.lands.unwrap_or((y / 100.0) as usize));
        Ok(())
    }

    fn act(&mut self, window: i64, key: &str, action: &str) -> Result<Acted, String> {
        assert_eq!(window, 1);
        self.log.push(format!("{action} {key}"));
        self.on |= self.late;
        if let Some(refusal) = &self.refuses {
            return Ok(refusal.clone());
        }
        match action {
            "accessibility_focus" => self.go(key[1..].parse().unwrap()),
            "click" => self.press(),
            other => panic!("unexpected {other}"),
        }
        Ok(Acted::Accepted)
    }

    fn now(&mut self) -> Duration {
        self.clock
    }

    fn wait(&mut self, time: Duration) {
        self.clock += time;
    }
}

fn go(f: &mut Form, p: Value) -> Result<Value, String> {
    let platform = if f.reader == sr::Reader::TalkBack { Platform::Android } else { Platform::Ios };
    run(f, &request(platform, &p)?)
}

#[test]
fn next_walks_the_form_in_order_waiting_for_the_focus_to_move() {
    for reader in [sr::Reader::TalkBack, sr::Reader::VoiceOver] {
        let mut f = form(reader, None);
        let v = go(&mut f, json!({"action": "next", "count": 3})).unwrap();
        assert_eq!(f.log, ["swipe_right"; 3]);
        let labels: Vec<&Value> = v["visited"].as_array().unwrap().iter().map(|n| &n["label"]).collect();
        assert_eq!(labels, ["Name", "Password", "Wi-Fi"]);
        assert_eq!((&v["moves"], &v["sent"], &v["moved"]), (&json!(3), &json!(3), &json!(true)));
        assert_eq!((&v["reader"], &v["via"], &v["gesture"]), (&json!(reader.as_str()), &json!("gesture"), &json!("swipe_right")));
        assert_eq!((&v["focused"]["key"], &v["focused"]["window"]), (&json!("k2"), &json!(1)));
        assert!(v.get("note").is_none() && v.get("focus_error").is_none(), "{v}");
        // Two reads of lag at 100 ms a poll: it waits for the move, not a fixed time.
        assert_eq!(f.clock, POLL * 6);
    }
    let mut f = form(sr::Reader::TalkBack, None);
    assert_eq!(go(&mut f, json!({"action": "next"})).unwrap()["focused"]["announcement"], "Ada, Name, Edit box");
}

#[test]
fn the_end_of_the_screen_stops_the_walk_and_says_so() {
    let mut f = form(sr::Reader::TalkBack, Some(1));
    let v = go(&mut f, json!({"action": "next", "count": 5})).unwrap();
    assert_eq!(f.log.len(), 2, "no gesture after the one that moved nothing");
    assert_eq!((&v["moves"], &v["sent"], &v["count"], &v["moved"]), (&json!(1), &json!(2), &json!(5), &json!(false)));
    assert_eq!(v["focused"]["label"], "Wi-Fi", "the focus it stayed on");
    assert!(v["note"].as_str().unwrap().contains("the end of the screen"), "{v}");
    let mut f = form(sr::Reader::VoiceOver, Some(0));
    let v = go(&mut f, json!({"action": "previous"})).unwrap();
    assert_eq!(f.log, ["swipe_left"]);
    assert!(v["note"].as_str().unwrap().contains("the start of the screen"), "{v}");
}

#[test]
fn activate_is_a_double_tap_on_android_and_an_action_on_ios_unless_asked() {
    let mut f = form(sr::Reader::TalkBack, Some(2));
    let v = go(&mut f, json!({"action": "activate"})).unwrap();
    assert_eq!(f.log, ["double_tap"]);
    assert_eq!((&v["via"], &v["changed"], &v["focused"]["state"]), (&json!("gesture"), &json!(true), &json!("On")));
    let mut f = form(sr::Reader::VoiceOver, Some(2));
    let v = go(&mut f, json!({"action": "activate"})).unwrap();
    assert_eq!(f.log, ["click k2"]);
    assert_eq!((&v["via"], &v["gesture"], &v["changed"]), (&json!("action"), &Value::Null, &json!(true)));
    let mut f = form(sr::Reader::VoiceOver, Some(2));
    let v = go(&mut f, json!({"action": "activate", "via": "gesture"})).unwrap();
    assert_eq!((f.log.as_slice(), &v["via"]), (["double_tap".to_owned()].as_slice(), &json!("gesture")));
}

#[test]
fn an_activate_that_shows_nothing_is_sent_once_and_says_so() {
    for reader in [sr::Reader::TalkBack, sr::Reader::VoiceOver] {
        let mut f = form(reader, Some(0));
        let v = go(&mut f, json!({"action": "activate"})).unwrap();
        assert_eq!(f.log.len(), 1, "never a second activation by another way: {:?}", f.log);
        assert_eq!((&v["changed"], &v["moved"]), (&json!(false), &json!(false)));
        assert!(v["note"].as_str().unwrap().contains("nothing on the screen changed"), "{v}");
    }
    let mut f = form(sr::Reader::VoiceOver, None);
    let e = go(&mut f, json!({"action": "activate"})).unwrap_err();
    assert!(e.contains("no element has VoiceOver's focus") && f.log.is_empty(), "{e}");
}

/// VoiceOver presses where the finger was, not where its element is (iOS 26.5 and 27.2).
#[test]
fn a_voiceover_double_tap_goes_on_the_part_of_the_element_that_shows() {
    let tap = |reader, shift| {
        let mut f = Form { shift, ..form(reader, Some(2)) };
        let r = go(&mut f, json!({"action": "activate", "via": "gesture"}));
        (r.map(|_| ()), f.tapped)
    };
    assert_eq!(tap(sr::Reader::VoiceOver, 0), (Ok(()), Some((200.0, 240.0))));
    assert_eq!(tap(sr::Reader::VoiceOver, 800), (Ok(()), Some((900.0, 240.0))));
    assert_eq!(tap(sr::Reader::TalkBack, 0), (Ok(()), Some((500.0, 1000.0))));
    let (r, tapped) = tap(sr::Reader::VoiceOver, 1000);
    assert!(r.unwrap_err().contains("isn't on the screen") && tapped.is_none());
}

#[test]
fn a_refused_ios_activate_falls_back_to_the_double_tap_and_names_it() {
    let refusing = |a: Acted| Form { refuses: Some(a), ..form(sr::Reader::VoiceOver, Some(2)) };
    let mut f = refusing(Acted::Refused);
    let v = go(&mut f, json!({"action": "activate"})).unwrap();
    assert_eq!(f.log, ["click k2", "double_tap"]);
    assert_eq!((&v["via"], &v["gesture"], &v["changed"]), (&json!("gesture"), &json!("double_tap"), &json!(true)));
    assert!(v["note"].as_str().unwrap().contains("refused the click action"), "{v}");
    // It may have run despite the refusal, or the caller asked for the action alone: one try.
    let mut f = refusing(Acted::Unsure("its state changed".into()));
    let e = go(&mut f, json!({"action": "activate"})).unwrap_err();
    assert!(e.contains("no double tap was sent: its state changed") && f.log.len() == 1, "{e}");
    let mut f = refusing(Acted::Refused);
    let e = go(&mut f, json!({"action": "activate", "via": "action"})).unwrap_err();
    assert!(e.contains("nothing was done") && e.contains("via: gesture") && f.log.len() == 1, "{e}");
    let mut f = Form { refuses: Some(Acted::Refused), ..form(sr::Reader::TalkBack, Some(2)) };
    assert!(go(&mut f, json!({"action": "activate", "via": "action"})).is_err() && f.log.len() == 1);
}

#[test]
fn a_screen_that_changed_under_a_still_focus_is_neither_a_move_nor_the_end() {
    let mut f = Form { above: Some(0), ..form(sr::Reader::VoiceOver, Some(2)) };
    let v = go(&mut f, json!({"action": "next"})).unwrap();
    assert_eq!((&v["moved"], &v["moves"], &v["focused"]["key"]), (&json!(false), &json!(0), &json!("k3")));
    let note = v["note"].as_str().unwrap();
    assert!(note.contains("may not be the end") && !note.contains("likely the end"), "{note}");
}

#[test]
fn scrolls_use_the_readers_fingers_and_stop_where_nothing_moves() {
    for (reader, name) in [(sr::Reader::TalkBack, "2_finger_swipe_up"), (sr::Reader::VoiceOver, "3_finger_swipe_up")] {
        let mut f = form(reader, Some(0));
        let v = go(&mut f, json!({"action": "scroll_forward", "count": 5})).unwrap();
        assert_eq!(f.log, [name; 3], "two pages, and one that finds the end");
        assert_eq!((&v["moves"], &v["changed"], &v["moved"]), (&json!(2), &json!(true), &json!(false)));
        assert!(v["note"].as_str().unwrap().contains("scroll 3"), "{v}");
    }
}

#[test]
fn first_is_an_action_for_talkback_and_a_gesture_for_voiceover() {
    let mut f = form(sr::Reader::TalkBack, Some(2));
    let v = go(&mut f, json!({"action": "first"})).unwrap();
    assert_eq!(f.log, ["accessibility_focus k0"]);
    assert_eq!((&v["via"], &v["moved"], &v["focused"]["label"]), (&json!("action"), &json!(true), &json!("Name")));
    f.log.clear();
    let v = go(&mut f, json!({"action": "first"})).unwrap();
    assert!(f.log.is_empty() && v["note"].as_str().unwrap().contains("already"), "{v}");
    let mut f = form(sr::Reader::TalkBack, Some(0));
    let v = go(&mut f, json!({"action": "first"})).unwrap();
    assert!(f.log.is_empty() && v["moved"] == false && v["focused"]["label"] == "Name", "on the first already: {v}");
    let mut f = form(sr::Reader::VoiceOver, Some(2));
    let v = go(&mut f, json!({"action": "first"})).unwrap();
    assert_eq!((f.log.as_slice(), &v["focused"]["label"]), (["4_finger_tap_top".to_owned()].as_slice(), &json!("Name")));
}

#[test]
fn a_focus_that_cant_be_read_is_never_guessed() {
    let mut f = Form { unread: Some("AX error -25205"), ..form(sr::Reader::VoiceOver, Some(0)) };
    let e = go(&mut f, json!({"action": "next"})).unwrap_err();
    assert!(e.contains("can't be read") && e.contains("-25205") && f.log.is_empty(), "{e}");
    // It goes unreadable after the gesture: the answer says why, and claims no focus and no move.
    struct Later(Form, u32);
    impl Remote for Later {
        fn read(&mut self) -> Result<(ObserveFrame, Option<String>), String> {
            self.1 += 1;
            self.0.unread = (self.1 > 1).then_some("AX error -25205");
            self.0.read()
        }
        fn gesture(&mut self, g: Gesture, size: (f64, f64), at: (f64, f64)) -> Result<Option<String>, String> {
            self.0.gesture(g, size, at)
        }
        fn tap(&mut self, _: (f64, f64)) -> Result<(), String> {
            unreachable!()
        }
        fn act(&mut self, _: i64, _: &str, _: &str) -> Result<Acted, String> {
            unreachable!()
        }
        fn now(&mut self) -> Duration {
            self.0.now()
        }
        fn wait(&mut self, time: Duration) {
            self.0.wait(time);
        }
    }
    let mut f = Later(form(sr::Reader::VoiceOver, Some(0)), 0);
    let v = run(&mut f, &request(Platform::Ios, &json!({"action": "next"})).unwrap()).unwrap();
    assert_eq!((&v["focused"], &v["moved"], &v["focus_error"]), (&Value::Null, &Value::Null, &json!("AX error -25205")));
    // A read that fails after a gesture says a gesture was sent.
    let mut f = Form { reads: Some(1), ..form(sr::Reader::TalkBack, Some(0)) };
    let e = go(&mut f, json!({"action": "next"})).unwrap_err();
    assert!(e.contains("went away") && e.contains("after 1 move sent"), "{e}");
}

#[test]
fn bad_requests_are_refused_before_the_device() {
    let refused = |platform, p: Value, why: &str| {
        let e = early(platform, &p).unwrap_err();
        assert!(e.contains(why), "{p}: {e}");
    };
    refused(Platform::Android, json!({}), "`action` is missing");
    refused(Platform::Android, json!({"action": "sideways"}), "unknown action `sideways`");
    refused(Platform::Ios, json!({"action": "next", "count": 0}), "from 1 to 50");
    refused(Platform::Ios, json!({"action": "next", "count": "two"}), "whole number");
    refused(Platform::Ios, json!({"action": "activate", "count": 2}), "runs once");
    refused(Platform::Ios, json!({"action": "next", "via": "action"}), "goes with activate");
    refused(Platform::Android, json!({"action": "activate", "via": "luck"}), "gesture or action");
    early(Platform::Android, &json!({"action": "activate", "via": "action"})).unwrap();
}

#[test]
fn a_reader_that_is_off_is_refused_with_how_to_turn_it_on() {
    assert!(off(sr::Reader::TalkBack).contains("TalkBack is off") && off(sr::Reader::TalkBack).contains("{talkback: true}"));
    assert!(off(sr::Reader::VoiceOver).contains("accessibility {voiceover: true}"));
}

#[test]
fn gestures_are_the_touch_calls_a_reader_takes() {
    let size = (1000.0, 2000.0);
    let of = |g| calls(g, size, (120.0, 40.4));
    assert_eq!(
        of(Gesture::Swipe { fingers: 1, toward: Toward::Right }),
        [("swipe", json!({"x1": 300, "y1": 1000, "x2": 700, "y2": 1000, "duration_ms": 120}))]
    );
    assert_eq!(of(Gesture::Swipe { fingers: 1, toward: Toward::Left })[0].1["x2"], 300);
    assert_eq!(of(Gesture::DoubleTap), vec![("tap", json!({"x": 120, "y": 40, "hold_ms": 30})); 2]);
    // The multi-finger ones are plans `multi_touch` takes whole on a phone, none cut short at an edge.
    let phone = sim_core::geometry::Size::new(1179.0, 2556.0);
    for g in [
        Gesture::Swipe { fingers: 2, toward: Toward::Up },
        Gesture::Swipe { fingers: 2, toward: Toward::Down },
        Gesture::Swipe { fingers: 3, toward: Toward::Up },
        Gesture::Swipe { fingers: 3, toward: Toward::Down },
        Gesture::TopTap { fingers: 4 },
    ] {
        let sent = calls(g, (phone.width, phone.height), (0.0, 0.0));
        let [(method, p)] = sent.as_slice() else { panic!("{sent:?}") };
        assert_eq!(*method, "multi_touch");
        let plan = sim_core::multitouch::plan_multi_touch(&crate::params::multi_touch_request(p).unwrap(), phone).unwrap();
        assert!(plan.warning.is_none(), "{g:?}: {:?}", plan.warning);
        assert_eq!(plan.points.len(), p["fingers"].as_u64().unwrap() as usize);
    }
    assert!(slow_taps(Duration::from_millis(120)).is_none());
    assert!(slow_taps(Duration::from_millis(480)).unwrap().contains("480 ms apart"));
}

fn press_vo(f: &mut Form, node: &Refused, at: (i32, i32)) -> Result<Pressed, String> {
    press(f, sr::Reader::VoiceOver, node, Some(at), Gesture::DoubleTap)
}

/// [`press`] on the switch, `k2`, as `was` showed it when the app refused.
fn press_switch(f: &mut Form, was: &mut Form) -> Result<Pressed, String> {
    let frame = was.read().unwrap().0;
    press_vo(f, &Refused::of(&frame, 1, "k2", Some("e2")).unwrap(), (200, 240))
}

fn voiceover(at: Option<usize>) -> Form {
    form(sr::Reader::VoiceOver, at)
}

#[test]
fn a_press_puts_voiceovers_focus_on_the_node_and_then_double_taps_it() {
    // Its focus is elsewhere, on an element the read left out, or nowhere.
    for f in [voiceover(Some(0)), Form { left_out: true, ..voiceover(Some(0)) }, voiceover(None)] {
        let mut f = f;
        assert_eq!(press_switch(&mut f, &mut voiceover(None)), Ok(Pressed::Sent((200, 240))));
        assert_eq!(f.log, ["tap", "double_tap"]);
        assert_eq!((f.tapped, f.on), (Some((200.0, 240.0)), true));
        assert!(f.clock >= SELECT_GAP, "never three taps in a row");
    }
    // It is there already.
    let mut f = voiceover(Some(2));
    assert_eq!(press_switch(&mut f, &mut voiceover(None)), Ok(Pressed::Sent((200, 240))));
    assert_eq!((f.log.as_slice(), f.on), (["double_tap".to_owned()].as_slice(), true));
    // The app's own point for the node is kept.
    let mut f = voiceover(Some(2));
    let frame = voiceover(None).read().unwrap().0;
    assert_eq!(press_vo(&mut f, &Refused::of(&frame, 1, "k2", None).unwrap(), (380, 250)), Ok(Pressed::Sent((380, 250))));
}

#[test]
fn a_node_that_isnt_as_the_refusal_left_it_gets_no_touch() {
    // `may_run`: the node isn't as it was, or can't be read, so the refused action may have run.
    let left = |mut f: Form, why: &str, may_run: bool| {
        match press_switch(&mut f, &mut voiceover(None)) {
            Ok(Pressed::Nothing(said)) if !may_run => assert!(said.contains(why), "{said}"),
            Ok(Pressed::Unsure(said)) if may_run => assert!(said.contains(why), "{said}"),
            other => panic!("{why}: {other:?}"),
        }
        assert!(f.log.is_empty(), "{why}: {:?}", f.log);
    };
    // With the focus elsewhere, and with it on the node already.
    for at in [0, 2] {
        let on = || voiceover(Some(at));
        left(Form { above: Some(1), ..on() }, "changed or moved", true);
        left(Form { third: "Bluetooth", ..on() }, "changed or moved", true);
        left(Form { page: 1, ..on() }, "changed or moved", true);
        left(Form { on: true, ..on() }, "changed or moved", true);
        left(Form { extra: true, ..on() }, "changed or moved", true);
        left(Form { banner: true, ..on() }, "Low battery", false);
        left(Form { reads: Some(0), ..on() }, "went away", true);
    }
    left(Form { unread: Some("AX error -25205"), ..voiceover(Some(0)) }, "-25205", false);
}

#[test]
fn another_row_with_the_same_label_is_told_by_its_identity() {
    let twins = || Form { third: "Password", ..voiceover(Some(2)) };
    let press_as = |f: &mut Form, element: &str| {
        let frame = Form { at: None, ..twins() }.read().unwrap().0;
        press_vo(f, &Refused::of(&frame, 1, "k2", Some(element)).unwrap(), (200, 240))
    };
    // The password field has the label but not the role.
    assert_eq!(press_as(&mut twins(), "e9"), Ok(Pressed::Sent((200, 240))));
    let same = || Form { all_switches: true, ..twins() };
    let frame = Form { at: None, ..same() }.read().unwrap().0;
    let node = |element| Refused::of(&frame, 1, "k2", Some(element)).unwrap();
    assert_eq!(press_vo(&mut same(), &node("e2"), (200, 240)), Ok(Pressed::Sent((200, 240))));
    let mut f = same();
    assert!(matches!(press_vo(&mut f, &node("e9"), (200, 240)), Ok(Pressed::Nothing(why)) if why.contains("same label")));
    assert!(f.log.is_empty());
}

#[test]
fn a_selecting_tap_that_may_have_pressed_is_an_error() {
    let unsure = |mut f: Form, why: &str| {
        let e = press_switch(&mut f, &mut voiceover(None)).unwrap_err();
        assert!(e.contains(why), "{e}");
        assert_eq!(f.log, ["tap"], "{why}");
    };
    unsure(Form { lag: 100, ..voiceover(Some(0)) }, "the focus didn't move within 2 s");
    unsure(Form { lag: 100, ..voiceover(None) }, "the focus didn't move");
    unsure(Form { reads: Some(2), ..voiceover(Some(0)) }, "went away");
    unsure(Form { scrolls: true, ..voiceover(Some(0)) }, "the screen changed");
    unsure(Form { tap_presses: true, ..voiceover(Some(0)) }, "the screen changed");
    unsure(Form { tap_presses: true, lag: 100, ..voiceover(Some(0)) }, "didn't move");
    // VoiceOver took it and the screen is as it was: nothing was pressed.
    let mut f = Form { lands: Some(1), ..voiceover(Some(0)) };
    let other = press_switch(&mut f, &mut voiceover(None));
    assert!(matches!(other, Ok(Pressed::Nothing(why)) if why.contains("another element")) && f.log == ["tap"]);
}

#[test]
fn a_double_tap_that_may_have_read_as_two_taps_is_an_error() {
    let mut f = Form { slow: true, ..voiceover(Some(2)) };
    assert!(press_switch(&mut f, &mut voiceover(None)).unwrap_err().contains("400 ms apart"));
}

#[test]
fn a_refused_activate_is_double_tapped_only_while_the_element_is_as_it_was() {
    let refusing = |f: Form| Form { refuses: Some(Acted::Refused), ..f };
    for (f, why) in
        [(Form { late: true, ..voiceover(Some(2)) }, "changed or moved"), (Form { banner: true, ..voiceover(Some(2)) }, "Low battery")]
    {
        let mut f = refusing(f);
        let e = go(&mut f, json!({"action": "activate"})).unwrap_err();
        assert!(e.contains(why) && e.contains("via: gesture") && f.log == ["click k2"], "{e}: {:?}", f.log);
    }
    // The caller's own gesture is sent whatever is over the element.
    let mut f = Form { banner: true, ..voiceover(Some(2)) };
    go(&mut f, json!({"action": "activate", "via": "gesture"})).unwrap();
    assert_eq!((f.log.as_slice(), f.tapped), (["double_tap".to_owned()].as_slice(), Some((200.0, 240.0))));
}

#[test]
fn the_read_kept_after_a_refusal_is_what_the_node_is_checked_against() {
    let frame = serde_json::to_value(voiceover(None).read().unwrap().0).unwrap();
    let kept = (frame, Some("e2".to_owned()));
    let node = Refused::kept(Some(&kept), 1, "k2").unwrap();
    assert_eq!((node.look.label.as_deref(), node.look.states[0], node.element.as_deref()), (Some("Wi-Fi"), Some(false), Some("e2")));
    assert_eq!(press_vo(&mut voiceover(Some(2)), &node, (200, 240)), Ok(Pressed::Sent((200, 240))));
    assert!(Refused::kept(Some(&kept), 1, "gone").is_err_and(|e| e.contains("doesn't show the element")));
    assert!(Refused::kept(None, 1, "k2").is_err_and(|e| e.contains("wasn't kept")));
}

#[test]
fn a_long_press_is_a_double_tap_whose_second_tap_is_held() {
    let hold = Gesture::DoubleTapHold { ms: 2000 };
    let sent = calls(hold, (1000.0, 2000.0), (10.0, 20.0));
    assert_eq!(sent, [("tap", json!({"x": 10, "y": 20, "hold_ms": TAP_HOLD_MS})), ("tap", json!({"x": 10, "y": 20, "hold_ms": 2000}))]);
    let mut f = voiceover(Some(0));
    let node = Refused::of(&voiceover(None).read().unwrap().0, 1, "k2", Some("e2")).unwrap();
    assert_eq!(press(&mut f, sr::Reader::VoiceOver, &node, Some((200, 240)), hold), Ok(Pressed::Sent((200, 240))));
    assert_eq!(f.log, ["tap", "double_tap_hold"], "its focus first, as for a press");
}

/// [`press`] with TalkBack on the switch, `k2`, as a read showed it.
fn press_talkback(f: &mut Form) -> Result<Pressed, String> {
    let node = Refused::of(&form(sr::Reader::TalkBack, None).read().unwrap().0, 1, "k2", None).unwrap();
    press(f, sr::Reader::TalkBack, &node, None, Gesture::DoubleTap)
}

#[test]
fn talkbacks_focus_moves_by_an_action_before_its_double_tap() {
    let mut f = form(sr::Reader::TalkBack, Some(0));
    assert_eq!(press_talkback(&mut f), Ok(Pressed::Sent((200, 240))));
    assert_eq!((f.log.clone(), f.on), (vec!["accessibility_focus k2".to_owned(), "double_tap".into()], true));
    let mut f = form(sr::Reader::TalkBack, Some(2));
    assert_eq!(press_talkback(&mut f), Ok(Pressed::Sent((200, 240))));
    assert_eq!(f.log, ["double_tap"], "its focus was there");
}

#[test]
fn talkbacks_focus_that_doesnt_get_there_presses_nothing() {
    let on = || form(sr::Reader::TalkBack, Some(0));
    for (f, why, may_run) in [
        (Form { lag: 100, ..on() }, "didn't move within 2 s", false),
        (Form { refuses: Some(Acted::Refused), ..on() }, "can't be put on the element", false),
        (Form { reads: Some(1), ..on() }, "went away", true),
        // The refused click shows late.
        (Form { late: true, ..on() }, "the screen changed", true),
    ] {
        let mut f = f;
        let said = press_talkback(&mut f).unwrap();
        let (unsure, text) = match &said {
            Pressed::Nothing(text) => (false, text),
            Pressed::Unsure(text) => (true, text),
            sent => panic!("{why}: {sent:?}"),
        };
        assert!(text.contains(why) && unsure == may_run, "{why}: {said:?}");
        assert_eq!(f.log, ["accessibility_focus k2"], "{why}");
    }
}

#[test]
fn a_refused_long_press_says_whether_the_node_is_as_it_was() {
    let on = || form(sr::Reader::TalkBack, Some(0));
    let node = Refused::of(&on().read().unwrap().0, 1, "k2", None).unwrap();
    assert!(matches!(held_again(&mut on(), &node), Pressed::Nothing(_)));
    for f in [Form { on: true, ..on() }, Form { reads: Some(0), ..on() }] {
        let mut f = f;
        assert!(matches!(held_again(&mut f, &node), Pressed::Unsure(_)) && f.log.is_empty());
    }
}

#[test]
fn a_stock_path_is_refused_on_ios_with_the_reason_and_taken_on_android() {
    let p = json!({"action": "next", "backend": "stock"});
    let e = early(Platform::Ios, &p).unwrap_err();
    assert!(e.starts_with("unsupported: ") && e.contains("simctl has no touch input and no accessibility readback"), "{e}");
    early(Platform::Ios, &json!({"action": "next", "backend": "auto"})).unwrap();
    early(Platform::Android, &p).unwrap();
}

#[test]
fn an_accessibility_action_needs_no_display_socket() {
    for (p, needs) in [
        (json!({"action": "next"}), true),
        (json!({"action": "activate"}), true),
        (json!({"action": "activate", "via": "action"}), false),
        (json!({"action": "first"}), false),
    ] {
        let gesture = gesture_of(&request(Platform::Android, &p).unwrap());
        assert_eq!(needs_display_input(Platform::Android, gesture), needs, "{p}");
    }
}
