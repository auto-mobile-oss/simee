use super::*;

/// `docs/observe.md` "Example: an observe frame".
const SPEC_OBSERVE: &str = r#"{
  "wire": 1, "frame": "observe", "platform": "android", "device": "emulator-5554", "epoch": "9c41e07a5b2d3f18", "seq": 42,
  "captured_ns": 918273645501234, "device_uptime_ms": 183402, "source": "uiautomation", "read_ms": 18,
  "displays": [{ "id": 0, "width": 1080, "height": 2400, "scale": 2.625, "rotation": 0 }],
  "focus": { "window": 12, "node": "ffffffff0000002a" },
  "windows": [{
      "id": 12, "kind": "app", "pid": 4211, "app": "com.example.notes",
      "bounds": { "x": 0, "y": 0, "width": 1080, "height": 2400 },
      "display": 0, "layer": 1, "active": true, "focused": true, "title": "Notes", "pip": false,
      "hash": "d580262fb682175d",
      "root": {
        "key": "ffffffff00000011", "id": "0", "role": "group",
        "label": null, "value": null, "hint": null, "identifier": null,
        "bounds": { "x": 0, "y": 0, "width": 1080, "height": 2400 },
        "enabled": true, "focusable": false, "focused": false, "selected": false, "checked": null, "heading": false,
        "actions": [], "order": 0,
        "native": { "class": "android.widget.FrameLayout", "package": "com.example.notes", "flags": ["enabled", "visible_to_user"] },
        "children": [{
            "key": "ffffffff0000002a", "id": "0.0", "role": "text_field",
            "label": null, "value": "Groceries", "hint": "Title", "identifier": "com.example.notes:id/title",
            "bounds": { "x": 42, "y": 210, "width": 996, "height": 147 },
            "enabled": true, "focusable": true, "focused": true, "selected": false, "checked": null, "heading": false,
            "actions": ["focus", "click", "set_text"], "order": 1,
            "native": {
              "class": "android.widget.EditText", "resource-id": "com.example.notes:id/title", "package": "com.example.notes",
              "text": "Groceries", "flags": ["clickable", "focusable", "focused", "enabled", "editable", "visible_to_user"], "input_type": 16385
            },
            "children": []
        }]
      }
  }]
}"#;

/// `docs/observe.md` "Example: a watch answer with one diff": its one frame.
const SPEC_DIFF: &str = r#"{
  "wire": 1, "frame": "diff", "epoch": "9c41e07a5b2d3f18", "seq": 43, "base_seq": 42,
  "captured_ns": 918273912007311, "device_uptime_ms": 183669, "read_ms": 11,
  "windows": { "added": [], "removed": [], "changed": [{ "id": 12, "hash": "67a307dec644e67d", "ops": [{
    "op": "update", "key": "ffffffff0000002a",
    "node": {
      "role": "text_field", "label": null, "value": "Groceriess", "hint": "Title", "identifier": "com.example.notes:id/title",
      "bounds": { "x": 42, "y": 210, "width": 996, "height": 147 },
      "enabled": true, "focusable": true, "focused": true, "selected": false, "checked": null, "heading": false,
      "actions": ["focus", "click", "set_text"],
      "native": {
        "class": "android.widget.EditText", "resource-id": "com.example.notes:id/title", "package": "com.example.notes",
        "text": "Groceriess", "flags": ["clickable", "focusable", "focused", "enabled", "editable", "visible_to_user"], "input_type": 16385
      },
      "child_keys": []
    }
  }] }] }
}"#;

fn value(text: &str) -> Value {
    serde_json::from_str(text).expect("json")
}

fn diff_of(text: &str) -> DiffFrame {
    match Message::parse(text.as_bytes()).expect("parse") {
        Message::Diff(d) => *d,
        other => panic!("not a diff: {other:?}"),
    }
}

/// A node as a reader writes it: a key, a role, a box, the booleans and its children.
fn node(key: &str, label: &str, y: i32, children: Vec<Value>) -> Value {
    json!({
        "key": key, "role": "text", "label": label, "value": null,
        "bounds": { "x": 0, "y": y, "width": 100, "height": 10 },
        "enabled": true, "focusable": false, "focused": false, "selected": false, "heading": false,
        "actions": [], "native": { "flags": ["enabled"], "text": label }, "children": children
    })
}

/// A window with its hash computed.
fn window(id: i64, kind: &str, layer: i64, root: Option<Value>) -> Value {
    let mut w = json!({
        "id": id, "kind": kind, "pid": null, "app": "com.example", "bounds": { "x": 0, "y": 0, "width": 1080, "height": 2400 },
        "display": 0, "layer": layer, "active": kind == "app", "focused": kind == "app", "title": null, "pip": false, "root": root
    });
    let hash = window_hash(&w);
    w["hash"] = json!(hash);
    w
}

fn frame_value(seq: u64, windows: Vec<Value>, focus: Value) -> Value {
    json!({
        "wire": 1, "frame": "observe", "platform": "android", "device": "emulator-5554", "epoch": "e1", "seq": seq,
        "captured_ns": seq * 1000, "device_uptime_ms": seq * 10, "source": "uiautomation", "read_ms": 3,
        "displays": [{ "id": 0, "width": 1080, "height": 2400, "scale": 2.625, "rotation": 0 }],
        "focus": focus, "windows": windows
    })
}

/// An app window `r -> [a, b -> [c]]` under a keyboard `k`.
fn base() -> Frame {
    let app = node("r", "root", 0, vec![node("a", "A", 10, vec![]), node("b", "B", 20, vec![node("c", "C", 30, vec![])])]);
    let kb = node("k", "keys", 2000, vec![]);
    Frame::new(&frame_value(
        1,
        vec![window(40, "keyboard", 2, Some(kb)), window(12, "app", 1, Some(app))],
        json!({"window": 12, "node": "a"}),
    ))
    .expect("base")
}

/// `base` after: `a`'s label changed, `b`'s subtree removed, `d` added under the root, the
/// keyboard closed, a system window opened and the focus gone.
fn target() -> Frame {
    let app = node("r", "root", 0, vec![node("a", "A2", 10, vec![]), node("d", "D", 40, vec![])]);
    let bar = node("s", "bar", 0, vec![]);
    Frame::new(&frame_value(2, vec![window(7, "system", 3, Some(bar)), window(12, "app", 1, Some(app))], Value::Null)).expect("target")
}

/// `frame` with the windows' trees rebuilt from what it holds, for comparison.
fn same(a: &Frame, b: &Frame) {
    assert_eq!(a.to_value(), b.to_value());
}

// ---- Transport --------------------------------------------------------------------------------

#[test]
fn frames_split_anywhere_and_come_back_whole() {
    let mut bytes = encode_frame(b"{\"t\":\"pong\",\"up\":1}").expect("frame");
    bytes.extend(encode_frame(b"").expect("frame"));
    bytes.extend(encode_frame("é".as_bytes()).expect("frame"));
    for cut in 0..bytes.len() {
        let mut r = FrameReader::new();
        let mut got = Vec::new();
        for part in [&bytes[..cut], &bytes[cut..]] {
            r.push(part);
            while let Some(f) = r.next_frame().expect("frame") {
                got.push(f);
            }
        }
        assert_eq!(got, [b"{\"t\":\"pong\",\"up\":1}".to_vec(), Vec::new(), "é".as_bytes().to_vec()], "cut at {cut}");
        assert_eq!(r.pending(), 0);
    }
}

#[test]
fn a_frame_past_the_limit_is_not_this_protocol() {
    let mut r = FrameReader::new();
    r.push(&u32::MAX.to_be_bytes());
    let err = r.next_frame().expect_err("too long");
    assert!(err.contains("isn't the simee-ui server"), "{err}");
    let mut short = FrameReader::new();
    short.push(&[0, 0]);
    assert_eq!(short.next_frame(), Ok(None), "half a length is not a frame yet");
}

#[test]
fn a_body_past_the_limit_is_refused_not_truncated() {
    let err = encode_frame(&vec![b' '; MAX_FRAME + 1]).expect_err("past the limit");
    assert!(err.contains("the largest is"), "{err}");
}

#[test]
fn requests_are_one_op_each() {
    let mut r = FrameReader::new();
    r.push(&Request::Watch.frame());
    let body = r.next_frame().expect("ok").expect("frame");
    assert_eq!(serde_json::from_slice::<Value>(&body).expect("json"), json!({"op": "watch"}));
    let ops: Vec<&str> = [Request::Observe, Request::Watch, Request::Unwatch, Request::Ping, Request::Release].map(Request::op).into();
    assert_eq!(ops, ["observe", "watch", "unwatch", "ping", "release"]);
}

#[test]
fn a_frame_question_names_the_epoch_and_seq() {
    let mut r = FrameReader::new();
    r.push(&frame_request("9c41", 12).expect("request"));
    let body = r.next_frame().expect("ok").expect("frame");
    assert_eq!(serde_json::from_slice::<Value>(&body).expect("json"), json!({"op": "frame", "epoch": "9c41", "seq": 12}));
}

#[test]
fn errors_and_small_answers_parse() {
    let busy = br#"{"t":"error","code":"busy","msg":"another UiAutomation client holds it"}"#;
    assert_eq!(Message::parse(busy), Ok(Message::Error { code: "busy".into(), msg: "another UiAutomation client holds it".into() }));
    assert_eq!(Message::parse(br#"{"t":"pong","up":5}"#), Ok(Message::Pong { up: 5 }));
    assert_eq!(
        Message::parse(br#"{"t":"frame","current":false,"epoch":"9c41","seq":12}"#),
        Ok(Message::Frame(FrameAnswer { current: false, epoch: "9c41".into(), seq: 12 }))
    );
    assert_eq!(Message::parse(br#"{"t":"released"}"#), Ok(Message::Released));
    assert_eq!(Message::parse(br#"{"t":"unwatched"}"#), Ok(Message::Unwatched));
    let err = Message::parse(b"{\"t\":\"nope\"}").expect_err("unknown");
    assert!(err.contains("can't read"), "{err}");
}

#[test]
fn a_ui_event_arrives_whole() {
    let event = br#"{"t":"event","type":"announcement","package":"com.example","text":["Copied"],"uptime_ms":7}"#;
    let Ok(Message::Event(v)) = Message::parse(event) else { panic!("an event") };
    assert_eq!((v["type"].as_str(), v["uptime_ms"].as_u64()), (Some("announcement"), Some(7)));
}

#[test]
fn frames_are_told_apart_by_frame_and_carry_the_wire_version() {
    assert!(matches!(Message::parse(SPEC_OBSERVE.as_bytes()), Ok(Message::Observe(_))));
    assert!(matches!(Message::parse(SPEC_DIFF.as_bytes()), Ok(Message::Diff(_))));
    let v2 = SPEC_OBSERVE.replacen("\"wire\": 1", "\"wire\": 2", 1);
    let err = Message::parse(v2.as_bytes()).expect_err("another version");
    assert!(err.contains("wire version Some(2)"), "{err}");
    let err = Message::parse(br#"{"wire":1,"frame":"push"}"#).expect_err("unknown frame");
    assert!(err.contains("unknown frame `push`"), "{err}");
}

// ---- Display geometry (#4464, #4473) -----------------------------------------------------------

/// The insets of the recorded API 36 emulator with a hole-punch cutout (sim-core's
/// `dumpsys-window-displays-hole-r0-api36.txt`, 720x1280), as the server writes them.
fn recorded_insets() -> Value {
    json!({
        "source": "window-manager-dump", "units": "physical-pixels",
        "system_bars": {"visible": {"top": 136, "bottom": 48, "left": 0, "right": 0}, "stable": {"top": 136, "bottom": 48, "left": 0, "right": 0}},
        "display_cutout": {"top": 136, "bottom": 0, "left": 0, "right": 0},
        "display_cutout_info": {"classification": "unknown", "bounds": [{"x": 0, "y": 0, "width": 136, "height": 136}]},
        "system_gestures": {"top": 0, "bottom": 0, "left": 60, "right": 60},
        "mandatory_system_gestures": {"top": 160, "bottom": 64, "left": 0, "right": 0},
        "tappable_element": {"top": 136, "bottom": 0, "left": 0, "right": 0},
        "system_chrome": {"visibility": "visible", "status_bar": "visible", "navigation_bar": "visible"},
    })
}

#[test]
fn a_display_carries_insets_and_a_rotation_that_may_be_missing() {
    let mut v = value(SPEC_OBSERVE);
    v["displays"] = json!([
        {"id": 0, "width": 720, "height": 1280, "scale": 2.0, "insets": recorded_insets()},
        {"id": 2, "width": 720, "height": 1280, "scale": 2.0, "rotation": 1},
    ]);
    let o = ObserveFrame::from_value(&v).expect("typed");
    let (first, second) = (&o.displays[0], &o.displays[1]);
    assert_eq!(first.rotation, None, "a display that changed during the read has no rotation");
    let insets = first.insets.as_ref().expect("insets");
    assert_eq!((insets.system_bars.visible.top, insets.system_bars.visible.bottom), (136, 48));
    assert_eq!(insets.tappable_element, EdgeInsets { top: 136, bottom: 0, left: 0, right: 0 });
    assert_eq!(insets.display_cutout_info.classification, "unknown");
    assert_eq!(insets.display_cutout_info.bounds, Some(vec![Bounds { x: 0, y: 0, width: 136, height: 136 }]));
    assert_eq!((insets.system_chrome.status_bar.as_str(), insets.system_chrome.visibility.as_str()), ("visible", "visible"));
    assert_eq!((second.rotation, second.insets.clone()), (Some(1), None));
    // What the frame sent is what serializes back, so a diff's `displays` keeps all of it.
    assert_eq!(serde_json::to_value(&o.displays).expect("json"), v["displays"]);
}

#[test]
fn a_diff_that_changes_a_displays_insets_replaces_the_displays() {
    let mut f = base();
    let mut display = f.observe().expect("typed").displays[0].clone();
    display.insets = Some(serde_json::from_value(recorded_insets()).expect("insets"));
    display.rotation = None;
    let mut d = good();
    d.displays = Some(vec![display.clone()]);
    f.apply(&d).expect("applies");
    assert_eq!(f.observe().expect("typed").displays, [display]);
}

// ---- The envelope -----------------------------------------------------------------------------

#[test]
fn the_spec_example_reads_as_the_typed_envelope() {
    let o = ObserveFrame::from_value(&value(SPEC_OBSERVE)).expect("typed");
    assert_eq!(
        (o.wire, o.frame.as_str(), o.platform.as_str(), o.device.as_str(), o.source.as_str()),
        (1, "observe", "android", "emulator-5554", "uiautomation")
    );
    assert_eq!(
        (o.epoch.as_str(), o.seq, o.captured_ns, o.device_uptime_ms, o.read_ms),
        ("9c41e07a5b2d3f18", 42, 918273645501234, 183402, 18)
    );
    assert_eq!(
        o.displays,
        [Display { id: 0, key: None, width: 1080, height: 2400, scale: 2.625, rotation: Some(0), insets: None, safe_area: None }]
    );
    assert_eq!(o.focus, Some(Focus { window: 12, node: "ffffffff0000002a".into() }));
    let w = &o.windows[0];
    assert_eq!(
        (w.id, w.kind.as_str(), w.pid, w.app.as_deref(), w.display, w.layer),
        (12, "app", Some(4211), Some("com.example.notes"), 0, 1)
    );
    assert_eq!((w.active, w.focused, w.pip, w.title.as_deref()), (true, true, false, Some("Notes")));
    let field = &w.root.as_ref().expect("root").children[0];
    assert_eq!((field.key.as_str(), field.id.as_str(), field.order, field.role), ("ffffffff0000002a", "0.0", 1, Role::TextField));
    assert_eq!(field.native["text"], json!("Groceries"));
    assert_eq!(field.native["flags"][4], json!("editable"));
}

#[test]
fn a_frame_gives_back_the_observe_frame_it_was_made_from() {
    let v = value(SPEC_OBSERVE);
    let f = Frame::new(&v).expect("frame");
    assert_eq!(f.to_value(), v, "ids and orders are derived the same way");
    assert_eq!(f.observe().expect("typed"), ObserveFrame::from_value(&v).expect("typed"));
}

#[test]
fn a_window_or_key_twice_is_not_a_frame() {
    let twice = frame_value(1, vec![window(3, "app", 1, None), window(3, "system", 2, None)], Value::Null);
    assert!(Frame::new(&twice).expect_err("window twice").contains("window 3 is in the frame twice"));
    let keys = frame_value(1, vec![window(3, "app", 1, Some(node("r", "R", 0, vec![node("r", "again", 5, vec![])])))], Value::Null);
    assert!(Frame::new(&keys).expect_err("key twice").contains("key r is in window 3 twice"));
}

// ---- Hashing ----------------------------------------------------------------------------------

#[test]
fn fnv1a64_from_the_standard_basis() {
    assert_eq!(format!("{:016x}", fnv1a64(b"")), "cbf29ce484222325");
    assert_eq!(format!("{:016x}", fnv1a64(b"a")), "af63dc4c8601ec8c");
}

/// The spec's test vector, byte for byte.
#[test]
fn the_test_vector_is_its_217_bytes_and_its_hash() {
    let w = value(
        r#"{"id": 7, "kind": "app", "app": "é", "pid": null, "bounds": {"x": 0, "y": 0, "width": 2, "height": 1}, "active": true, "hash": "ignored",
 "root": {"key": "k", "id": "0", "order": 0, "role": "button", "label": "OK", "value": null, "children": []}}"#,
    );
    let hex = "6f0000000573000000066163746976657473000000036170707300000002c3a97300000006626f756e64736f00000004\
               7300000006686569676874643ff000000000000073000000057769647468644000000000000000730000000178640000\
               00000000000073000000017964000000000000000073000000046b696e6473000000036170707300000004726f6f746f\
               0000000473000000086368696c6472656e610000000073000000036b657973000000016b73000000056c6162656c7300\
               0000024f4b7300000004726f6c657300000006627574746f6e";
    let bytes = canonical_bytes(&window_hash_input(&w));
    assert_eq!(bytes.len(), 217);
    assert_eq!(bytes.iter().map(|b| format!("{b:02x}")).collect::<String>(), hex);
    assert_eq!(window_hash(&w), "3abc1fd4a24b6e4b");
}

#[test]
fn the_spec_examples_hash_as_written() {
    let o = value(SPEC_OBSERVE);
    assert_eq!(window_hash(&o["windows"][0]), "d580262fb682175d");
    Frame::new(&o).expect("frame").verify().expect("the example's hash is its tree's");
}

#[test]
fn null_and_absent_hash_the_same_and_empty_is_kept() {
    let h = |v: Value| hash_hex(&v);
    assert_eq!(h(json!({"a": 1, "b": null})), h(json!({"a": 1})));
    assert_ne!(h(json!({"a": ""})), h(json!({})));
    assert_ne!(h(json!({"a": []})), h(json!({})));
    assert_ne!(h(json!({"a": {}})), h(json!({})));
    assert_eq!(canonical_bytes(&json!([null])), b"a\0\0\0\x01n");
}

#[test]
fn numbers_are_binary64_and_negative_zero_is_zero() {
    assert_eq!(canonical_bytes(&json!(1080)), canonical_bytes(&json!(1080.0)));
    assert_eq!(canonical_bytes(&value("-0.0")), canonical_bytes(&json!(0)));
    let mut expect = vec![b'd'];
    expect.extend(2.625f64.to_bits().to_be_bytes());
    assert_eq!(canonical_bytes(&json!(2.625)), expect);
    // The nearest binary64 to the text, which needs serde_json's float_roundtrip.
    assert_eq!(canonical_bytes(&value("0.30000001192092896"))[1..], 0.300_000_011_920_928_96f64.to_bits().to_be_bytes());
}

#[test]
fn members_sort_by_their_names_bytes() {
    let bytes = canonical_bytes(&json!({"b": true, "a": false, "B": true}));
    assert_eq!(bytes, b"o\0\0\0\x03s\0\0\0\x01Bts\0\0\0\x01afs\0\0\0\x01bt");
}

#[test]
fn only_the_listed_fields_are_hashed_and_native_is_hashed_whole() {
    let w = window(1, "app", 1, Some(node("r", "R", 0, vec![])));
    let mut extra = w.clone();
    extra["future_field"] = json!("x");
    extra["id"] = json!(99);
    extra["root"]["id"] = json!("9.9");
    extra["root"]["order"] = json!(9);
    extra["root"]["future"] = json!(1);
    assert_eq!(window_hash(&extra), window_hash(&w), "unknown fields, ids and orders aren't hashed");
    let mut native = w.clone();
    native["root"]["native"]["anything"] = json!(1);
    assert_ne!(window_hash(&native), window_hash(&w), "native is hashed whole");
    let mut moved = w.clone();
    moved["root"]["bounds"]["x"] = json!(1);
    assert_ne!(window_hash(&moved), window_hash(&w), "bounds are hashed");
}

/// #2142 4: a sender may leave `children` off a leaf (or send null); it hashes as `[]`, the tree a
/// receiver rebuilds, so the frame still verifies.
#[test]
fn a_leaf_without_children_hashes_as_an_empty_list() {
    let w = window(1, "app", 1, Some(node("r", "R", 0, vec![node("a", "A", 10, vec![])])));
    let mut bare = w.clone();
    bare["root"]["children"][0].as_object_mut().expect("leaf").remove("children");
    let mut null = w.clone();
    null["root"]["children"][0]["children"] = Value::Null;
    assert_eq!(window_hash(&bare), window_hash(&w));
    assert_eq!(window_hash(&null), window_hash(&w));
    bare["hash"] = json!(window_hash(&bare));
    Frame::new(&frame_value(1, vec![bare], Value::Null)).expect("frame").verify().expect("a leaf without children verifies");
}

/// The receiver's hash, written straight from what it holds, is the hash of the window as JSON.
#[test]
fn a_held_windows_hash_is_its_values() {
    for f in [base(), target()] {
        for (id, held) in &f.windows {
            assert_eq!(held.computed_hash(), window_hash(&held.value(*id, true)), "window {id}");
        }
    }
}

/// #2142 1: a whole frame whose window is on a display it doesn't list (or whose focus names a
/// node it doesn't hold) is refused when it arrives, as a diff that led to it would be (step 8),
/// not by every diff after it.
#[test]
fn a_whole_frame_is_checked_for_what_its_displays_and_focus_name() {
    let mut v = frame_value(1, vec![window(12, "app", 1, Some(node("r", "R", 0, vec![])))], Value::Null);
    v["displays"][0]["id"] = json!(1);
    let err = Frame::new(&v).expect("frame").verify().expect_err("window 12 on display 0, which isn't listed");
    assert!(err.contains("window 12 is on display Some(0)"), "{err}");
    let mut v = frame_value(1, vec![window(12, "app", 1, Some(node("r", "R", 0, vec![])))], json!({"window": 12, "node": "x"}));
    let err = Frame::new(&v).expect("frame").verify().expect_err("the focus names a node not held");
    assert!(err.contains("focus names node x"), "{err}");
    v["focus"] = json!({"window": 12, "node": "r"});
    Frame::new(&v).expect("frame").verify().expect("a good frame verifies");
}

/// #2142 5: what applying one diff costs on a large screen (a window of `NODES` nodes, one label
/// changed): the copy and the rehash of the changed window. Run with `--ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn applying_a_diff_to_a_large_screen() {
    const NODES: usize = 5000;
    let screen = |label: &str| {
        let rows: Vec<Value> = (0..NODES).map(|i| node(&format!("n{i}"), if i == 0 { label } else { "row" }, i as i32, vec![])).collect();
        Frame::new(&frame_value(1, vec![window(12, "app", 1, Some(node("r", "R", 0, rows)))], Value::Null)).expect("frame")
    };
    let (a, mut b) = (screen("Off"), screen("On"));
    b.head.insert("seq".into(), json!(2));
    let d = a.diff(&b);
    let rounds = 50;
    let mut times: Vec<std::time::Duration> = (0..rounds)
        .map(|_| {
            let mut f = a.clone();
            let start = std::time::Instant::now();
            f.apply(&d).expect("applies");
            start.elapsed()
        })
        .collect();
    times.sort();
    let per = times[rounds / 2];
    let held = &b.windows[&12];
    let median = |f: &dyn Fn() -> String| {
        let mut t: Vec<std::time::Duration> = (0..rounds)
            .map(|_| {
                let start = std::time::Instant::now();
                std::hint::black_box(f());
                start.elapsed()
            })
            .collect();
        t.sort();
        t[rounds / 2]
    };
    let direct = median(&|| held.computed_hash());
    let through_value = median(&|| window_hash(&held.value(0, false)));
    eprintln!("apply on {NODES} nodes: {per:?} per diff; its rehash {direct:?} (through a Value: {through_value:?}); medians of {rounds}");
}

// ---- Diffs ------------------------------------------------------------------------------------

#[test]
fn the_spec_diff_applies_to_the_spec_frame() {
    let mut f = Frame::new(&value(SPEC_OBSERVE)).expect("frame");
    f.apply(&diff_of(SPEC_DIFF)).expect("applies");
    let o = f.observe().expect("typed");
    assert_eq!((o.seq, o.captured_ns, o.device_uptime_ms, o.read_ms), (43, 918273912007311, 183669, 11));
    let field = &o.windows[0].root.as_ref().expect("root").children[0];
    assert_eq!((field.value.as_deref(), &field.native["text"]), (Some("Groceriess"), &json!("Groceriess")));
    assert_eq!(o.windows[0].hash, "67a307dec644e67d");
    assert_eq!(o.focus, Some(Focus { window: 12, node: "ffffffff0000002a".into() }), "absent focus is unchanged");
}

#[test]
fn a_diff_applied_to_its_base_gives_the_target() {
    let (a, b) = (base(), target());
    let d = a.diff(&b);
    assert_eq!(d.base_seq, 1);
    assert_eq!(d.windows.removed, [40]);
    assert_eq!(d.windows.added.len(), 1);
    assert_eq!(d.order, Some(vec![7, 12]));
    assert_eq!(d.focus, Some(None), "the focus went: null, not absent");
    let kind = |op: &Op| match op {
        Op::Add { .. } => "add",
        Op::Update { .. } => "update",
        Op::Remove { .. } => "remove",
    };
    let ops: Vec<(&str, &str)> = d.windows.changed[0].ops.iter().map(|op| (kind(op), op.key())).collect();
    assert_eq!(ops, [("update", "r"), ("update", "a"), ("add", "d"), ("remove", "b")], "one remove for the top of b's subtree");
    // Through JSON, as it travels.
    let sent: DiffFrame = serde_json::from_str(&serde_json::to_string(&d).expect("json")).expect("parse");
    assert_eq!(sent, d);
    let mut got = a.clone();
    got.apply(&sent).expect("applies");
    same(&got, &b);
    got.verify().expect("hashes");
    assert!(b.diff(&b).is_empty(), "nothing changed: an empty diff");
}

#[test]
fn moves_reparents_and_a_new_root_round_trip() {
    let a = base();
    // `c` moves from under `b` to under `a`; `b` goes; the app window's root is now `n`.
    let app = node("n", "new root", 0, vec![node("a", "A", 10, vec![node("c", "C", 30, vec![])])]);
    let kb = node("k", "keys", 2000, vec![]);
    let b = Frame::new(&frame_value(
        5,
        vec![window(40, "keyboard", 2, Some(kb)), window(12, "app", 1, Some(app))],
        json!({"window": 12, "node": "c"}),
    ))
    .expect("b");
    let d = a.diff(&b);
    assert!(d.windows.changed[0].window.as_ref().is_some_and(|w| w["root"] == json!("n")), "a root change carries `window`");
    let mut got = a.clone();
    got.apply(&d).expect("applies");
    same(&got, &b);
}

#[test]
fn a_whole_window_resent_replaces_it() {
    let a = base();
    let b = target();
    let mut d = a.diff(&b);
    // The sender's choice: the app window whole instead of ops.
    let whole = b.to_value()["windows"][1].clone();
    d.windows.changed.clear();
    d.windows.added.push(whole.as_object().expect("object").clone());
    let mut got = a.clone();
    got.apply(&d).expect("applies");
    same(&got, &b);
}

#[test]
fn an_update_leaves_out_what_its_node_leaves_out() {
    let mut a = base();
    let mut d = a.diff(&a);
    let mut n = Map::new();
    n.insert("role".into(), json!("text"));
    n.insert("child_keys".into(), json!([]));
    n.insert("future".into(), json!("kept, not hashed"));
    d.seq = 2;
    let mut after = a.clone();
    let held = after.windows.get_mut(&12).map(Arc::make_mut).expect("app");
    held.nodes.insert("a".into(), HeldNode { fields: without(&n, &["child_keys"]), child_keys: vec![] });
    d.windows.changed.push(WindowChange {
        id: 12,
        hash: held.computed_hash(),
        window: None,
        ops: vec![Op::Update { key: "a".into(), node: n }],
    });
    a.apply(&d).expect("applies");
    let node = &a.to_value()["windows"][1]["root"]["children"][0];
    assert_eq!(node.get("label"), None, "the label it left out is gone");
    assert_eq!(node["future"], json!("kept, not hashed"));
}

/// Every refusal of "Applying a diff": the frame is left as it was.
fn refused(d: &DiffFrame, why: &str) {
    let mut f = base();
    let before = f.clone();
    let err = f.apply(d).expect_err(why);
    assert!(err.contains(why), "{err} (wanted {why})");
    assert_eq!(f, before, "a refused diff changes nothing");
}

fn good() -> DiffFrame {
    base().diff(&target())
}

#[test]
fn step_1_another_epoch_or_base_is_refused() {
    refused(&DiffFrame { epoch: "e2".into(), ..good() }, "epoch e2");
    refused(&DiffFrame { base_seq: 9, ..good() }, "from read 9");
}

#[test]
fn step_2_conflicting_lists_are_refused() {
    let mut d = good();
    d.windows.removed.push(40);
    refused(&d, "window 40 is named twice");
    let mut d = good();
    d.windows.removed.push(7);
    refused(&d, "window 7 is named twice");
    let mut d = good();
    let c = d.windows.changed[0].clone();
    d.windows.changed.push(c);
    refused(&d, "window 12 is named twice");
    let mut d = good();
    d.windows.changed[0].ops.push(Op::Remove { key: "a".into() });
    refused(&d, "node a of window 12 has two ops");
}

#[test]
fn step_3_removing_a_window_not_held_is_refused() {
    let mut d = good();
    d.windows.removed = vec![40, 99];
    refused(&d, "removes window 99");
}

#[test]
fn step_4_an_added_window_must_be_a_window() {
    let mut d = good();
    d.windows.added[0].remove("id");
    refused(&d, "without an integer id");
}

#[test]
fn step_5_changing_a_window_not_held_is_refused() {
    let mut d = good();
    d.windows.changed[0].id = 99;
    refused(&d, "changes window 99");
}

#[test]
fn step_5_ops_must_match_what_the_window_has() {
    let node = |kids: Value| {
        let mut m = Map::new();
        m.insert("role".into(), json!("text"));
        m.insert("child_keys".into(), kids);
        m
    };
    let mut d = good();
    d.windows.changed[0].ops.push(Op::Add { key: "c".into(), node: node(json!([])) });
    refused(&d, "adds node c to window 12, which has it");
    let mut d = good();
    d.windows.changed[0].ops.push(Op::Update { key: "zz".into(), node: node(json!([])) });
    refused(&d, "updates node zz of window 12, which doesn't have it");
    let mut d = good();
    d.windows.changed[0].ops.push(Op::Remove { key: "zz".into() });
    refused(&d, "removes node zz of window 12, which doesn't have it");
    let mut d = good();
    d.windows.changed[0].ops.push(Op::Add { key: "e".into(), node: node(json!(5)) });
    refused(&d, "node e has no child_keys");
}

#[test]
fn step_5_the_walk_refuses_missing_nodes_two_parents_and_cycles() {
    let with_kids = |d: &mut DiffFrame, key: &str, kids: Value| {
        for op in &mut d.windows.changed[0].ops {
            if let Op::Update { key: k, node } | Op::Add { key: k, node } = op
                && k == key
            {
                node.insert("child_keys".into(), kids.clone());
            }
        }
    };
    let mut d = good();
    with_kids(&mut d, "d", json!(["ghost"]));
    refused(&d, "reaches node ghost, which it doesn't hold");
    let mut d = good();
    with_kids(&mut d, "d", json!(["a"]));
    refused(&d, "node a of window 12 is reached twice");
    let mut d = good();
    with_kids(&mut d, "d", json!(["r"]));
    refused(&d, "node r of window 12 is reached twice");
}

#[test]
fn step_5_what_the_walk_does_not_reach_goes() {
    // `b` is removed and its child `c` with it, though no op names `c`.
    let mut f = base();
    f.apply(&good()).expect("applies");
    let held = &f.windows[&12];
    assert!(!held.nodes.contains_key("b") && !held.nodes.contains_key("c"));
}

#[test]
fn step_6_a_hash_that_does_not_match_is_refused() {
    let mut d = good();
    d.windows.changed[0].hash = "0000000000000000".into();
    refused(&d, "window 12's hash after the diff");
    let mut d = good();
    d.windows.added[0].insert("hash".into(), json!("0000000000000000"));
    refused(&d, "window 7's hash after the diff");
}

#[test]
fn step_7_the_order_must_name_every_window_once() {
    let mut d = good();
    d.order = Some(vec![7]);
    refused(&d, "leaves out a window");
    let mut d = good();
    d.order = Some(vec![7, 12, 7]);
    refused(&d, "names window 7 twice");
    let mut d = good();
    d.order = Some(vec![7, 12, 40]);
    refused(&d, "names window 40, which isn't held");
    let mut d = good();
    d.order = None;
    refused(&d, "has no order");
}

#[test]
fn step_8_focus_and_displays_must_name_what_is_held() {
    let mut d = good();
    d.focus = Some(Some(Focus { window: 40, node: "k".into() }));
    refused(&d, "focus names window 40");
    let mut d = good();
    d.focus = Some(Some(Focus { window: 12, node: "b".into() }));
    refused(&d, "focus names node b of window 12");
    let mut d = good();
    d.displays =
        Some(vec![Display { id: 1, key: None, width: 1, height: 1, scale: 1.0, rotation: Some(0), insets: None, safe_area: None }]);
    refused(&d, "isn't one of the displays");
}

#[test]
fn step_9_the_frame_takes_the_reads_fields() {
    let mut f = base();
    let d = good();
    f.apply(&d).expect("applies");
    let o = f.observe().expect("typed");
    assert_eq!((o.seq, o.captured_ns, o.device_uptime_ms, o.read_ms), (2, 2000, 20, 3));
    assert_eq!(
        (o.platform.as_str(), o.device.as_str(), o.source.as_str()),
        ("android", "emulator-5554", "uiautomation"),
        "the envelope's other fields stay"
    );
    let again = f.apply(&d).expect_err("the same diff twice");
    assert!(again.contains("a diff from read 1 (to read 2) onto a frame of read 2"), "names the read it leads to as that: {again}");
}

#[test]
fn automation_rides_on_every_ios_frame_and_is_absent_on_android() {
    let ios = |seq: u64, automation: bool| {
        let mut v = frame_value(seq, vec![window(12, "app", 1, Some(node("r", "root", 0, vec![])))], Value::Null);
        v["platform"] = json!("ios");
        v["source"] = json!("axserver");
        v["automation"] = json!(automation);
        Frame::new(&v).expect("frame")
    };
    let (off, on) = (ios(1, false), ios(2, true));
    assert_eq!(off.observe().expect("typed").automation, Some(false));
    // A diff carries it even when nothing else changed, and applying it moves it.
    let d = off.diff(&on);
    assert_eq!(d.automation, Some(true));
    assert!(d.is_empty(), "automation alone isn't a change to the screen");
    let mut held = off.clone();
    held.apply(&d).expect("applies");
    assert_eq!(held.observe().expect("typed").automation, Some(true));
    // Android's frames don't have it, and its diffs don't write it.
    let android = base().diff(&target());
    assert_eq!(android.automation, None);
    assert!(!serde_json::to_value(&android).expect("json").as_object().expect("object").contains_key("automation"));
    assert!(!serde_json::to_value(base().observe().expect("typed")).expect("json").as_object().expect("object").contains_key("automation"));
}

// ---- Generated frames -------------------------------------------------------------------------

/// A xorshift64 stream: the generated tests need no dependency and replay from their seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// A tree of up to 24 nodes drawn from a pool of 30 keys, so two draws share keys that moved,
/// changed or went. Each node's parent is an earlier node, so it is a tree.
fn random_tree(rng: &mut Rng) -> Value {
    let count = 1 + rng.below(24) as usize;
    let mut keys: Vec<u64> = (0..30).collect();
    for i in (1..keys.len()).rev() {
        keys.swap(i, rng.below(i as u64 + 1) as usize);
    }
    let mut kids: Vec<Vec<usize>> = vec![Vec::new(); count];
    for i in 1..count {
        kids[rng.below(i as u64) as usize].push(i);
    }
    fn build(i: usize, keys: &[u64], kids: &[Vec<usize>], rng: &mut Rng) -> Value {
        let label = format!("L{}", rng.below(3));
        let y = rng.below(4) as i32 * 10;
        let children = kids[i].iter().map(|&k| build(k, keys, kids, rng)).collect();
        node(&format!("k{}", keys[i]), &label, y, children)
    }
    build(0, &keys, &kids, rng)
}

/// A frame of one to three windows, some of which have no tree, and a focus on the first window's root or none.
fn random_frame(rng: &mut Rng, seq: u64) -> Frame {
    let kinds = ["app", "system", "keyboard"];
    let mut ids: Vec<i64> = vec![3, 5, 8, 13];
    for i in (1..ids.len()).rev() {
        ids.swap(i, rng.below(i as u64 + 1) as usize);
    }
    let count = 1 + rng.below(3) as usize;
    let windows: Vec<Value> = ids[..count]
        .iter()
        .map(|&id| {
            let root = (rng.below(5) != 0).then(|| random_tree(rng));
            window(id, kinds[rng.below(3) as usize], rng.below(4) as i64, root)
        })
        .collect();
    let root_key = windows[0]["root"]["key"].clone();
    let focus = if rng.below(2) == 0 || root_key.is_null() { Value::Null } else { json!({ "window": ids[0], "node": root_key }) };
    Frame::new(&frame_value(seq, windows, focus)).expect("generated frame")
}

/// Where two values first differ, as a path with both sides: a failing generated round names it.
fn first_difference(path: &str, a: &Value, b: &Value) -> Option<String> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => x
            .keys()
            .chain(y.keys())
            .find_map(|k| first_difference(&format!("{path}/{k}"), x.get(k).unwrap_or(&Value::Null), y.get(k).unwrap_or(&Value::Null))),
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            x.iter().zip(y).enumerate().find_map(|(i, (p, q))| first_difference(&format!("{path}/{i}"), p, q))
        }
        _ => (a != b).then(|| format!("{path}: {a} != {b}")),
    }
}

/// Three rounds of random frames through `diff`, JSON, `apply` and `verify`, from `seed` (spread by the golden-ratio constant, as xorshift's first draws follow a small seed closely). The 60
/// rounds are twenty tests so nextest runs them in parallel: a debug build spends about 30 ms a round,
/// nearly all of it in the test's own `json!` frames and serde at opt-level 0, not in `wire`.
fn diff_round_trip_rounds(seed: u64) {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    for round in 0..3 {
        let (a, b) = (random_frame(&mut rng, 1), random_frame(&mut rng, 2));
        let d = a.diff(&b);
        // As it travels.
        let sent: DiffFrame = serde_json::from_str(&serde_json::to_string(&d).expect("json")).expect("parse");
        let mut got = a.clone();
        got.apply(&sent).unwrap_or_else(|e| panic!("seed {seed:#x} round {round}: {e}"));
        // Compare first: building a path for every key is the cost of the failure message only.
        let (got_value, want_value) = (got.to_value(), b.to_value());
        if got_value != want_value {
            let at = first_difference("", &got_value, &want_value);
            panic!("seed {seed:#x} round {round}: {at:?}");
        }
        got.verify().unwrap_or_else(|e| panic!("seed {seed:#x} round {round}: {e}"));
        assert!(b.diff(&got).is_empty(), "seed {seed:#x} round {round}: nothing left to send");
    }
}

macro_rules! diff_round_trip_tests {
    ($($name:ident => $seed:expr),* $(,)?) => {$(
        #[test]
        fn $name() {
            diff_round_trip_rounds($seed);
        }
    )*};
}

diff_round_trip_tests! {
    any_diff_applied_to_its_base_gives_the_target_0 => 1,
    any_diff_applied_to_its_base_gives_the_target_1 => 2,
    any_diff_applied_to_its_base_gives_the_target_2 => 3,
    any_diff_applied_to_its_base_gives_the_target_3 => 4,
    any_diff_applied_to_its_base_gives_the_target_4 => 5,
    any_diff_applied_to_its_base_gives_the_target_5 => 6,
    any_diff_applied_to_its_base_gives_the_target_6 => 7,
    any_diff_applied_to_its_base_gives_the_target_7 => 8,
    any_diff_applied_to_its_base_gives_the_target_8 => 9,
    any_diff_applied_to_its_base_gives_the_target_9 => 10,
    any_diff_applied_to_its_base_gives_the_target_10 => 11,
    any_diff_applied_to_its_base_gives_the_target_11 => 12,
    any_diff_applied_to_its_base_gives_the_target_12 => 13,
    any_diff_applied_to_its_base_gives_the_target_13 => 14,
    any_diff_applied_to_its_base_gives_the_target_14 => 15,
    any_diff_applied_to_its_base_gives_the_target_15 => 16,
    any_diff_applied_to_its_base_gives_the_target_16 => 17,
    any_diff_applied_to_its_base_gives_the_target_17 => 18,
    any_diff_applied_to_its_base_gives_the_target_18 => 19,
    any_diff_applied_to_its_base_gives_the_target_19 => 20,
}

#[test]
fn any_diff_is_refused_by_a_receiver_holding_another_read() {
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    for round in 0..100 {
        let (a, b) = (random_frame(&mut rng, 1), random_frame(&mut rng, 2));
        let d = a.diff(&b);
        let mut wrong = DiffFrame { base_seq: d.base_seq + 1, ..d.clone() };
        let mut held = a.clone();
        assert!(held.apply(&wrong).is_err(), "round {round}: a base_seq it doesn't hold");
        same(&held, &a);
        wrong = DiffFrame { epoch: "other".into(), ..d };
        assert!(held.apply(&wrong).is_err(), "round {round}: another epoch");
        same(&held, &a);
    }
}

// ---- window_hash writes the canonical bytes without building the hash input ----------------------

/// A small deterministic generator, so a failure names the seed.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % below
    }
}

/// A scalar or small object of the kinds a node's fields take, null included.
fn field(r: &mut Lcg) -> Value {
    match r.next(7) {
        0 => Value::Null,
        1 => json!(r.next(2) == 0),
        2 => json!(r.next(5000) as i64 - 100),
        3 => json!(-0.0),
        4 => json!(format!("s{}é", r.next(9))),
        5 => json!({"x": r.next(9), "gone": null, "a": [1, null]}),
        _ => json!([]),
    }
}

fn random_node(r: &mut Lcg, depth: u32) -> Value {
    let mut n = Map::new();
    for name in NODE_HASHED {
        match (name, r.next(6)) {
            (_, 0) => {}
            ("children", _) => {
                let kids = if depth == 0 { 0 } else { r.next(4) };
                match r.next(8) {
                    // A leaf may leave `children` out, or null; an odd value hashes as it is.
                    0 => {}
                    1 => {
                        n.insert("children".into(), Value::Null);
                    }
                    2 => {
                        n.insert("children".into(), json!("odd"));
                    }
                    _ => {
                        n.insert("children".into(), Value::Array((0..kids).map(|_| random_node(r, depth - 1)).collect()));
                    }
                }
            }
            (name, _) => {
                n.insert(name.to_owned(), field(r));
            }
        }
    }
    // Members the hash leaves out.
    n.insert("id".into(), json!("0.1"));
    n.insert("order".into(), json!(3));
    n.insert("child_keys".into(), json!(["a"]));
    n.insert("zzz".into(), json!("not hashed"));
    Value::Object(n)
}

fn random_window(r: &mut Lcg) -> Value {
    let mut w = Map::new();
    for name in WINDOW_HASHED {
        match (name, r.next(6)) {
            (_, 0) => {}
            ("root", 1) => {
                w.insert("root".into(), json!(7));
            }
            ("root", _) => {
                w.insert("root".into(), random_node(r, 3));
            }
            (name, _) => {
                w.insert(name.to_owned(), field(r));
            }
        }
    }
    w.insert("id".into(), json!(9));
    w.insert("hash".into(), json!("ignored"));
    Value::Object(w)
}

#[test]
fn window_hash_matches_the_hash_input_it_replaced_on_random_windows() {
    for seed in 0..300 {
        let w = random_window(&mut Lcg(seed));
        assert_eq!(window_hash(&w), hash_hex(&window_hash_input(&w)), "seed {seed}");
    }
    for odd in [json!(null), json!(3), json!("w"), json!([1, 2])] {
        assert_eq!(window_hash(&odd), hash_hex(&window_hash_input(&odd)));
    }
}

/// Median of `runs` timings, in milliseconds.
fn median_ms(runs: usize, mut f: impl FnMut()) -> f64 {
    let mut t: Vec<f64> = (0..runs)
        .map(|_| {
            let at = std::time::Instant::now();
            f();
            at.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    t.sort_by(f64::total_cmp);
    t[runs / 2]
}

/// A window of `n` nodes: a root and 24 children, each holding the rest in groups of 10.
fn synthetic_observation(n: usize) -> crate::ios_ax::Observation {
    use crate::ios_ax::{Observation, Window, WindowKind};
    let leaf = |i: usize| {
        let mut l = crate::A11yNode::new(crate::Role::Button);
        l.id = format!("0.{i}");
        l.label = Some(format!("Item {i}"));
        l.identifier = Some(format!("item-{i}"));
        l.bounds = Some(crate::Bounds { x: 0, y: i as i32, width: 100, height: 20 });
        l.enabled = Some(true);
        l.actions = vec!["press".into()];
        l.order = i as u32;
        l.native.insert("key".into(), json!(format!("k{i}")));
        l.native.insert("ax_id".into(), json!(i));
        l.native.insert("class".into(), json!("UIButton"));
        l.native.insert("pid".into(), json!(123));
        l.native.insert("traits".into(), json!(["button", "staticText"]));
        l
    };
    let mut root = leaf(0);
    root.children = (1..n)
        .map(leaf)
        .collect::<Vec<_>>()
        .chunks(60)
        .map(|c| {
            let mut g = leaf(0);
            g.children = c.to_vec();
            g
        })
        .collect();
    Observation {
        windows: vec![Window {
            pid: 1,
            bundle_id: Some("com.example".into()),
            kind: WindowKind::Application,
            class: None,
            bounds: None,
            focused: true,
            root,
        }],
        focus: None,
        errors: Vec::new(),
        enabled_app_accessibility: false,
        automation: None,
        voiceover: None,
        helper_ms: 1.0,
        turn: None,
        card_hits: vec![],
        scale: None,
    }
}

/// `cargo test -p simee-a11y --release -- --ignored --nocapture observe_frame_bench`
#[test]
#[ignore = "a benchmark"]
fn observe_frame_bench() {
    let o = synthetic_observation(1500);
    let screen = crate::ios_ax::Screen { scale: 3.0, width_px: 1206, height_px: 2622 };
    let read = crate::ios_wire::Read {
        device: "UDID-1",
        epoch: "00000000000000aa",
        seq: 1,
        captured_ns: 1,
        device_uptime_ms: 1,
        rotation: 0,
        rotation_error: None,
        turning: false,
        safe_area: None,
    };
    let ms = median_ms(200, || {
        std::hint::black_box(crate::ios_wire::observe_frame(&o, screen, &read));
    });
    println!("observe_frame, 1500 nodes: median of 200 runs {ms:.3} ms");
}

/// `simee observe` on an API 36 AVD (Google Play image, 720x1280), one frame per line, the
/// SystemUI windows dropped (each window's hash covers only that window): Chrome showing
/// example.com (its WebView's content in the tree, a web link), the permission controller's grant
/// dialog, Chrome's address bar being edited with Gboard up, and Location settings' footer link.
const ANDROID_API36: &str = include_str!("../testdata/a11y-observe-android-api36.jsonl");

fn android_api36() -> Vec<(Frame, ObserveFrame)> {
    ANDROID_API36
        .lines()
        .map(|line| {
            let v: Value = serde_json::from_str(line).expect("json");
            let frame = Frame::new(&v).expect("a frame");
            frame.verify().expect("every window hashes as the Java reader sent it");
            let typed = frame.observe().expect("typed");
            (frame, typed)
        })
        .collect()
}

fn find(o: &ObserveFrame, pred: impl Fn(&Node) -> bool) -> Option<(&Window, &Node)> {
    o.windows.iter().find_map(|w| w.root.as_ref()?.walk().into_iter().find(|n| pred(n)).map(|n| (w, n)))
}

/// #2431 on a device: a WebView's page is in the tree and its `<a href>` is a `link` with its URL;
/// a grant dialog's window is `alert`; the keyboard's state is read from the frame; a TextView's
/// ClickableSpan is a `native.links` entry.
#[test]
fn recorded_android_frames_show_web_links_alerts_the_keyboard_and_text_links() {
    let frames = android_api36();
    assert_eq!(frames.len(), 4);

    let (_, web) = &frames[0];
    let (_, page) = find(web, |n| n.role == Role::Web).expect("Chrome's WebView");
    assert_eq!(page.native.get("web_role"), Some(&json!("rootWebArea")));
    assert!(page.walk().iter().any(|n| n.role == Role::Text && n.label.as_deref().is_some_and(|l| l.starts_with("This domain"))));
    let (_, link) = find(web, |n| n.role == Role::Link).expect("the page's link");
    assert_eq!(link.label.as_deref(), Some("Learn more"));
    assert_eq!(link.native.get("url"), Some(&json!("https://iana.org/help/example-domains")));
    assert_eq!(link.native.get("class"), Some(&json!("android.view.View")), "a View: only its web role says link");
    assert!(link.children.iter().all(|c| c.role != Role::Link), "its label's text isn't a second link");

    let (_, grant) = &frames[1];
    assert_eq!(grant.windows.len(), 1);
    assert_eq!(grant.windows[0].kind, "alert");
    assert_eq!(grant.windows[0].app.as_deref(), Some("com.google.android.permissioncontroller"));

    let (frame, editing) = &frames[2];
    let kb = editing.keyboard.clone().expect("the client puts the keyboard in every Android frame");
    assert_eq!(kb, frame.keyboard(), "a receiver derives the same keyboard from the frame");
    let ime = editing.windows.iter().find(|w| w.kind == "keyboard").expect("Gboard's window");
    assert_eq!(
        (kb.shown, kb.window, kb.layout, kb.return_key.as_deref(), kb.return_label.as_deref()),
        (true, Some(ime.id), Some(keyboard::Layout::Text), Some("go"), Some("Go"))
    );

    let (_, settings) = &frames[3];
    let (_, footer) = find(settings, |n| n.native.contains_key("links")).expect("the footer's link");
    assert_eq!(
        footer.native["links"],
        json!([{"start": 0, "end": 34, "text": "Learn more about Location settings"}]),
        "a ClickableSpan that isn't a URLSpan has no url"
    );
    assert!(find(settings, |n| n.role == Role::Link).is_none(), "a text link is a range in its text, not a node");
}

/// #2114: the resident reader's frame read as `a11y_tree`'s tree, so `a11y_tree`, `a11y_audit` and
/// `biometric enroll` read through the reader while it holds UiAutomation.
#[test]
fn an_observe_frame_is_the_tree_a_dump_would_give() {
    let frame: Value = serde_json::from_str(include_str!("../testdata/a11y-observe-android-api36-permission.json")).expect("json");
    let frame = ObserveFrame::from_value(&frame).expect("frame");
    let tree = frame.a11y_tree(0, Some(36));
    assert_eq!((tree.role, tree.id.as_str(), tree.order), (Role::Application, "0", 0));
    assert_eq!(tree.children.len(), 1, "one window on display 0");
    assert_eq!(tree.count(), 16, "the window's 18 nodes less AutoMobile's 3 bounds-only wrappers, under the root");
    assert_eq!(tree.native["package"], "com.google.android.permissioncontroller");
    assert_eq!(tree.native["rotation"], "0");
    assert_eq!(tree.bounds, tree.children[0].bounds, "the root is the windows' union");
    let deny = crate::flatten(&tree)
        .into_iter()
        .find(|f| f.node.identifier.as_deref() == Some("com.android.permissioncontroller:id/permission_deny_button"))
        .expect("the deny button");
    assert_eq!(deny.node.label.as_deref(), Some("Don’t allow"));
    assert_eq!(deny.node.bounds, Some(Bounds { x: 98, y: 981, width: 524, height: 112 }));
    let hit = crate::hit(&tree, 360, 1037).expect("a hit");
    assert_eq!(hit.last().expect("element").identifier, deny.node.identifier, "a hit-test finds what observe shows there");
    assert!(frame.a11y_tree(1, Some(36)).children.is_empty(), "another display's windows aren't the main one's");
}

/// A frame as the server sends it: windows topmost first, each `(id, kind, app, active, focused)`
/// with a one-node root whose text is its app and whose package is `package` when given.
type W<'a> = (i64, &'a str, &'a str, bool, bool, Option<&'a str>);

fn frame_of(windows: &[W<'_>]) -> ObserveFrame {
    let windows: Vec<Value> = windows
        .iter()
        .map(|&(id, kind, app, active, focused, package)| {
            let mut native = serde_json::Map::new();
            native.insert("text".into(), json!(app));
            if let Some(p) = package {
                native.insert("package".into(), json!(p));
            }
            let root = json!({"key": format!("k{id}"), "role": "group", "bounds": {"x": 0, "y": id, "width": 10, "height": 10},
                              "native": native, "children": []});
            json!({"id": id, "kind": kind, "app": app, "bounds": {"x": 0, "y": id, "width": 10, "height": 10}, "display": 0,
                   "layer": id, "active": active, "focused": focused, "pip": false, "hash": "h", "root": root})
        })
        .collect();
    let frame = json!({
        "wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1, "device_uptime_ms": 1, "source": "uiautomation",
        "read_ms": 1, "displays": [], "focus": null, "windows": windows
    });
    ObserveFrame::from_value(&frame).expect("frame")
}

fn packages(tree: &A11yNode) -> Vec<&str> {
    tree.children.iter().map(|c| c.native["package"].as_str().expect("package")).collect()
}

/// #2114, owner decision "Match what automobile does": the server-read tree keeps every window
/// AutoMobile's `extractFromAllWindows` keeps (status bar, keyboard and overlays too), bottom
/// window first, and its root's package is AutoMobile's primary window's.
#[test]
fn the_tree_from_a_frame_with_many_windows_has_every_window_automobile_keeps() {
    let frame = frame_of(&[
        (6, "overlay", "com.bubbles", false, false, None),
        (5, "system", "com.android.systemui", false, false, None),
        (4, "system", "com.android.systemui", false, false, Some("com.android.systemui")),
        (3, "keyboard", "com.google.android.inputmethod.latin", false, false, None),
        (2, "app", "com.example", true, true, None),
        (1, "app", "com.launcher", false, false, None),
    ]);
    let tree = frame.a11y_tree(0, Some(36));
    assert_eq!(
        packages(&tree),
        [
            "com.launcher",
            "com.example",
            "com.google.android.inputmethod.latin",
            "com.android.systemui",
            "com.android.systemui",
            "com.bubbles"
        ],
        "every window, by layer: a window root stays whatever it holds (API 30+)"
    );
    assert_eq!(tree.native["package"], "com.example", "the focused app window; a root without a package takes its window's app");
    assert!(!tree.native.contains_key("rotation"), "no display listed");
    // A dialog in its own focused application window: the primary window, the app under it stays.
    let frame = frame_of(&[
        (5, "system", "com.android.systemui", false, false, None),
        (3, "alert", "com.google.android.permissioncontroller", true, true, None),
        (2, "app", "com.example", false, false, None),
    ]);
    let tree = frame.a11y_tree(0, Some(36));
    assert_eq!(packages(&tree), ["com.example", "com.google.android.permissioncontroller", "com.android.systemui"]);
    assert_eq!(tree.native["package"], "com.google.android.permissioncontroller");
    // The keyboard has focus: the active app under it, else the topmost app.
    let frame = frame_of(&[(3, "keyboard", "com.ime", false, true, Some("com.ime")), (2, "app", "com.example", true, false, None)]);
    assert_eq!(frame.a11y_tree(0, Some(36)).native["package"], "com.example");
    let frame = frame_of(&[
        (3, "keyboard", "com.ime", false, true, Some("com.ime")),
        (2, "app", "com.top", false, false, None),
        (1, "app", "com.bottom", false, false, None),
    ]);
    assert_eq!(frame.a11y_tree(0, Some(36)).native["package"], "com.top");
    // A system window with focus: the active window's package.
    let frame = frame_of(&[(5, "system", "com.android.systemui", true, true, None), (2, "app", "com.example", false, false, None)]);
    assert_eq!(frame.a11y_tree(0, Some(36)).native["package"], "com.android.systemui");
    // A window whose root holds nothing AutoMobile keeps is left out.
    let mut frame = frame_of(&[(5, "system", "com.android.systemui", false, false, None), (2, "app", "com.example", true, true, None)]);
    frame.windows[0].root.as_mut().expect("root").native.remove("text");
    assert_eq!(packages(&frame.a11y_tree(0, Some(36))), ["com.example"]);
}

/// #2114: the recorded API 36 frames through AutoMobile's rules. Chrome's address bar with Gboard
/// up: the keyboard window comes last and covers none of Chrome's nodes (a keyboard never occludes).
#[test]
fn recorded_frames_keep_what_automobiles_rules_keep() {
    let kept: Vec<(usize, usize, usize)> = android_api36()
        .iter()
        .map(|(_, frame)| {
            let tree = frame.a11y_tree(0, Some(36));
            let raw = frame.windows.iter().filter(|w| w.display == 0).filter_map(|w| w.root.as_ref()).map(|r| r.walk().len()).sum();
            (tree.children.len(), raw, tree.count() - 1)
        })
        .collect();
    // (windows, the frame's nodes, the nodes kept): the bounds-only wrappers go.
    assert_eq!(kept, [(1, 46, 30), (1, 18, 15), (2, 196, 156), (1, 46, 30)]);
    let (_, editing) = &android_api36()[2];
    let tree = editing.a11y_tree(0, Some(36));
    let ime = editing.windows.iter().find(|w| w.kind == "keyboard").expect("Gboard");
    assert_eq!(tree.children[1].native["package"], json!(ime.app), "the keyboard, the top window, last");
    assert_eq!(tree.native["package"], "com.android.chrome", "the app under the focused keyboard");
}

/// #2114 review: Gboard's window root overstates its window (y 48..1280 against a window of
/// y 674..1280). Clipped to its window, the keyboard answers a hit only over the keyboard, and
/// Chrome's page answers above it: the topmost window at the pixel, as drawn.
#[test]
fn with_the_keyboard_up_a_hit_over_the_app_finds_the_app() {
    let (_, editing) = &android_api36()[2];
    let ime = editing.windows.iter().find(|w| w.kind == "keyboard").expect("Gboard");
    let raw = ime.root.as_ref().expect("root").bounds.expect("a box");
    assert!(raw.y < ime.bounds.y, "the recorded root overstates its window: {raw:?} against {:?}", ime.bounds);
    let tree = editing.a11y_tree(0, Some(36));
    let keyboard = tree.children.iter().find(|w| crate::is_keyboard_window(w)).expect("the keyboard's window");
    assert_eq!(keyboard.bounds, Some(ime.bounds), "the root is clipped to its window");
    for n in crate::flatten(keyboard) {
        let b = n.node.bounds.expect("a box");
        assert!(b.area() == 0 || ime.bounds.intersection(&b) == b, "{} lies outside the keyboard: {b:?}", n.node.id);
    }
    let package = |path: &[&A11yNode]| {
        path.iter().rev().find_map(|n| n.native.get("package").and_then(Value::as_str).map(str::to_owned)).expect("a window's package")
    };
    for y in [300, 600] {
        let path = crate::hit(&tree, 360, y).expect("a hit");
        assert_eq!(package(&path), "com.android.chrome", "a pixel of Chrome's page at y {y}");
    }
    let path = crate::hit(&tree, 360, 1100).expect("a hit");
    assert_eq!(package(&path), "com.google.android.inputmethod.latin", "over the keys, the keyboard is on top");
    assert_eq!(tree.children.iter().map(|w| w.native["window_kind"].as_str().expect("kind")).collect::<Vec<_>>(), ["app", "keyboard"]);
}

/// #2114 review: below API 30 a window whose top-level nodes are wrapped under one bare node, or
/// whose root gave way to its only child, still names its window's app and kind.
#[test]
fn below_api_30_a_wrapped_window_root_keeps_its_package() {
    let mut frame = frame_of(&[(2, "app", "com.example", true, true, None)]);
    let root = frame.windows[0].root.as_mut().expect("root");
    root.native.remove("text");
    let leaf = |key: &str, y: i32| -> Node {
        serde_json::from_value(json!({"key": key, "role": "text", "bounds": {"x": 0, "y": y, "width": 10, "height": 5},
                                      "native": {"text": key}, "children": []}))
        .expect("node")
    };
    root.children = vec![leaf("a", 2), leaf("b", 7)];
    let tree = frame.a11y_tree(0, Some(29));
    assert_eq!(tree.children.len(), 1);
    let window = &tree.children[0];
    assert_eq!((window.role, window.children.len()), (Role::Group, 2), "the bare wrapper over the two kept nodes");
    assert_eq!((window.native["package"].as_str(), window.native["window_kind"].as_str()), (Some("com.example"), Some("app")));
    assert_eq!(tree.native["package"], "com.example");
    let mut narrowed = tree.clone();
    crate::retain_package(&mut narrowed, "com.example").expect("`app` finds the window");
}

/// #2114 review: AutoMobile's snapshot budget, 10 000 nodes and depth 100 for one read; a read that
/// stops short says why on the root.
#[test]
fn a_read_past_automobiles_budget_stops_and_says_why() {
    let mut frame = frame_of(&[(2, "app", "com.example", true, true, None)]);
    let deep = (0..150).fold(None::<Value>, |child, i| {
        Some(json!({"key": format!("d{i}"), "role": "text", "bounds": {"x": 0, "y": 0, "width": 10, "height": 10},
                    "native": {"text": format!("d{i}")}, "children": child.into_iter().collect::<Vec<_>>()}))
    });
    let deep: Node = serde_json::from_value(deep.expect("a chain")).expect("node");
    frame.windows[0].root.as_mut().expect("root").children = vec![deep];
    let tree = frame.a11y_tree(0, Some(36));
    assert_eq!(tree.count(), 1 + 101, "the window root (depth 0) and nodes down to depth 100");
    assert_eq!(tree.native["truncation"], json!(["max_depth"]));
    let whole = frame_of(&[(2, "app", "com.example", true, true, None)]).a11y_tree(0, Some(36));
    assert!(!whole.native.contains_key("truncation"), "a read within the budget says nothing");
}

/// A chain of `depth` nodes, each the only child of the one above, as a window's root.
fn chain(depth: usize) -> Value {
    (0..depth).rev().fold(None::<Value>, |child, i| {
        Some(json!({"key": format!("d{i}"), "id": "0", "role": "group", "order": i, "bounds": {"x": 0, "y": 0, "width": 10, "height": 10},
                    "native": {"text": format!("d{i}")}, "children": child.into_iter().collect::<Vec<_>>()}))
    })
    .expect("a chain")
}

/// #4463: the reader sends nodes down to depth 100; the parser behind `Message::parse` takes that
/// (serde_json's own limit is 128 levels, about 60 nodes), and a body nested past the receiver's
/// bound is refused whole, not parsed.
#[test]
fn a_frame_one_hundred_levels_deep_parses_and_one_far_deeper_is_refused() {
    let hundred = frame_value(1, vec![window(2, "app", 0, Some(chain(101)))], json!(null));
    let body = serde_json::to_vec(&hundred).expect("json");
    let Message::Observe(v) = Message::parse(&body).expect("101 nodes (depth 0 to 100) parse") else { panic!("not an observe frame") };
    let typed = ObserveFrame::from_value(&v).expect("typed");
    assert_eq!(typed.a11y_tree(0, Some(36)).count(), 1 + 101, "the application root and every node");
    let far = frame_value(1, vec![window(2, "app", 0, Some(chain(400)))], json!(null));
    let err = Message::parse(&serde_json::to_vec(&far).expect("json")).expect_err("past the bound");
    assert!(err.contains("nested"), "{err}");
    // A string holding brackets and quotes doesn't count as nesting.
    let tricky = frame_value(
        1,
        vec![window(2, "app", 0, Some(json!({"key": "k", "role": "text", "native": {"text": "[[[[{{{{\\\"]]]]"}, "children": []})))],
        json!(null),
    );
    assert!(Message::parse(&serde_json::to_vec(&tricky).expect("json")).is_ok());
}

/// #4463: each window says why the reader left part of it out, and the tree's root says it for the
/// whole read (the reader's reasons with the host's own budget's).
#[test]
fn a_windows_truncation_reasons_reach_the_trees_root() {
    let mut frame = frame_of(&[(2, "app", "com.example", true, true, None), (3, "keyboard", "ime", false, false, None)]);
    assert!(frame.windows.iter().all(|w| w.truncation.is_empty()));
    assert!(!frame.a11y_tree(0, Some(36)).native.contains_key("truncation"), "a whole read says nothing");
    frame.windows[0].truncation = vec!["max_children".into(), "root_timeout".into()];
    frame.windows[1].truncation = vec!["root_timeout".into()];
    assert_eq!(frame.a11y_tree(0, Some(36)).native["truncation"], json!(["max_children", "root_timeout"]));
    let value = serde_json::to_value(&frame).expect("json");
    assert_eq!(value["windows"][0]["truncation"], json!(["max_children", "root_timeout"]), "sent with the window");
    assert!(value["windows"][1].get("truncation").is_some());
    let clean = serde_json::to_value(frame_of(&[(2, "app", "com.example", true, true, None)])).expect("json");
    assert!(clean["windows"][0].get("truncation").is_none(), "an untruncated window sends none");
}

/// #5138: a keyboard whose window came without its tree still covers what is under it.
#[test]
fn the_layers_hold_a_window_without_a_tree_too() {
    let line = include_str!("../testdata/a11y-observe-android-api36.jsonl").lines().nth(2).expect("the editing frame");
    let mut frame: ObserveFrame = ObserveFrame::from_value(&serde_json::from_str(line).expect("json")).expect("frame");
    let (tree, layers) = frame.a11y_layers(0, Some(36));
    assert_eq!(tree, frame.a11y_tree(0, Some(36)));
    let keyboard = |layers: &[crate::Layer]| layers.iter().find(|l| l.kind == "keyboard").cloned().expect("Gboard's window");
    let child = keyboard(&layers).child.expect("its tree");
    assert!(crate::is_keyboard_window(&tree.children[child]));
    frame.windows.iter_mut().filter(|w| w.kind == "keyboard").for_each(|w| w.root = None);
    let (tree, bare) = frame.a11y_layers(0, Some(36));
    assert_eq!((keyboard(&bare).child, keyboard(&bare).bounds, bare.len()), (None, keyboard(&layers).bounds, layers.len()));
    assert_eq!(bare.iter().filter(|l| l.child.is_some()).count(), tree.children.len());
}
