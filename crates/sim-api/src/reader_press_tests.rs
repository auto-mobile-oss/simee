#![allow(clippy::unwrap_used)]

use super::*;

/// A screen with one button, and the aim at it when the read said `takes`.
fn aim(takes: Takes) -> Option<Aim> {
    let b = json!({"x": 0, "y": 0, "width": 100, "height": 100});
    let frame = json!({"wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1, "device_uptime_ms": 0, "source": "test",
        "read_ms": 0, "displays": [{"id": 0, "width": 100, "height": 100, "scale": 1.0, "rotation": 0}],
        "windows": [{"id": 7, "kind": "app", "bounds": b, "display": 0, "layer": 0, "active": true, "focused": true, "pip": false, "hash": "h",
            "root": {"key": "save", "role": "button", "label": "Save", "bounds": b, "actions": ["click"], "children": []}}]});
    note(takes);
    Aim::of(&ObserveFrame::from_value(&frame).unwrap(), 7, "save")
}

#[test]
fn a_tap_has_an_aim_only_when_the_read_says_a_reader_takes_the_touches() {
    assert_eq!(aim(Takes::No), None);
    assert!(aim(Takes::Yes).is_some() && aim(Takes::Unknown).is_some());
    let read = |mut frame: Value| {
        note_android(&mut frame);
        assert_eq!(frame, json!({"seq": 1}), "the member is simee's own, never a caller's");
        last()
    };
    assert_eq!(read(json!({"seq": 1})), Takes::No);
    assert_eq!(read(json!({"seq": 1, "touch_exploration": true})), Takes::Yes);
    assert_eq!(read(json!({"seq": 1, "touch_exploration": null})), Takes::Unknown);
}

#[test]
fn an_aim_is_one_calls() {
    with_aim(aim(Takes::Yes), || {
        with_aim(None, || assert_eq!(take_aim(), None, "a call inside that has none"));
        assert!(take_aim().is_some());
        assert_eq!(take_aim(), None, "taken once");
    });
    with_aim(aim(Takes::Yes), || ());
    assert_eq!(take_aim(), None, "gone with its call");
}

thread_local! {
    static SENT: RefCell<Vec<(String, Value)>> = const { RefCell::new(Vec::new()) };
    static ANSWER: RefCell<Result<Value, String>> = const { RefCell::new(Ok(Value::Null)) };
}

fn plain(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    SENT.with_borrow_mut(|s| s.push((method.to_owned(), p.clone())));
    ANSWER.with_borrow(Clone::clone)
}

#[test]
fn a_tap_with_no_reader_and_a_tap_in_pixels_go_out_as_given() {
    let mut s = Session::default();
    let p = json!({"device": "d", "x": 50, "y": 50, "hold_ms": 700});
    // Nothing is resolved or asked: the session has no device `d`.
    with_aim(aim(Takes::No), || send(&mut s, "tap", &p, plain)).unwrap();
    aim(Takes::Yes);
    send(&mut s, "tap", &p, plain).unwrap();
    assert_eq!(SENT.take(), [("tap".to_owned(), p.clone()), ("tap".to_owned(), p)]);
}

#[test]
fn the_press_is_the_act_that_stands_for_the_tap() {
    let aim = aim(Takes::Yes).unwrap();
    let act = |platform, p: Value| action(platform, &aim, &p).unwrap();
    let click = json!({"device": "d", "backend": "native", "window": 7, "key": "save", "action": "click", "expect": {"label": "Save", "identifier": null}});
    let tap = json!({"device": "d", "backend": "native", "set": null, "x": 50, "y": 50, "wait_settled": true});
    assert_eq!(act(Platform::Android, tap), click, "the node must still be the one found");
    // iOS holds a switch 80 ms: still a press.
    assert_eq!(act(Platform::Ios, json!({"hold_ms": 80}))["action"], "click");
    assert_eq!(act(Platform::Android, json!({"hold_ms": 500}))["action"], "long_click");
    let hold = act(Platform::Ios, json!({"hold_ms": 900}));
    assert_eq!((&hold["action"], &hold["args"]), (&json!("press_and_hold"), &json!({"duration_ms": 900})));
    let e = action(Platform::Ios, &aim, &json!({"hold_ms": 10_001})).unwrap_err();
    assert!(e.starts_with(sim_android::ui::NOT_SENT) && e.contains("at most 10000"), "{e}");
}

#[test]
fn a_read_before_the_tap_inside_its_call_leaves_the_aim() {
    let mut s = Session::default();
    with_aim(aim(Takes::Yes), || {
        send(&mut s, "observe", &json!({}), plain).unwrap();
        assert!(take_aim().is_some(), "a recorded navigation graph reads first");
    });
    assert_eq!(SENT.take(), [("observe".to_owned(), json!({}))]);
}

#[test]
fn a_reader_takes_the_tap_only_when_it_runs_and_the_tap_is_simees_touch() {
    let never = || panic!("asked for nothing");
    assert_eq!(takes_it(Takes::No, || panic!("asked for nothing"), never), Ok(false));
    assert_eq!(takes_it(Takes::Yes, || true, never), Ok(true));
    assert_eq!(takes_it(Takes::Yes, || false, never), Ok(false), "adb's `input tap` presses past TalkBack");
    // VoiceOver's state unread: off, the touch stays a touch.
    assert_eq!(takes_it(Takes::Unknown, || true, || Ok(false)), Ok(false));
    assert_eq!(takes_it(Takes::Unknown, || true, || Ok(true)), Ok(true));
    let e = takes_it(Takes::Unknown, || true, || Err("no shell".into())).unwrap_err();
    assert!(e.starts_with(sim_android::ui::NOT_SENT) && e.contains("no shell"), "{e}");
}

#[test]
fn the_answer_says_which_way_pressed_or_that_nothing_was() {
    let never = || panic!("a second way for a press that went through");
    let acted = json!({"accepted": true, "action": "click", "backend_used": "native"});
    let said = done(Platform::Android, &acted, never).unwrap();
    assert_eq!(said, json!({"screen_reader": {"reader": "talkback", "via": "action"}, "backend_used": "native"}));
    assert!(pressed_by(&said));
    let acted = json!({"accepted": true, "via": "hid", "gesture": "double_tap"});
    let voiceover = json!({"screen_reader": {"reader": "voiceover", "via": "gesture", "gesture": "double_tap"}});
    assert_eq!(done(Platform::Ios, &acted, never).unwrap(), voiceover);
    // VoiceOver went off before the press: `act` tapped.
    let tapped = done(Platform::Ios, &json!({"accepted": true, "via": "hid"}), never).unwrap();
    assert!(!pressed_by(&tapped), "{tapped}");
    let e = done(Platform::Ios, &json!({"accepted": false, "no_tap": "a banner is over it"}), never).unwrap_err();
    assert!(e.starts_with(sim_android::ui::NOT_SENT) && e.contains("a banner is over it"), "{e}");
    let ran = json!({"accepted": false, "no_tap": "the node changed", "may_have_run": true});
    let e = done(Platform::Ios, &ran, never).unwrap_err();
    assert!(e.starts_with("ambiguous: ") && e.contains("the node changed"), "{e}");
    let held = json!({"accepted": false, "action": "long_click"});
    let e = done(Platform::Android, &held, || Ok(Pressed::Nothing("no other way".into()))).unwrap_err();
    assert!(e.starts_with(sim_android::ui::NOT_SENT) && e.contains("TalkBack is on"), "{e}");
}

#[test]
fn a_node_that_refuses_the_click_gets_talkbacks_double_tap_once() {
    let refused = json!({"accepted": false, "action": "click"});
    let sent = done(Platform::Android, &refused, || Ok(Pressed::Sent((50, 50)))).unwrap();
    assert_eq!(sent["screen_reader"], json!({"reader": "talkback", "via": "gesture", "gesture": "double_tap"}));
    let e = done(Platform::Android, &refused, || Ok(Pressed::Nothing("a banner is over it".into()))).unwrap_err();
    assert!(e.starts_with(sim_android::ui::NOT_SENT) && e.contains("a banner is over it"), "{e}");
    let e = refused_error(Pressed::Unsure("the element changed".into()));
    assert!(e.starts_with("ambiguous: ") && e.contains("the element changed"), "the refused click may have run: {e}");
    let e = done(Platform::Android, &refused, || Err("the two taps started 400 ms apart".into())).unwrap_err();
    assert!(e.starts_with("ambiguous: ") && e.contains("400 ms apart"), "a press that may have landed: {e}");
}

#[test]
fn an_explicit_stock_tap_for_an_element_is_refused_while_talkback_is_on() {
    let stock = json!({"text": "Save", "backend": "stock"});
    for method in ["tap", "type"] {
        let e = stock_refusal(Platform::Android, method, &stock, || Ok(true)).unwrap_err();
        assert!(e.starts_with("unsupported: ") && e.contains("Nothing was sent: use backend auto or native"), "{e}");
        let e = stock_refusal(Platform::Android, method, &stock, || Err("adb: device offline".into())).unwrap_err();
        assert!(e.starts_with(sim_android::ui::NOT_SENT) && e.contains("device offline"), "{e}");
        stock_refusal(Platform::Android, method, &stock, || Ok(false)).unwrap();
    }
    // Every other call goes on without the read.
    for (platform, method, p) in [
        (Platform::Android, "tap", json!({"text": "Save"})),
        (Platform::Android, "tap", json!({"text": "Save", "backend": "auto"})),
        (Platform::Android, "type", json!({"text": "Save", "backend": "native"})),
        (Platform::Android, "swipe", stock.clone()),
        (Platform::Ios, "tap", stock),
    ] {
        stock_refusal(platform, method, &p, || panic!("asked for nothing")).unwrap();
    }
}
