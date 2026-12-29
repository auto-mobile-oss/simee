use std::net::TcpListener;
use std::thread;

use sim_a11y::wire::encode_frame;

use super::*;

/// An observe frame as the server writes it (no `device`, no `captured_ns`): one app window whose
/// root holds a text node reading `text`, its hash computed.
fn observe_value(seq: u64, text: &str) -> Value {
    let node = |key: &str, role: &str, label: Option<&str>, children: Vec<Value>| {
        json!({
            "key": key, "role": role, "label": label, "bounds": { "x": 0, "y": 0, "width": 500, "height": 100 },
            "enabled": true, "focusable": false, "focused": false, "selected": false, "heading": false, "actions": [],
            "native": { "flags": ["enabled", "visible_to_user"], "text": label, "class": "android.widget.TextView", "package": "com.example" },
            "children": children
        })
    };
    let mut w = json!({
        "id": 5, "kind": "app", "app": "com.example", "bounds": { "x": 0, "y": 0, "width": 1080, "height": 2400 },
        "display": 0, "layer": 1, "active": true, "focused": true, "title": "Main", "pip": false,
        "root": node("r", "group", None, vec![node("t", "text", Some(text), vec![])])
    });
    w["hash"] = json!(wire::window_hash(&w));
    json!({
        "wire": 1, "frame": "observe", "platform": "android", "source": "uiautomation", "epoch": "e1", "seq": seq,
        "device_uptime_ms": 1000 + seq, "read_ms": 4,
        "displays": [{ "id": 0, "width": 1080, "height": 2400, "scale": 2.625, "rotation": 0 }],
        "focus": null, "windows": [w]
    })
}

fn observe(seq: u64, text: &str) -> String {
    observe_value(seq, text).to_string()
}

/// The diff frame from read `base` showing `from` to read `seq` showing `to`.
fn diff(base: u64, seq: u64, from: &str, to: &str) -> String {
    let a = Frame::new(&observe_value(base, from)).expect("a");
    let b = Frame::new(&observe_value(seq, to)).expect("b");
    serde_json::to_string(&a.diff(&b)).expect("json")
}

fn text_of(frame: &Frame) -> Option<String> {
    let o = frame.observe().expect("typed");
    o.windows[0].root.as_ref().expect("root").children[0].label.clone()
}

fn seq_of(update: &Update) -> (u64, u64) {
    match update {
        Update::Diff(d) => (d.base_seq, d.seq),
        Update::Reset(o) => (0, o.seq),
        Update::Event(e) => panic!("an event, not a frame: {e:?}"),
    }
}

/// A server on a local port that answers each request op with the frames `answer` gives.
fn fake_server(answer: impl Fn(&str) -> Vec<String> + Send + 'static) -> TcpStream {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let addr = listener.local_addr().expect("addr");
    thread::spawn(move || {
        let (mut conn, _) = listener.accept().expect("accept");
        let mut reader = FrameReader::new();
        let mut buf = [0u8; 4096];
        loop {
            while let Ok(Some(body)) = reader.next_frame() {
                let request: Value = serde_json::from_slice(&body).unwrap_or_default();
                for frame in answer(request["op"].as_str().unwrap_or_default()) {
                    if frame == "CLOSE" {
                        return;
                    }
                    conn.write_all(&encode_frame(frame.as_bytes()).expect("frame")).expect("write");
                }
            }
            match conn.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => reader.push(&buf[..n]),
            }
        }
    });
    TcpStream::connect(addr).expect("connect")
}

#[test]
fn observe_returns_the_frame_stamped_and_skips_stray_frames() {
    let stream = fake_server(|op| match op {
        "observe" => vec![r#"{"t":"pong","up":1}"#.into(), observe(1, "Off")],
        _ => vec![],
    });
    let mut client = UiClient::new(stream).expect("client");
    client.device = "emulator-5554".into();
    let before = sim_hostclock::mono_ns();
    let o = client.observe().expect("observe");
    assert_eq!((o.wire, o.seq, o.epoch.as_str(), o.source.as_str()), (1, 1, "e1", "uiautomation"));
    assert_eq!(o.device, "emulator-5554", "the host stamps the device");
    assert!(o.captured_ns >= before && o.captured_ns <= sim_hostclock::mono_ns(), "and when it received the frame");
    assert_eq!(o.windows[0].app.as_deref(), Some("com.example"));
    assert_eq!(o.windows[0].root.as_ref().expect("root").children[0].label.as_deref(), Some("Off"));
}

#[test]
fn a_refusal_is_the_servers_reason() {
    let stream = fake_server(|_| {
        vec![r#"{"t":"error","code":"busy","msg":"another UiAutomation client holds the device's accessibility connection"}"#.into()]
    });
    let err = UiClient::new(stream).expect("client").observe().expect_err("busy");
    assert!(err.contains("(busy)") && err.contains("another UiAutomation client"), "{err}");
}

#[test]
fn a_closed_connection_says_so() {
    let stream = fake_server(|_| vec!["CLOSE".into()]);
    let err = UiClient::new(stream).expect("client").observe().expect_err("closed");
    assert!(err.contains("closed the connection"), "{err}");
}

const PONG: &str = r#"{"t":"pong","up":1}"#;

/// #4470: the question names the frame, and the answer says whether it is still the screen; a stray
/// frame is skipped, and a server that doesn't know the op (an older build) refuses in its own words.
#[test]
fn a_frame_question_is_answered_with_whether_the_frame_is_current() {
    let stream = fake_server(|op| match op {
        "frame" => vec![PONG.into(), r#"{"t":"frame","current":false,"epoch":"e1","seq":9}"#.into()],
        _ => vec![],
    });
    let mut client = UiClient::new(stream).expect("client");
    let answer = client.frame_current("e1", 4).expect("answer");
    assert_eq!((answer.current, answer.epoch.as_str(), answer.seq), (false, "e1", 9));
    let stream = fake_server(|_| vec![r#"{"t":"error","code":"bad_request","msg":"unknown op `frame`"}"#.into()]);
    let err = UiClient::new(stream).expect("client").frame_current("e1", 4).expect_err("an older server");
    assert!(err.contains("(bad_request)") && err.contains("unknown op"), "{err}");
}

#[test]
fn an_action_answers_whether_the_framework_accepted_it() {
    use sim_a11y::act::{Act, Acted, Global};
    let stream = fake_server(|op| match op {
        "ping" => vec![PONG.into()],
        "act" => vec![r#"{"t":"unwatched"}"#.into(), r#"{"t":"acted","accepted":true,"offered":true}"#.into()],
        _ => vec![],
    });
    let mut client = UiClient::new(stream).expect("client");
    let click = Act::new(3, "ffffffff0000002a", "click", &Value::Null).expect("click");
    assert_eq!(client.act(&click), Ok(Acted { accepted: true, offered: Some(true), held: None }), "a stray frame is skipped");
    let stream = fake_server(|op| match op {
        "ping" => vec![PONG.into()],
        "global" => vec![r#"{"t":"acted","accepted":false}"#.into()],
        _ => vec![],
    });
    let mut client = UiClient::new(stream).expect("client");
    let back = Global::new("back").expect("back");
    assert_eq!(client.global(&back), Ok(Acted { accepted: false, offered: None, held: None }));
}

#[test]
fn a_stale_key_is_the_servers_refusal_and_a_closed_server_is_not_sent() {
    use sim_a11y::act::Act;
    let stream = fake_server(|op| match op {
        "ping" => vec![PONG.into()],
        _ => vec![r#"{"t":"error","code":"stale","msg":"window 3 has no node `k` now"}"#.into()],
    });
    let click = Act::new(3, "k", "click", &Value::Null).expect("click");
    let err = UiClient::new(stream).expect("client").act(&click).expect_err("stale");
    assert!(err.contains("(stale)") && err.contains("no node `k`"), "{err}");
    // Gone before the ping is answered: the action was never written.
    let stream = fake_server(|_| vec!["CLOSE".into()]);
    let err = UiClient::new(stream).expect("client").act(&click).expect_err("closed");
    assert!(err.starts_with(NOT_SENT), "{err}");
}

/// #2210's review: a server that reads the action and then closes may have performed it (another
/// client's `observe_stop`, a restart, a crash before its answer), so the close is ambiguous and
/// never `not sent`: the caller doesn't send it again.
#[test]
fn a_close_after_the_action_is_read_may_have_run_and_is_not_retryable() {
    use sim_a11y::act::Act;
    let acts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = acts.clone();
    let stream = fake_server(move |op| match op {
        "ping" => vec![PONG.into()],
        "act" => {
            seen.fetch_add(1, Ordering::SeqCst);
            vec!["CLOSE".into()]
        }
        _ => vec![],
    });
    let click = Act::new(3, "k", "click", &Value::Null).expect("click");
    let err = UiClient::new(stream).expect("client").act(&click).expect_err("closed after the act");
    assert!(err.starts_with(MAY_HAVE_RUN) && !err.starts_with(NOT_SENT), "{err}");
    assert!(err.contains("closed the connection"), "{err}");
    assert_eq!(acts.load(Ordering::SeqCst), 1, "the server read the action once");
}

#[test]
fn an_expect_guard_goes_to_the_server_with_the_action() {
    use sim_a11y::act::Act;
    let stream = fake_server(|op| match op {
        "ping" => vec![PONG.into()],
        _ => vec![r#"{"t":"error","code":"stale","msg":"node `k` of window 3 no longer matches `expect`"}"#.into()],
    });
    let click = Act::new(3, "k", "click", &Value::Null).expect("click").expecting(&json!({"label": "Battery"})).expect("expect");
    assert_eq!(click.request()["expect"], json!({"label": "Battery"}));
    let err = UiClient::new(stream).expect("client").act(&click).expect_err("mismatch");
    assert!(err.contains("(stale)"), "{err}");
}

#[test]
fn the_server_knows_every_action_the_client_sends() {
    // The Rust table checks names; the server resolves them through its own `ACTIONS` table.
    for (name, _) in sim_a11y::act::NODE_ACTIONS {
        assert!(SOURCE.contains(&format!("\"{name}\")")), "SimeeUi.java has no action `{name}`");
    }
    for kind in ["\"chars\"", "\"string\"", "\"int\"", "\"float\"", "\"bool\""] {
        assert!(SOURCE.contains(&format!("case {kind}:")), "SimeeUi.java puts no {kind} bundle entry");
    }
}

#[test]
fn watch_starts_from_a_frame_and_applies_each_diff() {
    let stream = fake_server(|op| match op {
        "watch" => vec![observe(1, "Off"), diff(1, 2, "Off", "On")],
        "unwatch" => vec![r#"{"t":"unwatched"}"#.into()],
        "release" => vec![r#"{"t":"released"}"#.into(), "CLOSE".into()],
        _ => vec![],
    });
    let mut watch = UiClient::new(stream).expect("client").watch().expect("watch");
    assert_eq!(watch.frame().seq(), 1);
    let update = watch.next(Duration::from_secs(5)).expect("next").expect("a diff");
    assert!(matches!(&update, Update::Diff(d) if d.captured_ns > 0), "stamped on receipt: {update:?}");
    assert_eq!(seq_of(&update), (1, 2));
    assert_eq!(text_of(watch.frame()).as_deref(), Some("On"));
    watch.frame().verify().expect("the hash after the diff is the server's");
    assert_eq!(watch.next(Duration::from_millis(50)).expect("quiet"), None, "nothing more changed");
    let mut client = watch.stop().expect("unwatch");
    client.release().expect("release");
}

/// #4469: the server sends the windows and the last window-state event; the host puts the primary
/// window, the accessibility focus and the foreground activity in the frame, and in each diff that
/// changes one.
#[test]
fn the_host_adds_the_primary_window_focus_and_foreground_activity_to_frames_and_diffs() {
    let stream = fake_server(|op| if op == "observe" { vec![observe(1, "Off")] } else { vec![] });
    let mut client = UiClient::new(stream).expect("client");
    let frame = client.observe_value().expect("observe");
    assert_eq!(frame["primary_window"], json!({"window": 5, "app": "com.example"}));
    assert_eq!((frame["a11y_focus"].clone(), frame["foreground_activity"].clone()), (Value::Null, Value::Null), "none yet");
    let stream = fake_server({
        let focused = {
            let mut f = observe_value(2, "Off");
            f["windows"][0]["root"]["children"][0]["native"]["flags"] = json!(["enabled", "accessibility_focused"]);
            f["window_state"] = json!({"package": "com.example", "class": "com.example.MainActivity"});
            f
        };
        move |op| match op {
            "watch" => {
                let (from, to) = (Frame::new(&observe_value(1, "Off")).expect("a"), Frame::new(&focused).expect("b"));
                vec![observe(1, "Off"), serde_json::to_string(&from.diff(&to)).expect("json")]
            }
            _ => vec![],
        }
    });
    let mut watch = UiClient::new(stream).expect("client").watch().expect("watch");
    let Some(Update::Diff(d)) = watch.next(Duration::from_secs(5)).expect("next") else { panic!("a diff") };
    assert_eq!(d.a11y_focus, Some(Some(wire::Focus { window: 5, node: "t".into() })));
    assert_eq!(d.foreground_activity, Some(Some("com.example/.MainActivity".into())));
    assert_eq!(d.primary_window, None, "the same window stays in front");
    assert_eq!(watch.frame().foreground_activity().as_deref(), Some("com.example/.MainActivity"));
}

/// With TalkBack on, the node with accessibility focus goes when its screen does. The device's
/// diff doesn't say the host's `a11y_focus` changed, and a diff that removes the node it names must
/// still apply: the watch goes on, and the diff says the focus is gone.
#[test]
fn a_diff_that_removes_the_node_with_accessibility_focus_applies_and_clears_it() {
    let rehash = |mut f: Value| {
        f["windows"][0]["hash"] = Value::Null;
        f["windows"][0]["hash"] = json!(wire::window_hash(&f["windows"][0]));
        f
    };
    let mut focused = observe_value(1, "Off");
    focused["windows"][0]["root"]["children"][0]["native"]["flags"] = json!(["enabled", "accessibility_focused"]);
    let focused = rehash(focused);
    let mut left = observe_value(2, "Off");
    left["windows"][0]["root"]["children"] = json!([]);
    let left = rehash(left);
    let (from, to) = (Frame::new(&focused).expect("a"), Frame::new(&left).expect("b"));
    let removal = serde_json::to_string(&from.diff(&to)).expect("json");
    let stream = fake_server(move |op| if op == "watch" { vec![focused.to_string(), removal.clone()] } else { vec![] });
    let mut watch = UiClient::new(stream).expect("client").watch().expect("watch");
    assert_eq!(watch.frame().a11y_focus(), Some(wire::Focus { window: 5, node: "t".into() }));
    let Some(Update::Diff(d)) = watch.next(Duration::from_secs(5)).expect("the diff applies, the watch doesn't fail") else {
        panic!("a diff")
    };
    assert_eq!(d.a11y_focus, Some(None), "no node has accessibility focus now");
    assert_eq!(watch.frame().a11y_focus(), None);
    watch.frame().verify().expect("the frame holds together after it");
}

#[test]
fn a_watch_gives_transient_ui_events_between_its_diffs() {
    let toast = r#"{"t":"event","type":"notification_state_changed","package":"com.example","class":"android.widget.Toast","text":["Saved"],"uptime_ms":4242}"#;
    let clicked = r#"{"t":"event","type":"view_clicked","text":["OK"]}"#;
    let stream = fake_server(move |op| match op {
        "watch" => vec![observe(1, "Off"), clicked.into(), toast.into(), diff(1, 2, "Off", "On")],
        _ => vec![],
    });
    let mut watch = UiClient::new(stream).expect("client").watch().expect("watch");
    let first = watch.next(Duration::from_secs(5)).expect("next").expect("the toast");
    let Update::Event(e) = first else { panic!("the toast first (a click isn't transient UI): {first:?}") };
    assert_eq!((e.kind, e.text.as_deref(), e.device_uptime_ms), (sim_core::ui_events::Kind::Toast, Some("Saved"), Some(4242)));
    assert!(e.captured_ns > 0, "stamped on receipt");
    assert_eq!(watch.frame().seq(), 1, "an event changes no frame");
    let next = watch.next(Duration::from_secs(5)).expect("next").expect("the diff");
    assert_eq!(seq_of(&next), (1, 2));
}

/// The bug a second watcher caused (#2124's review): the server moved its base to a new frame
/// without telling the watchers it had, so the next diff named a frame this watch never saw. The
/// watch now sends `watch` again, skips diffs until the whole frame and carries on from there.
#[test]
fn a_watch_survives_a_diff_from_a_frame_it_never_saw() {
    let watches = std::sync::atomic::AtomicUsize::new(0);
    let stream = fake_server(move |op| match op {
        "watch" if watches.fetch_add(1, Ordering::SeqCst) == 0 => {
            // Watcher B joined on a still screen: the base moved to 2 silently, and a change makes 3.
            vec![observe(1, "Off"), diff(2, 3, "Off", "On"), diff(3, 4, "On", "Off")]
        }
        // The resync: a diff already in flight, then the whole screen, then the next change.
        "watch" => vec![diff(4, 5, "Off", "On"), observe(5, "On"), diff(5, 6, "On", "Off")],
        _ => vec![],
    });
    let mut watch = UiClient::new(stream).expect("client").watch().expect("watch");
    let resynced = watch.next(Duration::from_secs(5)).expect("resync").expect("the whole frame");
    assert!(matches!(&resynced, Update::Reset(o) if o.seq == 5), "a reset to the server's frame: {resynced:?}");
    assert_eq!(watch.frame().seq(), 5);
    assert_eq!(text_of(watch.frame()).as_deref(), Some("On"));
    let next = watch.next(Duration::from_secs(5)).expect("next").expect("a diff");
    assert_eq!(seq_of(&next), (5, 6));
}

/// #2130 C: a resync on an unchanged screen resends the read the watch already holds. That isn't a
/// change, so `next` keeps waiting (and says nothing changed), the frame taking the resent
/// uptime; a long-poll built on it doesn't wake for it.
#[test]
fn a_resync_to_the_read_held_is_not_a_change() {
    let stale = diff(8, 9, "Off", "On");
    let mut resent = observe_value(1, "Off");
    resent["device_uptime_ms"] = json!(5000);
    let resent = resent.to_string();
    let watches = std::sync::atomic::AtomicUsize::new(0);
    let stream = fake_server(move |op| match op {
        "watch" if watches.fetch_add(1, Ordering::SeqCst) == 0 => vec![observe(1, "Off"), stale.clone()],
        "watch" => vec![resent.clone()],
        _ => vec![],
    });
    let mut watch = UiClient::new(stream).expect("client").watch().expect("watch");
    assert_eq!(watch.next(Duration::from_millis(300)).expect("the miss resyncs"), None, "the same read: nothing changed");
    let o = watch.frame().observe().expect("typed");
    assert_eq!((o.seq, o.device_uptime_ms), (1, 5000), "the read held, as of the resend");
}

#[test]
fn a_diff_that_misses_right_after_a_resync_fails_the_watch() {
    let stale = diff(8, 9, "Off", "On");
    let stream = fake_server(move |op| if op == "watch" { vec![observe(1, "Off"), stale.clone()] } else { vec![] });
    let mut watch = UiClient::new(stream).expect("client").watch().expect("watch");
    let err = watch.next(Duration::from_secs(5)).expect_err("a miss, a resync to the same read, and a second miss");
    assert!(err.contains("from read 8") && err.contains("right after a resync"), "{err}");
}

/// #2142 1: a whole frame with a window on a display it doesn't list can't be watched, and says
/// why, instead of every diff after it being refused.
#[test]
fn a_whole_frame_with_a_window_on_no_listed_display_cannot_be_watched() {
    let mut v = observe_value(1, "Off");
    v["displays"][0]["id"] = json!(1);
    let bad = v.to_string();
    let stream = fake_server(move |op| if op == "watch" { vec![bad.clone()] } else { vec![] });
    let err = UiClient::new(stream).expect("client").watch().expect_err("window 5 is on display 0");
    assert!(err.contains("window 5 is on display Some(0), which isn't one of the displays"), "{err}");
}

/// A client that fell behind gets the whole screen from the server on its own (its queued diffs
/// were dropped): the watch takes it as a reset.
#[test]
fn a_whole_frame_mid_watch_resets_the_frame() {
    let stream =
        fake_server(move |op| if op == "watch" { vec![observe(1, "Off"), observe(9, "On"), diff(9, 10, "On", "Off")] } else { vec![] });
    let mut watch = UiClient::new(stream).expect("client").watch().expect("watch");
    let reset = watch.next(Duration::from_secs(5)).expect("reset").expect("a reset");
    assert_eq!(seq_of(&reset), (0, 9));
    assert_eq!(text_of(watch.frame()).as_deref(), Some("On"));
    assert_eq!(seq_of(&watch.next(Duration::from_secs(5)).expect("next").expect("a diff")), (9, 10));
}

/// A diff whose hash isn't the tree it leads to is refused (step 6) and resyncs, like any other.
#[test]
fn a_diff_with_a_wrong_hash_resyncs() {
    let tampered = diff(1, 2, "Off", "On")
        .replace(&observe_value(2, "On")["windows"][0]["hash"].as_str().expect("hash").to_owned(), "0000000000000000");
    let watches = std::sync::atomic::AtomicUsize::new(0);
    let stream = fake_server(move |op| match op {
        "watch" if watches.fetch_add(1, Ordering::SeqCst) == 0 => vec![observe(1, "Off"), tampered.clone()],
        "watch" => vec![observe(2, "On")],
        _ => vec![],
    });
    let mut watch = UiClient::new(stream).expect("client").watch().expect("watch");
    let update = watch.next(Duration::from_secs(5)).expect("resync").expect("the whole frame");
    assert_eq!(seq_of(&update), (0, 2), "refused, then the server's frame: {update:?}");
    assert_eq!(text_of(watch.frame()).as_deref(), Some("On"));
}

#[test]
fn a_frame_whose_hash_is_not_its_tree_cannot_be_watched() {
    let bad =
        observe(1, "Off").replace(&observe_value(1, "Off")["windows"][0]["hash"].as_str().expect("hash").to_owned(), "0000000000000000");
    let stream = fake_server(move |op| if op == "watch" { vec![bad.clone()] } else { vec![] });
    let err = UiClient::new(stream).expect("client").watch().expect_err("a bad hash");
    assert!(err.contains("doesn't hash as sent") && err.contains("window 5"), "{err}");
}

/// #2142 2: the deepest tree the server reads (`MAX_DEPTH` levels below the root, each node with
/// `native.range`, its deepest member) parses here, whole in an observe frame and as a window a
/// diff adds, within serde_json's nesting limit.
#[test]
fn the_deepest_tree_the_server_reads_parses_here() {
    let max: usize = SOURCE
        .lines()
        .find_map(|l| l.trim().strip_prefix("static final int MAX_DEPTH = ")?.strip_suffix(';')?.parse().ok())
        .expect("MAX_DEPTH in the source");
    let mut tree = Value::Null;
    for depth in (0..=max).rev() {
        let kids = if tree.is_null() { vec![] } else { vec![tree] };
        tree = json!({
            "key": format!("k{depth}"), "role": "group", "bounds": { "x": 0, "y": 0, "width": 1, "height": 1 }, "actions": [],
            "native": { "flags": ["enabled"], "range": { "type": 0, "min": 0.0, "max": 1.0, "current": 0.5 } },
            "children": kids
        });
    }
    let mut deep = observe_value(2, "Off");
    deep["windows"][0]["root"] = tree;
    deep["windows"][0]["hash"] = json!(wire::window_hash(&deep["windows"][0]));
    let Message::Observe(v) = Message::parse(deep.to_string().as_bytes()).expect("the observe frame parses") else { panic!("observe") };
    let frame = whole(&v).expect("and hashes as sent");
    let mut empty = observe_value(1, "Off");
    empty["windows"] = json!([]);
    let added = serde_json::to_string(&Frame::new(&empty).expect("empty").diff(&frame)).expect("json");
    assert!(matches!(Message::parse(added.as_bytes()).expect("the diff that adds it parses"), Message::Diff(_)));
}

/// The Java server's own values, JSON, hash and diff, run on this host's JVM (the classes under
/// test touch no Android API, so the SDK's stub android.jar serves), read back by the Rust
/// receiver: its observe frames hash as sent and its diff applies to give its next frame. Says
/// SKIP when this host has no JDK or SDK.
#[test]
fn the_java_servers_frames_hash_and_apply_in_rust() {
    let Some((tools, java)) = host_jdk() else {
        eprintln!("SKIP: no javac, java or android.jar on this host");
        return;
    };
    let text = run_harness(&tools, &java, "SimeeUiHarness");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "{text}");
    let frame = |line: &str| match Message::parse(line.as_bytes()).expect("parse") {
        Message::Observe(v) => whole(&v).expect("hashes as sent"),
        other => panic!("not an observe frame: {other:?}"),
    };
    let mut one = frame(lines[0]);
    let two = frame(lines[2]);
    let Message::Diff(d) = Message::parse(lines[1].as_bytes()).expect("diff") else { panic!("not a diff: {}", lines[1]) };
    assert_eq!((d.base_seq, d.seq, d.windows.removed.as_slice()), (1, 2, &[40][..]));
    let added: Vec<i64> = d.windows.added.iter().filter_map(|w| w.get("id").and_then(Value::as_i64)).collect();
    assert_eq!(added, [7, 50, 60], "the new window, the list window that changed too much, whole, and the window with no root");
    assert_eq!(
        d.window_state,
        Some(Some(wire::WindowState { package: Some("com.example".into()), class: Some("com.example.Main".into()) })),
        "the last window-state event, where it changed"
    );
    assert_eq!(d.windows.changed.iter().map(|c| c.id).collect::<Vec<_>>(), [12]);
    assert_eq!(d.focus, Some(Some(wire::Focus { window: 12, node: "d".into() })));
    one.apply(&d).expect("the Java diff applies");
    assert_eq!(one.observe().expect("typed"), two.observe().expect("typed"), "and gives the Java server's next frame");
    let o = two.observe().expect("typed");
    let ghost = o.windows.iter().find(|w| w.id == 60).expect("the window with no root");
    assert_eq!((ghost.root.is_none(), ghost.incomplete.as_deref()), (true, Some("null_root")), "why it has none");
    assert_eq!(first_window_state(lines[0]), None, "no event seen yet: the field is left out");
    assert!(o.window_state.is_some());
    let bar = o.windows[0].root.as_ref().expect("the system bar's root");
    assert_eq!(bar.label.as_deref(), Some("é 😀 \u{FFFD}x"), "UTF-8, and a lone surrogate sent and hashed as U+FFFD");
    let range = &bar.native["range"];
    assert_eq!(range["current"], json!(0.3), "a float as the double its shortest text means");
    let raw: Value = serde_json::from_str(lines[2]).expect("json");
    assert_eq!(raw["windows"][0]["later"], json!("w"), "a later field is sent, and hashed in neither language");
    let joined = frame(lines[3]).observe().expect("typed");
    let first = frame(lines[0]).observe().expect("typed");
    assert_eq!((joined.seq, joined.device_uptime_ms, joined.read_ms), (1, 7777, 9), "read 1, as of the later read");
    assert_eq!(joined.windows, first.windows);
}

fn first_window_state(frame: &str) -> Option<Value> {
    serde_json::from_str::<Value>(frame).ok()?.get("window_state").cloned()
}

/// The harness classes, as (class, source), compiled together with `SimeeUi.java`.
const HARNESSES: [(&str, &str); 10] = [
    ("SimeeUiHarness", HARNESS),
    ("SimeeUiAlertHarness", ALERT_HARNESS),
    ("SimeeUiLinkHarness", LINK_HARNESS),
    ("SimeeUiBudgetHarness", BUDGET_HARNESS),
    ("SimeeUiFrameworkHarness", FRAMEWORK_HARNESS),
    ("SimeeUiInsetsHarness", INSETS_HARNESS),
    ("SimeeUiGeometryHarness", GEOMETRY_HARNESS),
    ("SimeeUiInsetsReadHarness", INSETS_READ_HARNESS),
    ("SimeeUiListenerHarness", LISTENER_HARNESS),
    ("SimeeUiFrameHarness", FRAME_HARNESS),
];

/// Where `SimeeUi.java` and every harness class are compiled, once per set of sources and javac:
/// a directory named for a hash of them under the temp directory, so every test process (nextest
/// runs each in its own) and every later run shares one javac. Built in a private directory and
/// renamed into place under a file lock, so a reader never sees half a build and the other
/// processes wait for the first one's.
fn harness_classes(tools: &Toolchain) -> PathBuf {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for part in [SOURCE, "--release 8"].into_iter().chain(HARNESSES.iter().flat_map(|(c, s)| [*c, *s])) {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    hash.update(tools.jdk.javac.to_string_lossy().as_bytes());
    let key: String = hash.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect();
    let tmp = std::env::temp_dir();
    let done = tmp.join(format!("simee-ui-classes-{key}"));
    if done.join("classes").is_dir() {
        return done;
    }
    // Opened for read and write: Windows refuses a lock on an append-only handle.
    // One process compiles while the others wait on the lock, then find its result.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(tmp.join(format!("simee-ui-classes-{key}.lock")))
        .expect("lock file");
    lock.lock().expect("lock");
    if done.join("classes").is_dir() {
        return done;
    }
    let dir = tmp.join(format!("simee-ui-jvm-{}-{key}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("classes")).expect("dir");
    std::fs::write(dir.join("SimeeUi.java"), SOURCE).expect("source");
    let mut cmd = Command::new(&tools.jdk.javac);
    cmd.args(["-nowarn", "-Xlint:-options", "--release", "8", "-encoding", "UTF-8", "-cp"])
        .arg(&tools.android_jar)
        .arg("-d")
        .arg(dir.join("classes"))
        .arg(dir.join("SimeeUi.java"));
    for (class, source) in HARNESSES {
        let file = dir.join(format!("{class}.java"));
        std::fs::write(&file, source).expect("harness");
        cmd.arg(file);
    }
    run(&mut cmd).expect("javac");
    std::fs::rename(&dir, &done).expect("the shared classes");
    done
}

/// Runs the harness class `class` on this host's JVM against the shared classes and answers what
/// it printed.
fn run_harness(tools: &Toolchain, java: &Path, class: &str) -> String {
    run_harness_with(tools, java, class, &[])
}

fn run_harness_with(tools: &Toolchain, java: &Path, class: &str, args: &[&str]) -> String {
    let classes = harness_classes(tools).join("classes");
    let cp = std::env::join_paths([classes, tools.android_jar.clone()]).expect("classpath");
    // UTF-8 out whatever the host's console encoding is (Windows' isn't).
    let out = Command::new(java)
        .args(["-Dfile.encoding=UTF-8", "-Dstdout.encoding=UTF-8", "-Dsun.stdout.encoding=UTF-8", "-cp"])
        .arg(&cp)
        .arg(class)
        .args(args)
        .output()
        .expect("java");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).expect("utf-8")
}

/// The framework watch (#4524): a system_server binder that stops answering ends reads that find
/// no window; with none held nothing is checked; any other failure keeps its `extract` code. A
/// server that stops serving gives up its pid file (only its own) and says why.
const FRAMEWORK_HARNESS: &str = r#"
import android.os.IBinder;
import java.lang.reflect.Proxy;

public final class SimeeUiFrameworkHarness {
    static String state(java.io.File f) throws Exception {
        return f.exists() ? new String(java.nio.file.Files.readAllBytes(f.toPath()), "UTF-8").trim() : "gone";
    }

    public static void main(String[] args) throws Exception {
        System.out.println("none " + SimeeUi.frameworkGone());
        final boolean[] answers = {true};
        SimeeUi.framework = (IBinder) Proxy.newProxyInstance(IBinder.class.getClassLoader(), new Class<?>[] {IBinder.class},
                (proxy, method, a) -> method.getName().equals("pingBinder") ? (Object) answers[0] : null);
        System.out.println("alive " + SimeeUi.frameworkGone());
        answers[0] = false;
        System.out.println("dead " + SimeeUi.frameworkGone());
        System.out.println(SimeeUi.readError(new IllegalStateException("no display")));
        System.out.println(SimeeUi.FRAMEWORK_EXIT + " " + SimeeUi.FRAMEWORK_SERVICE);

        // What a server whose binder never said it died leaves before it answers `restarted`: no
        // pid file of its own (so the host starts another server, not reuses this one) and a note why.
        java.io.File dir = java.nio.file.Files.createTempDirectory("simee-ui-framework").toFile();
        java.io.File pid = new java.io.File(dir, "pid");
        java.io.File exit = new java.io.File(dir, "exit");
        SimeeUi.pidFile = pid.getPath();
        SimeeUi.exitFile = exit.getPath();
        SimeeUi.ownPid = "4242";
        java.nio.file.Files.write(pid.toPath(), "4242 v1\n".getBytes("UTF-8"));
        System.out.println("before " + state(pid) + " | " + state(exit));
        SimeeUi.stopServing();
        System.out.println("stopped " + state(pid) + " | " + state(exit) + " | leaving " + SimeeUi.LEAVING.get());
        // A pid file another server wrote meanwhile is left alone.
        SimeeUi.LEAVING.set(false);
        java.nio.file.Files.write(pid.toPath(), "9999 v1\n".getBytes("UTF-8"));
        SimeeUi.stopServing();
        System.out.println("other " + state(pid));
        // Another server starting doesn't take that line away, and leaving adds its own.
        SimeeUi.ownPid = "5555";
        SimeeUi.recordExit(null);
        System.out.println("started " + state(exit));
        SimeeUi.LEAVING.set(false);
        SimeeUi.stopServing();
        System.out.println("both " + state(exit).replace("\n", ","));
        // A process that gets a pid an earlier server had isn't named gone by that server's line.
        SimeeUi.ownPid = "4242";
        SimeeUi.recordExit(null);
        System.out.println("reused " + state(exit));
        // The file keeps the last EXIT_KEEP.
        for (int i = 0; i < 12; i++) {
            SimeeUi.ownPid = String.valueOf(100 + i);
            SimeeUi.recordExit(SimeeUi.ownPid);
        }
        String[] kept = state(exit).split("\n");
        System.out.println("kept " + kept.length + " " + kept[0] + " " + kept[kept.length - 1]);
        // The host's script writes its own temp file beside it; this writer's is another, and leaves none behind.
        // `exit.new`, the name the two writers once shared, is taken here (a directory: it can't be written
        // as a file), so a writer that still used it would write nothing.
        java.io.File hostTemp = new java.io.File(dir, "exit.host77.new");
        java.nio.file.Files.write(hostTemp.toPath(), "host-line\n".getBytes("UTF-8"));
        java.io.File shared = new java.io.File(dir, "exit.new");
        shared.mkdir();
        SimeeUi.ownPid = "300";
        SimeeUi.recordExit("300");
        java.util.TreeSet<String> names = new java.util.TreeSet<>(java.util.Arrays.asList(dir.list()));
        String[] lines = state(exit).split("\n");
        System.out.println("files " + names + " " + state(hostTemp).trim() + " " + lines[lines.length - 1]);
        hostTemp.delete();
        shared.delete();
        pid.delete();
        exit.delete();
        dir.delete();
    }
}
"#;

#[test]
fn the_java_server_tells_a_dead_framework_binder_from_a_live_one() {
    let Some((tools, java)) = host_jdk() else {
        eprintln!("SKIP: no javac, java or android.jar on this host");
        return;
    };
    let text = run_harness(&tools, &java, "SimeeUiFrameworkHarness");
    let got: Vec<&str> = text.lines().collect();
    assert_eq!(
        got,
        [
            "none false",
            "alive false",
            "dead true",
            r#"{"t":"error","code":"extract","msg":"IllegalStateException: no display"}"#,
            "6 accessibility",
            "before 4242 v1 | gone",
            "stopped gone | framework 4242 | leaving true",
            "other 9999 v1",
            "started framework 4242",
            "both framework 4242,framework 5555",
            "reused framework 5555",
            "kept 8 framework 104 framework 111",
            "files [exit, exit.host77.new, exit.new, pid] host-line framework 300"
        ]
    );
}

/// A window showing a dialog is `alert` (#2431): AlertDialog's title or buttons, or the permission
/// controller's grant dialog; a keyboard, an overlay or a window without those keeps its kind. Says
/// SKIP when this host has no JDK or SDK.
#[test]
fn the_java_server_marks_dialog_windows_alert() {
    let Some((tools, java)) = host_jdk() else {
        eprintln!("SKIP: no javac, java or android.jar on this host");
        return;
    };
    let text = run_harness(&tools, &java, "SimeeUiAlertHarness");
    let got: Vec<&str> = text.lines().collect();
    assert_eq!(
        got,
        [
            "app com.example:id/title android:id/content",
            "alert com.android.permissioncontroller:id/grant_dialog",
            "alert com.google.android.permissioncontroller:id/permission_allow_foreground_only_button",
            "alert android:id/alertTitle",
            "alert com.example:id/alertTitle",
            "alert android:id/button1",
            "app com.example:id/button1",
            "app com.android.permissioncontroller:id/permission_message_x",
            "keyboard android:id/button1",
            "overlay android:id/alertTitle",
            "alert android:id/button2 (system)",
            "origin app -> alert app",
            "origin system -> alert system",
            "origin app -> app null",
            "origin keyboard -> keyboard null",
        ],
        "{text}"
    );
}

const ALERT_HARNESS: &str = r#"
import java.util.ArrayList;
import java.util.List;

public final class SimeeUiAlertHarness {
    static void check(String kind, String... ids) {
        List<SimeeUi.Node> nodes = new ArrayList<>();
        for (String id : ids) {
            SimeeUi.Node n = new SimeeUi.Node("k" + nodes.size());
            n.fields = SimeeUi.obj();
            n.fields.put("identifier", id);
            nodes.add(n);
        }
        // A node with no fields read yet, and one without an id, change nothing.
        nodes.add(new SimeeUi.Node("bare"));
        SimeeUi.Node anon = new SimeeUi.Node("anon");
        anon.fields = SimeeUi.obj();
        anon.fields.put("identifier", null);
        nodes.add(anon);
        String suffix = kind.equals("system") ? " (system)" : "";
        System.out.println(SimeeUi.alertKind(kind, nodes) + " " + String.join(" ", ids) + suffix);
    }

    public static void main(String[] args) {
        check("app", "com.example:id/title", "android:id/content");
        check("app", "com.android.permissioncontroller:id/grant_dialog");
        check("app", "com.google.android.permissioncontroller:id/permission_allow_foreground_only_button");
        check("app", "android:id/alertTitle");
        check("app", "com.example:id/alertTitle");
        check("app", "android:id/button1");
        check("app", "com.example:id/button1");
        check("app", "com.android.permissioncontroller:id/permission_message_x");
        check("keyboard", "android:id/button1");
        check("overlay", "android:id/alertTitle");
        check("system", "android:id/button2");
        // A dialog window remembers the kind it had (docs/observe.md "Windows": `origin`).
        origin("app", "android:id/button1");
        origin("system", "android:id/button1");
        origin("app", "com.example:id/title");
        origin("keyboard", "android:id/button1");
    }

    static void origin(String kind, String id) {
        SimeeUi.Node n = new SimeeUi.Node("k");
        n.fields = SimeeUi.obj();
        n.fields.put("identifier", id);
        java.util.TreeMap<String, Object> f = SimeeUi.obj();
        f.put("kind", kind);
        SimeeUi.markDialog(f, java.util.Collections.singletonList(n));
        System.out.println("origin " + kind + " -> " + f.get("kind") + " " + f.get("origin"));
    }
}
"#;

/// A web link is `link` (#2431): Chromium (Chrome and the WebView) names a node's web role in its
/// extras, and a `link` is a link whatever its class; another web role, or none, leaves the class's
/// role. Says SKIP when this host has no JDK or SDK.
#[test]
fn the_java_server_gives_web_links_the_link_role() {
    let Some((tools, java)) = host_jdk() else {
        eprintln!("SKIP: no javac, java or android.jar on this host");
        return;
    };
    let text = run_harness(&tools, &java, "SimeeUiLinkHarness");
    let got: Vec<&str> = text.lines().collect();
    assert_eq!(
        got,
        [
            "link android.view.View link",
            "link android.widget.TextView link",
            "group android.view.View paragraph",
            "text android.widget.TextView null",
            "web android.webkit.WebView null",
        ],
        "{text}"
    );
}

const LINK_HARNESS: &str = r#"
public final class SimeeUiLinkHarness {
    static void check(String cls, boolean hasChildren, String webRole) {
        System.out.println(SimeeUi.role(cls, true, hasChildren, webRole) + " " + cls + " " + webRole);
    }

    public static void main(String[] args) {
        // What Chrome gives an `<a href>` on API 36: a View holding a TextView of its label.
        check("android.view.View", true, "link");
        check("android.widget.TextView", false, "link");
        check("android.view.View", true, "paragraph");
        check("android.widget.TextView", false, null);
        check("android.webkit.WebView", true, null);
    }
}
"#;

/// The reader's AutoMobile limits (#4463), its password mask (#4467) and its Compose test tag
/// (#4466), as the Java server computes them: the same node budget as `sim_a11y::automobile::Budget`
/// (its tests pin the same numbers), the same `•` per UTF-16 unit, `testTagFromExtras`' order of
/// keys. Says SKIP when this host has no JDK or SDK.
#[test]
fn the_java_server_budgets_masks_and_tags_as_automobile_does() {
    let Some((tools, java)) = host_jdk() else {
        eprintln!("SKIP: no javac, java or android.jar on this host");
        return;
    };
    let text = run_harness(&tools, &java, "SimeeUiBudgetHarness");
    let got: Vec<&str> = text.lines().collect();
    assert_eq!(
        got,
        [
            "limits 100 10000 256 1500",
            "depth 100 ok; 101 max_depth",
            "scopes 6668 8334 10000",
            "nodes 6668 then max_nodes",
            "reasons max_depth,max_nodes",
            "mask 4 8226 1",
            "tag login_button",
            "tag exact",
            "tag blank skipped",
            "tag Fallback",
            "tag null",
            "offered login asked androidx.compose.ui.semantics.testTag",
            "offered resource_id not asked",
            "offered sent not asked",
            "offered wrapped asked my.TestTag",
            "offered null not asked",
            "offered null not asked",
            "offered null asked androidx.compose.ui.semantics.testTag",
            "chain 101 max_depth",
            "fan 257 max_children",
            "bushy 10000 max_depth,max_nodes",
            "guard ok slow-skipped stuck-skipped other-ok",
            "pool reused quarantined-after-done read-after-quarantine",
            "full tttttttt skipped-rejected",
            "discard windows 4 in order true nodes 1",
            "late skipped 1 2 true",
            "incomplete null_root read_failed root_timeout read_busy",
            "text null 3 8226 plain",
        ],
        "{text}"
    );
}

const BUDGET_HARNESS: &str = r#"
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeSet;
import java.util.concurrent.CountDownLatch;

public final class SimeeUiBudgetHarness {
    static Map<String, String> extras(String... kv) {
        Map<String, String> m = new LinkedHashMap<>();
        for (int i = 0; i < kv.length; i += 2) {
            m.put(kv[i], kv[i + 1]);
        }
        return m;
    }

    public static void main(String[] args) {
        System.out.println("limits " + SimeeUi.MAX_DEPTH + " " + SimeeUi.MAX_NODES + " " + SimeeUi.MAX_CHILDREN + " " + SimeeUi.WINDOW_READ_MS);
        TreeSet<String> why = new TreeSet<>();
        SimeeUi.Budget one = new SimeeUi.Budget(100, 10_000, 1);
        one.openScope(true);
        System.out.println("depth 100 " + (one.enter(100, why) ? "ok" : "refused") + "; 101 " + (one.enter(101, why) ? "ok" : String.join(",", why)));
        // Three windows: each one not yet read keeps 10000 / (2 x 3) = 1666 nodes back.
        SimeeUi.Budget b = new SimeeUi.Budget(100, 10_000, 3);
        b.openScope(true);
        int first = b.limit;
        b.openScope(true);
        int second = b.limit;
        b.openScope(true);
        System.out.println("scopes " + first + " " + second + " " + b.limit);
        SimeeUi.Budget c = new SimeeUi.Budget(100, 10_000, 3);
        c.openScope(true);
        TreeSet<String> r = new TreeSet<>();
        int n = 0;
        while (c.enter(0, r)) {
            n++;
        }
        System.out.println("nodes " + n + " then " + String.join(",", r));
        c.enter(101, r);
        System.out.println("reasons " + String.join(",", r));
        String m = SimeeUi.mask("ab\uD83D\uDE00");
        System.out.println("mask " + m.length() + " " + (int) m.charAt(0) + " " + m.chars().distinct().count());
        System.out.println("tag " + SimeeUi.testTag(extras("androidx.compose.ui.semantics.testTag", "login_button", "testTag", "other")));
        System.out.println("tag " + (SimeeUi.testTag(extras("testTag", "exact", "x.TestTag", "later")).equals("exact") ? "exact" : "wrong"));
        System.out.println("tag " + (SimeeUi.testTag(extras("androidx.compose.ui.semantics.testTag", "  ", "testTag", "t")).equals("t") ? "blank skipped" : "wrong"));
        System.out.println("tag " + SimeeUi.testTag(extras("a", "b", "my.TESTTAG.key", "Fallback")));
        System.out.println("tag " + SimeeUi.testTag(extras("a", "b")));
        // Compose names the key and sends the tag to a reader that asks; with testTagsAsResourceId it is the resource id.
        String compose = "androidx.compose.ui.semantics.testTag";
        String shape = "androidx.compose.ui.semantics.shapeType";
        offered(null, Arrays.asList(shape, compose), null, extras("a", "b", compose, "login"));
        offered(null, Arrays.asList(compose), "resource_id", extras(compose, "other"));
        offered(extras("testTag", "sent"), Arrays.asList(compose), null, extras(compose, "other"));
        offered(null, Arrays.asList(null, "my.TestTag"), "app:id/view", extras("my.TestTag", "wrapped"));
        offered(null, Arrays.asList(shape), null, extras(compose, "other"));
        offered(null, null, null, extras(compose, "other"));
        // The node went away between its read and the question.
        offered(null, Arrays.asList(compose), null, null);

        // The walk over a fake tree (a node is an Integer): AutoMobile's limits, and no time limit.
        System.out.println("chain " + walk(new Chain(), 100));
        System.out.println("fan " + walk(new Fan(), 100));
        System.out.println("bushy " + walk(new Bushy(), 100));

        // The guard: a read in time, one past its time (skipped), the same key again while its worker is stuck, another key.
        String guard = "";
        try {
            guard += SimeeUi.guarded(7, 2000, 5000, () -> "ok").value + " ";
            CountDownLatch slow = new CountDownLatch(1);
            guard += (SimeeUi.guarded(8, 50, 5000, () -> {
                slow.await();
                return "late";
            }).skipped ? "slow-skipped" : "slow-read") + " ";
            guard += (SimeeUi.guarded(8, 2000, 5000, () -> "again").skipped ? "stuck-skipped" : "stuck-read") + " ";
            slow.countDown();
            guard += "other-" + SimeeUi.guarded(9, 2000, 5000, () -> "ok").value;
        } catch (Exception e) {
            guard = "error " + e;
        }
        System.out.println("guard " + guard);
        String pool;
        try {
            // Calls one after another are served by the workers already there (the pool doesn't grow
            // while one waits for work); a miss is quarantined from the miss, not from the call. A
            // worker hands its result back before it waits for the next read, so each call waits until
            // every worker is waiting in the queue's poll: the count is then exact, not a race.
            awaitIdle();
            int before = SimeeUi.POOL.getPoolSize();
            SimeeUi.guarded(20, 2000, 5000, () -> "a");
            awaitIdle();
            SimeeUi.guarded(21, 2000, 5000, () -> "b");
            awaitIdle();
            pool = before > 0 && SimeeUi.POOL.getPoolSize() == before ? "reused" : "new-thread";
            // A late read ends only once its miss is seen, so a busy host can't let it finish in time. One
            // key stays quarantined for a minute, the other for less than the sleep.
            CountDownLatch late = new CountDownLatch(1);
            for (int key = 22; key <= 23; key++) {
                pool += SimeeUi.guarded(key, 50, key == 22 ? 60_000 : 100, () -> {
                    late.await();
                    return "late";
                }).skipped ? "" : " not-skipped";
            }
            late.countDown();
            awaitIdle();
            Thread.sleep(200);
            pool += SimeeUi.guarded(22, 2000, 600, () -> "x").skipped ? " quarantined-after-done" : " read-too-soon";
            pool += SimeeUi.guarded(23, 2000, 600, () -> "x").skipped ? " still-skipped" : " read-after-quarantine";
        } catch (Exception e) {
            pool = "error " + e;
        }
        System.out.println("pool " + pool);
        System.out.println("full " + full());
        System.out.println("discard " + discards());
        System.out.println("late " + lateReads());
        System.out.println("incomplete " + SimeeUi.incompleteReason(false, null) + " " + SimeeUi.incompleteReason(true, null) + " "
                + SimeeUi.incompleteReason(false, "root_timeout") + " " + SimeeUi.incompleteReason(false, "read_busy"));
        System.out.println("text " + SimeeUi.textOf("", true) + " " + SimeeUi.textOf("abc", true).length() + " " + (int) SimeeUi.textOf("abc", true).charAt(0) + " " + SimeeUi.textOf("plain", false));
    }

    static void offered(Map<String, String> sent, List<String> offered, String rid, Map<String, String> answer) {
        String[] asked = {null};
        String tag = SimeeUi.testTag(sent, offered, rid, key -> {
            asked[0] = key;
            return answer;
        });
        System.out.println("offered " + tag + (asked[0] == null ? " not asked" : " asked " + asked[0]));
    }

    static boolean waitingForWork(StackTraceElement[] stack) {
        for (StackTraceElement frame : stack) {
            if (frame.getClassName().contains("SynchronousQueue")) {
                return true;
            }
        }
        return false;
    }

    static void awaitIdle() throws InterruptedException {
        for (boolean busy = true; busy; ) {
            busy = false;
            for (Map.Entry<Thread, StackTraceElement[]> e : Thread.getAllStackTraces().entrySet()) {
                if (e.getKey().getName().equals("simee-ui-read") && !waitingForWork(e.getValue())) {
                    busy = true;
                }
            }
            if (busy) {
                Thread.sleep(1);
            }
        }
    }

    /** Every worker stuck: the next read is `rejected` (it never started), not a timeout. */
    static String full() {
        try {
            awaitIdle();
            String out = "";
            CountDownLatch stuck = new CountDownLatch(1);
            for (int i = 0; i < SimeeUi.POOL.getMaximumPoolSize(); i++) {
                SimeeUi.Read<String> r = SimeeUi.guarded(100 + i, 20, 5000, () -> {
                    stuck.await();
                    return "late";
                });
                out += r.skipped && !r.rejected ? "t" : "?";
            }
            SimeeUi.Read<String> over = SimeeUi.guarded(200, 20, 5000, () -> "x");
            stuck.countDown();
            return out + " " + (over.skipped ? "skipped" : "read") + (over.rejected ? "-rejected" : "-started");
        } catch (Exception e) {
            return "error " + e;
        }
    }

    /**
     * A read that finishes after it timed out is let go of by whoever comes second: the caller when the
     * worker was done by the time it gave up (the `afterTimeout` hook waits for that), the worker when
     * it finishes after.
     */
    static String lateReads() {
        try {
            // The workers `full` held may still be ending: wait for them.
            awaitIdle();
            java.util.List<Object> windows = new java.util.ArrayList<>();
            SimeeUi.windowRecycler = windows::add;
            Object first = blank(android.view.accessibility.AccessibilityWindowInfo.class);
            CountDownLatch before = new CountDownLatch(1);
            SimeeUi.afterTimeout = () -> {
                before.countDown();
                try {
                    awaitIdle();
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
            };
            SimeeUi.Read<Object> r = SimeeUi.guarded(30, 50, 5000, () -> {
                before.await();
                return first;
            });
            String out = (r.skipped ? "skipped " : "read ") + windows.size();
            SimeeUi.afterTimeout = () -> {};
            Object second = blank(android.view.accessibility.AccessibilityWindowInfo.class);
            CountDownLatch after = new CountDownLatch(1);
            SimeeUi.guarded(31, 50, 5000, () -> {
                after.await();
                return second;
            });
            after.countDown();
            for (int i = 0; i < 100 && windows.size() < 2; i++) {
                Thread.sleep(20);
            }
            return out + " " + windows.size() + " " + (windows.get(0) == first && windows.get(1) == second);
        } catch (Exception e) {
            return "error " + e;
        }
    }

    /** The framework's classes can't be built on a JVM (their constructors say "Stub!"): an instance without one. */
    @SuppressWarnings("unchecked")
    static <T> T blank(Class<T> type) throws Exception {
        // By name: `--release 8` doesn't show `sun.misc`.
        Class<?> unsafe = Class.forName("sun.misc.Unsafe");
        java.lang.reflect.Field f = unsafe.getDeclaredField("theUnsafe");
        f.setAccessible(true);
        return (T) unsafe.getMethod("allocateInstance", Class.class).invoke(f.get(null), type);
    }

    /** A `SparseArray` of the lists it is given, by their keys. */
    static final class Lists extends android.util.SparseArray<Object> {
        int[] keys;
        Object[] lists;

        @Override
        public int size() {
            return keys.length;
        }

        @Override
        public Object valueAt(int i) {
            return lists[i];
        }
    }

    /**
     * A late result is let go of whatever its shape: a window, a node, a list of them, and the
     * per-display lists `getWindowsOnAllDisplays` answers (a `SparseArray` of lists, #4565); a
     * value that is none of those is walked past without a throw.
     */
    static String discards() {
        try {
            java.util.List<Object> windows = new java.util.ArrayList<>();
            int[] nodes = {0};
            SimeeUi.windowRecycler = windows::add;
            SimeeUi.nodeRecycler = n -> nodes[0]++;
            android.view.accessibility.AccessibilityWindowInfo[] w = new android.view.accessibility.AccessibilityWindowInfo[4];
            for (int i = 0; i < w.length; i++) {
                w[i] = blank(android.view.accessibility.AccessibilityWindowInfo.class);
            }
            SimeeUi.discard(java.util.Arrays.asList("a", w[0]));
            Lists all = blank(Lists.class);
            all.keys = new int[] {0, 3};
            all.lists = new Object[] {java.util.Arrays.asList(w[1]), java.util.Arrays.asList(w[2], blank(android.view.accessibility.AccessibilityNodeInfo.class), w[3])};
            SimeeUi.discard(all);
            SimeeUi.discard("plain");
            SimeeUi.discard(null);
            return "windows " + windows.size() + " in order " + windows.equals(java.util.Arrays.asList(w)) + " nodes " + nodes[0];
        } catch (Exception e) {
            return "error " + e;
        }
    }

    /** A tree as ids: `Kids` over `Integer`, the children of node n listed by `child`. */
    abstract static class Tree implements SimeeUi.Kids<Integer> {
        public void release(Integer child) {
        }
    }

    static final class Chain extends Tree {
        public int count(Integer n) {
            return 1;
        }

        public Integer child(Integer n, int i) {
            return n + 1;
        }
    }

    static final class Fan extends Tree {
        public int count(Integer n) {
            return n == 0 ? 300 : 0;
        }

        public Integer child(Integer n, int i) {
            return i + 1;
        }
    }

    /** Ten children each, to a depth no budget reaches. */
    static final class Bushy extends Tree {
        public int count(Integer n) {
            return 10;
        }

        public Integer child(Integer n, int i) {
            return n * 10 + i + 1;
        }
    }

    static int visited;

    static String walk(Tree tree, int maxDepth) {
        SimeeUi.Budget b = new SimeeUi.Budget(maxDepth, 10_000, 1);
        b.openScope(true);
        TreeSet<String> why = new TreeSet<>();
        visited = 1;
        b.enter(0, why);
        read(tree, 0, 0, b, why);
        return visited + " " + String.join(",", why);
    }

    static void read(Tree tree, int node, int depth, SimeeUi.Budget b, TreeSet<String> why) {
        SimeeUi.readChildren(node, depth, b, why, tree, (child, i) -> {
            visited++;
            read(tree, child, depth + 1, b, why);
        });
    }
}
"#;

/// javac and java (`java` beside `javac`), and an android.jar, when this host has them.
fn host_jdk() -> Option<(Toolchain, PathBuf)> {
    let sdk = std::env::var_os("ANDROID_HOME")
        .or_else(|| std::env::var_os("ANDROID_SDK_ROOT"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Android/sdk")))
        .filter(|p| p.is_dir());
    let tools = Toolchain::find(sdk.as_deref()).ok()?;
    let java = tools.jdk.java.clone();
    Some((tools, java))
}

/// Builds two reads with the server's own `Win`, `Node`, `Obs` and `H`, and prints the first as
/// an observe frame, the diff from it to the second, and the second as an observe frame.
const HARNESS: &str = r#"
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.TreeMap;

public final class SimeeUiHarness {
    static TreeMap<String, Object> box(long x, long y, long w, long h) {
        TreeMap<String, Object> m = SimeeUi.obj();
        m.put("x", x);
        m.put("y", y);
        m.put("width", w);
        m.put("height", h);
        return m;
    }

    static SimeeUi.Win win(int id, String kind, long layer) {
        SimeeUi.Win w = new SimeeUi.Win();
        w.id = id;
        TreeMap<String, Object> f = SimeeUi.obj();
        f.put("kind", kind);
        f.put("app", "com.example");
        f.put("bounds", box(0, 0, 1080, 2400));
        f.put("display", 0L);
        f.put("layer", layer);
        f.put("active", kind.equals("app"));
        f.put("focused", kind.equals("app"));
        f.put("title", null);
        f.put("pip", false);
        // A field v1 adds later: sent, not hashed (#2142 3).
        f.put("later", "w");
        w.fields = f;
        w.json = SimeeUi.members(f);
        return w;
    }

    static void node(SimeeUi.Win w, String parent, String key, String label, long y) {
        SimeeUi.Node n = new SimeeUi.Node(key);
        TreeMap<String, Object> f = SimeeUi.obj();
        f.put("role", "text");
        f.put("label", SimeeUi.nz(label));
        f.put("value", null);
        f.put("bounds", box(0, y, 100, 10));
        f.put("enabled", true);
        f.put("focusable", false);
        f.put("focused", false);
        f.put("selected", false);
        f.put("heading", false);
        f.put("actions", new ArrayList<Object>(Arrays.asList("click", "custom:É")));
        TreeMap<String, Object> nat = SimeeUi.obj();
        nat.put("flags", new ArrayList<Object>(Arrays.asList("clickable", "enabled")));
        nat.put("text", SimeeUi.nz(label));
        TreeMap<String, Object> range = SimeeUi.obj();
        range.put("type", 1L);
        range.put("min", SimeeUi.dbl(0f));
        range.put("max", SimeeUi.dbl(1f));
        range.put("current", SimeeUi.dbl(0.3f));
        nat.put("range", range);
        f.put("native", nat);
        f.put("later", 1L);
        n.fields = f;
        n.json = SimeeUi.members(f);
        w.nodes.put(key, n);
        if (parent == null) {
            w.root = key;
        } else {
            w.nodes.get(parent).kids.add(key);
        }
    }

    static SimeeUi.Obs obs(long seq, String focus, SimeeUi.Win... windows) {
        SimeeUi.Obs o = new SimeeUi.Obs();
        o.seq = seq;
        o.up = 1000 + seq;
        o.ms = 3;
        o.displays = "[{\"height\":2400,\"id\":0,\"rotation\":0,\"scale\":2.625,\"width\":1080}]";
        o.focus = focus;
        for (SimeeUi.Win w : windows) {
            SimeeUi.H h = new SimeeUi.H(false);
            h.window(w);
            w.hash = h.hex();
            o.windows.add(w);
        }
        return o;
    }

    static SimeeUi.Win list(String suffix) {
        SimeeUi.Win w = win(50, "app", 0);
        node(w, null, "l", "list", 0);
        for (int i = 0; i < 30; i++) {
            node(w, "l", "i" + i, "row " + i + suffix, 10 * i);
        }
        return w;
    }

    public static void main(String[] args) {
        SimeeUi.Win kb = win(40, "keyboard", 2);
        node(kb, null, "k", "keys", 2000);
        SimeeUi.Win app = win(12, "app", 1);
        node(app, null, "r", "root", 0);
        node(app, "r", "a", "A", 10);
        node(app, "r", "b", "B", 20);
        node(app, "b", "c", "C", 30);
        SimeeUi.Obs one = obs(1, "null", kb, app, list(""));

        SimeeUi.Win bar = win(7, "system", 3);
        node(bar, null, "s", "é 😀 \uD800x", 0);
        SimeeUi.Win app2 = win(12, "app", 1);
        node(app2, null, "r", "root", 0);
        node(app2, "r", "a", "A2", 10);
        node(app2, "r", "d", "D", 40);
        node(app2, "d", "c", "C", 30);
        // A window whose root couldn't be read says why (`incomplete`), and the last window-state
        // event (none before any) goes in the envelope and in the diff that changes it.
        SimeeUi.Win ghost = win(60, "app", 0);
        ghost.fields.put("incomplete", "null_root");
        ghost.json = SimeeUi.members(ghost.fields);
        SimeeUi.Obs two = obs(2, "{\"window\":12,\"node\":\"d\"}", bar, app2, list(" changed"), ghost);
        two.windowState = "{\"package\":\"com.example\",\"class\":\"com.example.Main\"}";

        System.out.println(SimeeUi.full(one));
        System.out.println(SimeeUi.diff(one, two));
        System.out.println(SimeeUi.full(two));

        // A joiner's frame on an unchanged screen: read 1's tree, as of a later read (#2130 D).
        SimeeUi.Obs read = new SimeeUi.Obs();
        read.up = 7777;
        read.ms = 9;
        System.out.println(SimeeUi.full(SimeeUi.Watch.asOf(one, read)));
    }
}
"#;

#[test]
fn the_probe_reads_api_pid_liveness_and_the_pushed_dex() {
    let p = parse_probe("api 36\npid 4242 0123abcd\nalive\nstarting\npushed\n");
    assert_eq!(p, Probe { api: 36, running: Some((4242, "0123abcd".into(), true)), starting: true, pushed: true });
    let stale = parse_probe("api 34\npid 99 old\n");
    assert_eq!(stale.running, Some((99, "old".into(), false)), "a pid file whose process is gone or someone else");
    assert!(!stale.pushed);
    assert_eq!(parse_probe("api 29\n"), Probe { api: 29, running: None, starting: false, pushed: false });
    let script = probe_script();
    assert!(script.contains(&dex_name()) && script.contains(PID_FILE) && script.contains("/proc/$p/cmdline"), "{script}");
}

#[test]
fn the_log_says_ready_or_why_not() {
    assert_eq!(parse_start(""), None);
    assert_eq!(parse_start("some ART warning\n"), None);
    assert_eq!(parse_start("simee-ui ready pid=812 api=36 version=abc\n"), Some(Ok((812, 36))));
    assert_eq!(
        parse_start("simee-ui error busy: another UiAutomation client holds it\n"),
        Some(Err("busy: another UiAutomation client holds it".into()))
    );
    assert!(matches!(parse_start("simee-ui ready pid=x\n"), Some(Err(e)) if e.contains("malformed")));
}

#[test]
fn holders_are_uiautomator_and_instrumentation() {
    let ps = "  PID ARGS\n  301 uiautomator\n  302 app_process /system/bin com.android.commands.am.Am instrument -w x/y\n  303 /system/bin/surfaceflinger\n  304 ps -A -o PID,ARGS\n";
    assert_eq!(holders(ps), ["301 uiautomator", "302 app_process /system/bin com.android.commands.am.Am instrument -w x/y"]);
}

/// #2114: who holds UiAutomation, from one probe: simee's own server first, then uiautomator and
/// instrumentation processes, and nothing when neither runs.
#[test]
fn the_holder_is_simees_server_then_uiautomator_or_instrumentation() {
    let script = holder_script();
    assert!(script.starts_with(&probe_script()) && script.ends_with("echo --ps--; ps -A -o PID,ARGS"), "{script}");
    let server = format!("api 36\npid 812 {}\nalive\n--ps--\n  PID ARGS\n  301 uiautomator\n", version());
    let named = holder(&server).expect("server");
    assert!(named.contains("simee's UI server (pid 812") && named.contains("`observe_stop` releases it"), "{named}");
    assert!(named.starts_with("another UiAutomation client holds"), "sim-api codes it busy: {named}");
    // A stale pid file (that pid isn't the server) is not a holder.
    let stale = "api 36\npid 812 v\n--ps--\n  PID ARGS\n  302 app_process /system/bin com.android.commands.am.Am instrument -w x/y\n";
    let named = holder(stale).expect("instrumentation");
    assert!(!named.contains("812") && named.contains("running now: 302 app_process"), "{named}");
    assert!(named.starts_with("another UiAutomation client holds"), "{named}");
    assert_eq!(holder("api 36\npushed\n--ps--\n  PID ARGS\n    1 init\n"), None);
    assert_eq!(holder(""), None);
}

#[test]
fn versions_sort_numerically() {
    let dir = std::env::temp_dir().join(format!("simee-ui-versions-{}", std::process::id()));
    for name in ["android-9", "android-36", "android-37.1", "android-30", "android-37.0"] {
        std::fs::create_dir_all(dir.join(name)).expect("mkdir");
    }
    let names: Vec<String> =
        by_version(&dir).iter().map(|p| p.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned()).collect();
    assert_eq!(names, ["android-9", "android-30", "android-36", "android-37.0", "android-37.1"]);
    assert_eq!(platform_api(&dir.join("android-37.1")), Some(37));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_dex_is_named_for_its_source() {
    assert_eq!(dex_name(), format!("simee-ui-{}.dex", version()));
    assert_eq!(version().len(), 16);
    assert!(SOURCE.contains("public final class SimeeUi"), "the class is what app_process runs");
    assert!(SOURCE.contains(&format!("\"{}\"", wire::SOCKET)), "the server listens where the client forwards");
}

/// Builds the real server when this host has javac and an SDK (as a developer's Mac does); says
/// SKIP otherwise.
#[test]
fn the_server_builds_with_javac_and_d8() {
    let sdk = std::env::var_os("ANDROID_HOME")
        .or_else(|| std::env::var_os("ANDROID_SDK_ROOT"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Android/sdk")))
        .filter(|p| p.is_dir());
    let Ok(tools) = Toolchain::find(sdk.as_deref()) else {
        eprintln!("SKIP: no javac, d8 or android.jar on this host");
        return;
    };
    let dir = std::env::temp_dir().join(format!("simee-ui-build-{}", std::process::id()));
    let dex = build_cached(&dir, &tools).expect("build");
    let bytes = std::fs::read(&dex).expect("dex");
    assert!(bytes.starts_with(b"dex\n"), "a dex file");
    let left: Vec<String> = std::fs::read_dir(&dir).expect("dir").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(left, [dex_name()], "no build directory is left");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Each on-device program's class, source, checked-in dex and `native/build.sh`'s record of both.
const CARRIED: [(&str, &str, &[u8], &str); 2] = [
    (CLASS, SOURCE, include_bytes!("../native/SimeeUi.dex"), include_str!("../native/SimeeUi.sha256")),
    (
        "SimeeSettings",
        crate::settings_agent::SOURCE,
        include_bytes!("../native/SimeeSettings.dex"),
        include_str!("../native/SimeeSettings.sha256"),
    ),
];

#[test]
fn the_carried_dexes_are_built_from_the_sources_beside_them() {
    for (class, source, dex, sums) in CARRIED {
        let now = format!("{}  {class}.java\n{}  {class}.dex\n", sha256(source.as_bytes()), sha256(dex));
        assert_eq!(now, sums, "{class}.java or its dex changed: run crates/sim-android/native/build.sh and commit what it writes");
        assert!(dex.starts_with(b"dex\n039\0"), "the dex version Android 9 and later read: {:?}", &dex[..8]);
        let name = format!("L{class};");
        assert!(dex.windows(name.len()).any(|w| w == name.as_bytes()), "{name} is in it");
        assert!(dex.len() < 128 * 1024, "a program, not a library: {} bytes", dex.len());
    }
    assert!(!crate::jdk::needed(), "so no host is asked for a JDK");
}

#[test]
fn a_dex_rebuilt_from_the_same_source_is_another_version() {
    let of = |dex| program_version(SOURCE, &Embedded::new(dex, ""));
    assert_ne!(of(b"dex one"), of(b"dex two"));
    assert_eq!(version(), of(EMBEDDED.dex));
}

/// This test's name, for the copy of itself it runs.
const NO_TOOLS: &str = "ui::tests::a_host_with_no_jdk_and_no_build_tools_has_both_dexes";

/// The test runs itself again as a host with nothing to build with: no `java`, `javac` or `d8` on the PATH, no
/// JAVA_HOME, no Android SDK, and an empty cache.
#[test]
fn a_host_with_no_jdk_and_no_build_tools_has_both_dexes() {
    const CHILD: &str = "SIMEE_TEST_NO_TOOLS";
    if std::env::var_os(CHILD).is_some() {
        for tool in ["java", "javac", "d8"] {
            assert_eq!(sim_core::exe::find(tool), None, "{tool}");
        }
        assert!(Toolchain::find(None).is_err(), "nothing builds here");
        let (ui, agent) = (dex(None).expect("the UI server"), crate::settings_agent::dex(None).expect("the settings agent"));
        assert_eq!(std::fs::read(&ui).expect("read"), CARRIED[0].2);
        assert_eq!(std::fs::read(&agent).expect("read"), CARRIED[1].2);
        println!("both dexes are here");
        return;
    }
    let d = sim_core::scratch::Scratch::new("simee-ui-no-tools");
    let out = Command::new(std::env::current_exe().expect("this test"))
        .args(["--exact", NO_TOOLS, "--nocapture"])
        .env(CHILD, "1")
        .env("PATH", d.join("empty"))
        .env(sim_core::dirs::CACHE_ENV, d.join("cache"))
        .envs(["JAVA_HOME", "SIMEE_JAVAC", "ANDROID_HOME", "ANDROID_SDK_ROOT", sim_core::dirs::SDK_ENV].map(|k| (k, "")))
        .output()
        .expect("runs");
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && text.contains("both dexes are here"), "{text}");
}

#[test]
fn a_dex_the_cache_has_wrong_is_written_again_and_one_that_cant_be_written_says_so() {
    let d = sim_core::scratch::Scratch::new("simee-ui-carried");
    let out = d.join(dex_name());
    std::fs::write(&out, b"").expect("a file never written out");
    assert_eq!(dex_in(&d, None).expect("written"), out);
    assert_eq!(std::fs::read(&out).expect("read"), EMBEDDED.dex);
    assert_eq!(std::fs::read_dir(&*d).expect("dir").count(), 1, "no part of it is left");
    let file = out.join("a-file-is-no-directory");
    let e = dex_in(&file, None).expect_err("not a directory");
    assert!(e.contains("couldn't write") && e.contains(sim_core::dirs::CACHE_ENV), "{e}");
}

/// A checkout whose source changed since the dex was built never runs the old one: it uses its own build, or says what
/// would make one.
#[test]
fn a_source_that_changed_is_not_served_by_the_carried_dex() {
    static OTHER: Embedded = Embedded::new(b"dex of the source before", "00  SimeeUi.java\n");
    let program = Program { embedded: &OTHER, ..program() };
    let d = sim_core::scratch::Scratch::new("simee-ui-changed");
    let e = dex_of(&program, &d, None).expect_err("nothing to build with");
    assert!(e.contains("crates/sim-android/native/build.sh") && e.contains("SimeeUi.java changed"), "{e}");
    std::fs::write(d.join(dex_name()), b"built here").expect("this host's build");
    assert_eq!(std::fs::read(dex_of(&program, &d, None).expect("reused")).expect("read"), b"built here");
}

/// A `java` that does nothing exits 0, and so does the `d8` script around it: the error names both,
/// not the dex that isn't there (#5575).
#[cfg(unix)]
#[test]
fn a_d8_that_writes_nothing_is_named_with_its_java() {
    let d = sim_core::scratch::Scratch::new("simee-ui-no-dex");
    std::fs::create_dir(d.join("bin")).expect("bin");
    let (java, javac, d8) = (d.join("bin/java"), d.join("bin/javac"), d.join("d8"));
    sim_core::script::write_script(&java, "echo \"$JAVA_HOME\" > \"$(dirname \"$0\")/ran\"\n");
    sim_core::script::write_script(&javac, "exit 0\n");
    sim_core::script::write_script(&d8, "exec java \"$@\"\n");
    let home = Some(d.to_path_buf());
    let jdk = Jdk { java: java.clone(), javac, from: "JAVA_HOME", version: "21".into(), home };
    let tools = Toolchain { jdk, d8: d8.clone(), android_jar: d.join("android.jar") };
    let e = build_cached(&d.join("out"), &tools).expect_err("no dex");
    assert!(e.contains(&format!("d8 ({}) exited 0", d8.display())) && e.contains(&format!("Java 21 at {}", java.display())), "{e}");
    assert_eq!(std::fs::read_to_string(d.join("bin/ran")).expect("ran").trim(), d.to_string_lossy(), "d8 ran this JDK's java");
}

/// A device behind a fake adb, for `ui_start`: the n-th probe answers `probe.<n>` (or `probe`), a
/// start log reads as `log`, and every call is kept in `calls`.
#[cfg(unix)]
struct FakeDevice {
    dir: PathBuf,
    adb: Adb,
}

#[cfg(unix)]
impl FakeDevice {
    fn new(tag: &str) -> FakeDevice {
        let dir = std::env::temp_dir().join(format!("simee-ui-adb-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let script = format!(
            r#"D='{dir}'
printf '%s\n' "$*" >> "$D/calls"
shift 2
case "$1" in
  shell)
    case "$2" in
      "echo api "*)
        n=$(( $(cat "$D/probes" 2>/dev/null || echo 0) + 1 )); echo $n > "$D/probes"
        if [ -f "$D/proberr.$n" ]; then echo "error: device offline" >&2; exit 1; fi
        if [ -f "$D/probe.$n" ]; then cat "$D/probe.$n"; else cat "$D/probe"; fi ;;
      *"setsid app_process"*) cat "$D/launched" 2>/dev/null ;;
      "cat /proc/"*)
        n=$(( $(cat "$D/alives" 2>/dev/null || echo 0) + 1 )); echo $n > "$D/alives"
        if [ "$(cat "$D/alive.$n" 2>/dev/null)" = ERR ]; then exit 1; fi
        cat "$D/alive" 2>/dev/null ;;
      "{{ tail "*) if [ -f "$D/markfail" ]; then echo "read-only file system" >&2; exit 1; fi ;;
      "grep -m1 'model name'"*) cat "$D/cpuinfo" 2>/dev/null ;;
      "cat "*)
        n=$(( $(cat "$D/cats" 2>/dev/null || echo 0) + 1 )); echo $n > "$D/cats"
        if [ -f "$D/logerr.$n" ]; then echo "error: device offline" >&2; exit 1; fi
        if [ -f "$D/log.$n" ]; then cat "$D/log.$n"; else cat "$D/log" 2>/dev/null; fi ;;
      "i=0; while "*)
        n=$(( $(cat "$D/waits" 2>/dev/null || echo 0) + 1 )); echo $n > "$D/waits"
        if [ "$(cat "$D/wait.$n" 2>/dev/null)" = hang ]; then touch "$D/hung"; exec sleep 600; fi
        if [ -f "$D/wait.$n" ]; then cat "$D/wait.$n"; else cat "$D/wait" 2>/dev/null; fi ;;
    esac ;;
esac
exit 0
"#,
            dir = dir.display()
        );
        crate::testing::write_script(&dir.join("adb"), &script);
        let adb = Adb {
            adb: dir.join("adb"),
            serial: "emulator-5554".into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: crate::apps::Deadlines::default(),
            native: None,
        };
        FakeDevice { dir, adb }
    }

    fn set(&self, name: &str, text: &str) {
        std::fs::write(self.dir.join(name), text).expect("write");
    }

    /// Each call's arguments after `-s <serial>`.
    fn calls(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.dir.join("calls")).unwrap_or_default();
        text.lines().map(|l| l.trim_start_matches("-s emulator-5554 ").to_owned()).collect()
    }

    /// How many times the fake counted `what` (`probes`, `cats`): adb calls of that kind so far.
    fn count(&self, what: &str) -> u32 {
        std::fs::read_to_string(self.dir.join(what)).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0)
    }

    /// The start log each `app_process` call wrote to.
    fn start_logs(&self) -> Vec<String> {
        self.calls()
            .iter()
            .filter(|c| c.contains("app_process"))
            .filter_map(|c| {
                c.split_once(" >/data/local/tmp/simee-ui-start-")
                    .map(|(_, rest)| format!("/data/local/tmp/simee-ui-start-{}", rest.split_whitespace().next().unwrap_or_default()))
            })
            .collect()
    }
}

#[cfg(unix)]
impl Drop for FakeDevice {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(unix)]
fn no_build() -> Result<PathBuf, String> {
    Err("the device has the dex: no build".to_owned())
}

/// Two callers start at once: the loser's server can't take the socket and says `socket`. That
/// is the winner serving, not a failure: the loser waits for it and reuses it.
#[cfg(unix)]
#[test]
fn a_start_that_loses_the_socket_reuses_the_winner() {
    let d = FakeDevice::new("socket");
    d.set("probe.1", "api 36\npushed\n");
    d.set("probe", &format!("api 36\npid 812 {}\nalive\npushed\n", version()));
    d.set("log", "simee-ui error socket: the abstract socket @simee-ui is taken: another simee-ui server is running (Address in use)\n");
    assert_eq!(d.adb.ui_start_with(&no_build), Ok(UiServer { pid: 812, api: 36, reused: true }));
    let calls = d.calls();
    assert!(!calls.iter().any(|c| c.starts_with("push") || c.contains("for f in simee-ui-*.dex")), "the dex is left alone: {calls:?}");
    let logs = d.start_logs();
    assert_eq!(logs.len(), 1, "{calls:?}");
    assert!(calls.contains(&format!("shell rm -f {}", logs[0])), "the losing start's log is removed: {calls:?}");
}

/// #2130 E: the winner's server exits without serving (another UiAutomation client holds the
/// connection). The loser sees no server process left, starts again at once, and its own server
/// says why, instead of waiting out the start limit and blaming the socket.
#[cfg(unix)]
#[test]
fn a_winner_that_exits_without_serving_makes_the_loser_start_again() {
    let d = FakeDevice::new("winner-gone");
    d.set("probe.1", "api 36\npushed\n");
    // The winner still starting, then gone.
    d.set("probe.2", "api 36\npushed\nstarting\n");
    d.set("probe", "api 36\npushed\n");
    d.set("log.1", "simee-ui error socket: the abstract socket @simee-ui is taken\n");
    d.set("log", "simee-ui error busy: another UiAutomation client holds the device's accessibility connection\n");
    let started = Instant::now();
    let err = d.adb.ui_start_with(&no_build).expect_err("busy");
    assert!(started.elapsed() < d.adb.deadlines.ui_start / 2, "no wait for the limit: {:?}", started.elapsed());
    assert!(err.contains("another UiAutomation client") && !err.contains("socket"), "{err}");
    let logs = d.start_logs();
    assert_eq!(logs.len(), 2, "launched again: {:?}", d.calls());
    let calls = d.calls();
    assert!(logs.iter().all(|l| calls.contains(&format!("shell rm -f {l}"))), "neither start leaves its log: {calls:?}");
}

/// #2114: on API 36 a held connection refuses the server with a bare `RemoteException` (no
/// "already registered"), so the server says `connect`. The device is asked who holds it, and a
/// running uiautomator makes the refusal `busy`, named, instead of a stack trace.
#[cfg(unix)]
#[test]
fn a_connect_refusal_while_uiautomator_runs_names_it() {
    let d = FakeDevice::new("connect-held");
    d.set("probe.1", "api 36\npushed\n");
    d.set("probe", "api 36\npushed\n--ps--\n  PID ARGS\n 4902 uiautomator\n");
    d.set("log", "simee-ui error connect: UiAutomation didn't connect: RemoteException: Remote stack trace: at x\n");
    let err = d.adb.ui_start_with(&no_build).expect_err("held");
    assert!(err.contains("another UiAutomation client holds") && err.contains("running now: 4902 uiautomator"), "{err}");
    assert!(!err.contains("RemoteException"), "{err}");
    // With no holder on the device, the server's own words stay.
    let d = FakeDevice::new("connect-other");
    d.set("probe", "api 36\npushed\n");
    d.set("log", "simee-ui error connect: UiAutomation didn't connect: SecurityException: x\n");
    let err = d.adb.ui_start_with(&no_build).expect_err("refused");
    assert!(err.contains("SecurityException") && !err.contains("holds"), "{err}");
}

/// What a killed start left behind goes before the next start: start logs and pushed dexes over a
/// minute old, on a real shell; this version's dex, the server's log and fresh files stay.
#[cfg(unix)]
#[test]
fn a_start_removes_what_killed_starts_left() {
    let dir = std::env::temp_dir().join(format!("simee-ui-cleanup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let leftovers: Vec<String> = vec!["simee-ui-start-1-0-5.log".into(), ".simee-ui-0123456789abcdef.dex.1-0-5".into()];
    let kept: Vec<String> = vec![dex_name(), "simee-ui.log".into()];
    // A dex another start just pushed: `adb push` gives it the host file's old mtime, but its ctime
    // is now, so the real script must keep it.
    let just_pushed = format!(".{}.2-0-5", dex_name());
    for name in leftovers.iter().chain(&kept).chain(std::iter::once(&just_pushed)) {
        std::fs::write(dir.join(name), b"x").expect("file");
        let ok = Command::new("touch").args(["-t", "202001010000"]).arg(dir.join(name)).status().expect("touch").success();
        assert!(ok);
    }
    let script = cleanup_script().replace(DEVICE_TMP, &dir.to_string_lossy());
    assert!(script.contains("-cmin +1") && !script.contains("-mmin"), "{script}");
    let run = |script: &str| {
        Command::new("/bin/sh").arg("-c").arg(script).status().expect("sh");
        let mut left: Vec<String> =
            std::fs::read_dir(&dir).expect("dir").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        left
    };
    // Every file's ctime is now: the real script removes nothing, the just-pushed dex included.
    let mut all: Vec<String> = leftovers.iter().chain(&kept).cloned().chain(std::iter::once(just_pushed.clone())).collect();
    all.sort();
    assert_eq!(run(&script), all, "{script}");
    // Without the age test, it removes exactly the start logs and pushed dexes, never the dex in place.
    let mut want: Vec<String> = kept.clone();
    want.sort();
    assert_eq!(run(&script.replace("-cmin +1 ", "")), want, "{script}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_socket_held_by_another_version_says_so() {
    let d = FakeDevice::new("other-version");
    d.set("probe.1", "api 36\npushed\n");
    d.set("probe", "api 36\npid 812 0000000000000000\nalive\npushed\n");
    d.set("log", "simee-ui error socket: the abstract socket @simee-ui is taken\n");
    let err = d.adb.ui_start_with(&no_build).expect_err("another version");
    assert!(err.contains("another version (0000000000000000, pid 812)"), "{err}");
}

#[cfg(unix)]
#[test]
fn each_start_writes_its_own_log_and_the_server_s_becomes_the_log() {
    let d = FakeDevice::new("logs");
    d.set("probe", "api 36\npushed\n");
    d.set("log", "simee-ui ready pid=900 api=36 version=x\n");
    for _ in 0..2 {
        assert_eq!(d.adb.ui_start_with(&no_build), Ok(UiServer { pid: 900, api: 36, reused: false }));
    }
    let logs = d.start_logs();
    assert_eq!(logs.len(), 2);
    assert_ne!(logs[0], logs[1], "two starts never share a log");
    assert!(logs.iter().all(|l| l.starts_with("/data/local/tmp/simee-ui-start-") && l.ends_with(".log")), "{logs:?}");
    let calls = d.calls();
    assert!(calls.contains(&format!("shell mv -f {} {LOG}", logs[1])), "{calls:?}");
    assert!(!calls.iter().any(|c| c.contains(&format!("rm -f {LOG}"))), "no start removes the running server's log: {calls:?}");
}

#[cfg(unix)]
#[test]
fn a_push_goes_to_a_temporary_name_and_spares_this_version() {
    let d = FakeDevice::new("push");
    d.set("probe", "api 36\n");
    d.set("log", "simee-ui ready pid=900 api=36 version=x\n");
    let local = d.dir.join("local.dex");
    let built = local.clone();
    assert!(d.adb.ui_start_with(&move || Ok(built.clone())).is_ok());
    let calls = d.calls();
    let push = calls.iter().find(|c| c.starts_with("push ")).expect("a push");
    let pushed = push.rsplit(' ').next().expect("target");
    assert!(pushed.starts_with(&format!("/data/local/tmp/.{}.", dex_name())), "{push}");
    assert!(calls.contains(&format!("shell {}", install_dex_script(pushed))), "{calls:?}");
    assert!(!calls.iter().any(|c| c.contains("rm -f /data/local/tmp/simee-ui-*.dex")), "{calls:?}");
}

/// A guest stopped before it wrote the pushed dex out keeps its name with 0 bytes: every start then
/// failed for good, as the probe called it pushed. The probe on a real shell.
#[cfg(unix)]
#[test]
fn an_empty_dex_is_pushed_again() {
    let dir = std::env::temp_dir().join(format!("simee-ui-empty-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let script = probe_script().replace(DEVICE_TMP, &dir.to_string_lossy());
    for (bytes, pushed) in [(&b""[..], false), (b"dex", true)] {
        std::fs::write(dir.join(dex_name()), bytes).expect("dex");
        let out = Command::new("/bin/sh").arg("-c").arg(&script).output().expect("sh");
        assert_eq!(parse_probe(&String::from_utf8_lossy(&out.stdout)).pushed, pushed, "{} bytes", bytes.len());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The install step on a real shell: the pushed file takes this version's name in one rename, and
/// only other versions' dexes go.
#[cfg(unix)]
#[test]
fn installing_the_dex_removes_only_other_versions() {
    let dir = std::env::temp_dir().join(format!("simee-ui-install-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let pushed = dir.join(format!(".{}.1", dex_name()));
    std::fs::write(&pushed, b"new").expect("pushed");
    std::fs::write(dir.join(dex_name()), b"loading").expect("current");
    std::fs::write(dir.join("simee-ui-0000000000000000.dex"), b"old").expect("old");
    std::fs::write(dir.join("simee-ui.log"), b"log").expect("log");
    let script = install_dex_script(&pushed.to_string_lossy()).replace(DEVICE_TMP, &dir.to_string_lossy());
    let ok = Command::new("/bin/sh").arg("-c").arg(&script).status().expect("sh").success();
    assert!(ok, "{script}");
    let mut left: Vec<String> =
        std::fs::read_dir(&dir).expect("dir").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    assert_eq!(left, [dex_name(), "simee-ui.log".to_owned()]);
    assert_eq!(std::fs::read(dir.join(dex_name())).expect("dex"), b"new");
    let _ = std::fs::remove_dir_all(&dir);
}

/// #2104: on a loaded host one `adb shell` of the stop's exit check timed out after the query
/// limit, and `ui_stop` failed though the server had exited. The guest now waits for the exit in
/// one call, and a call that times out is asked again.
#[cfg(unix)]
#[test]
fn a_stop_whose_exit_check_times_out_asks_again() {
    let mut d = FakeDevice::new("stop-hang");
    d.set("probe", &format!("api 36\npid 812 {}\nalive\npushed\n", version()));
    d.set("wait.1", "hang");
    d.set("wait", "gone\n");
    // The first check's deadline passes once the fake adb hangs: not before, however long a loaded
    // host takes to start it.
    d.adb.deadlines.query = crate::clock::LIMIT;
    let hung = d.dir.join("hung");
    let _jump = crate::clock::jump_when(crate::clock::Scope::Call, move || hung.exists());
    assert_eq!(d.adb.ui_stop(), Ok(true));
    let waits: Vec<String> = d.calls().into_iter().filter(|c| c.starts_with("shell i=0; while ")).collect();
    assert_eq!(waits.len(), 2, "one check per call, asked again after the timeout: {:?}", d.calls());
    assert!(waits.iter().all(|c| c == &format!("shell {}", stop_wait_script(812, STOP_POLLS))), "{waits:?}");
}

/// A server that outlives the guest's wait is an error naming it; the host never polls.
#[cfg(unix)]
#[test]
fn a_server_that_outlives_the_stop_says_so() {
    let d = FakeDevice::new("stop-alive");
    d.set("probe", &format!("api 36\npid 812 {}\nalive\npushed\n", version()));
    d.set("wait", "alive\n");
    let err = d.adb.ui_stop().expect_err("still running");
    assert_eq!(err, format!("the UI server (pid 812) didn't exit within {STOP_LIMIT:?}"));
    assert_eq!(d.calls().iter().filter(|c| c.starts_with("shell i=0; while ")).count(), 1, "{:?}", d.calls());
}

/// #4864: Android 11's `tr` never ends when its input can't be read, as an exiting process's
/// `cmdline` can't, so no script gives it one: `cat` reads, and `tr` sees the end.
#[test]
fn no_script_lets_tr_read_a_process_file() {
    for script in [probe_script(), kill_script(812), stop_wait_script(812, STOP_POLLS)] {
        assert!(script.contains("/cmdline 2>/dev/null | tr "), "{script}");
        assert!(!script.contains("' < /proc"), "{script}");
    }
}

/// The wait on a real shell, with `/proc` and the pid file in a directory of the test's own:
/// gone at once when no process has the pid or another program reuses it, `alive` after its
/// polls while the server runs; only `gone` removes the pid file.
#[cfg(unix)]
#[test]
fn the_stop_wait_reads_proc_on_a_real_shell() {
    let dir = std::env::temp_dir().join(format!("simee-ui-stop-wait-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let proc_dir = dir.join("proc");
    std::fs::create_dir_all(&proc_dir).expect("dir");
    let pid_file = dir.join("simee-ui.pid");
    let run = |cmdline: Option<&[u8]>| {
        let _ = std::fs::remove_dir_all(proc_dir.join("812"));
        if let Some(cmdline) = cmdline {
            std::fs::create_dir_all(proc_dir.join("812")).expect("pid dir");
            std::fs::write(proc_dir.join("812/cmdline"), cmdline).expect("cmdline");
        }
        std::fs::write(&pid_file, "812 v\n").expect("pid file");
        let script =
            stop_wait_script(812, 2).replace("/proc/", &format!("{}/", proc_dir.display())).replace(PID_FILE, &pid_file.to_string_lossy());
        let out = Command::new("/bin/sh").arg("-c").arg(&script).output().expect("sh");
        (String::from_utf8_lossy(&out.stdout).trim().to_owned(), pid_file.exists())
    };
    assert_eq!(run(None), ("gone".to_owned(), false));
    assert_eq!(run(Some(b"/system/bin/sh\0-c\0sleep\0")), ("gone".to_owned(), false), "a reused pid isn't the server");
    assert_eq!(run(Some(b"app_process\0/system/bin\0SimeeUi\0")), ("alive".to_owned(), true));
    assert_eq!(
        run(Some(b"/system/bin/sh\0-c\0ps -A | grep SimeeUi\0")),
        ("gone".to_owned(), false),
        "a shell that mentions SimeeUi isn't the server"
    );
    // A pid file another caller's server wrote survives the old server's exit.
    let _ = std::fs::remove_dir_all(proc_dir.join("812"));
    std::fs::write(&pid_file, "900 v\n").expect("pid file");
    let script =
        stop_wait_script(812, 2).replace("/proc/", &format!("{}/", proc_dir.display())).replace(PID_FILE, &pid_file.to_string_lossy());
    let out = Command::new("/bin/sh").arg("-c").arg(&script).output().expect("sh");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "gone");
    assert_eq!(std::fs::read_to_string(&pid_file).expect("kept"), "900 v\n");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The kill guard on a real shell: it kills only a process whose command line is the server's.
#[cfg(unix)]
#[test]
fn the_kill_guard_spares_a_shell_that_mentions_the_server() {
    let dir = std::env::temp_dir().join(format!("simee-ui-kill-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("812")).expect("dir");
    let run = |cmdline: &[u8]| {
        std::fs::write(dir.join("812/cmdline"), cmdline).expect("cmdline");
        let script = kill_script(812).replace("/proc/", &format!("{}/", dir.display())).replace("kill 812", "echo killed");
        let out = Command::new("/bin/sh").arg("-c").arg(&script).output().expect("sh");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    assert_eq!(run(b"/system/bin/sh\0-c\0ps -A | grep SimeeUi\0"), "");
    assert_eq!(run(b"app_process\0/system/bin\0SimeeUi\0"), "killed");
    let _ = std::fs::remove_dir_all(&dir);
}

/// #4389: a server that died without a word (empty log, no process) is launched again with a
/// fresh budget, and the error that follows says what to do.
#[cfg(unix)]
#[test]
fn a_start_that_died_silently_is_launched_again_and_the_error_says_what_to_do() {
    let mut d = FakeDevice::new("died");
    d.adb.deadlines.ui_start = Duration::from_millis(120);
    d.set("probe", "api 36\npushed\n");
    d.set("log", "");
    let err = d.adb.ui_start_with(&no_build).expect_err("never serves");
    assert_eq!(d.start_logs().len(), LAUNCHES as usize, "{:?}", d.calls());
    assert!(err.contains("its process had exited") && err.contains("its log: (empty)") && err.contains("software mode"), "{err}");
}

/// Neighboring behavior: a server still starting is slow, not dead: no second launch.
#[cfg(unix)]
#[test]
fn a_start_still_running_at_the_limit_is_not_launched_again() {
    let mut d = FakeDevice::new("slow");
    d.adb.deadlines.ui_start = Duration::from_millis(120);
    d.set("probe", "api 36\npushed\nstarting\n");
    let err = d.adb.ui_start_with(&no_build).expect_err("too slow");
    assert_eq!(d.start_logs().len(), 1, "{:?}", d.calls());
    assert!(err.contains("still starting"), "{err}");
}

/// #4389: the budget follows the device's guest, not the host: a guest that names simee's own CPU or
/// QEMU's TCG CPU gets the software budget, a KVM guest (the host's own model) and one that can't say get the
/// short one. Nothing here asks whether this host could open `/dev/kvm`.
#[cfg(unix)]
#[test]
fn the_start_budget_is_decided_per_device_from_its_guest() {
    use crate::apps::SOFTWARE_UI_START;
    let d = FakeDevice::new("budget");
    assert_eq!(d.adb.ui_start_budget(), d.adb.deadlines.ui_start, "a guest that can't say");
    d.set("cpuinfo", "model name\t: QEMU TCG CPU version 2.5+\n");
    assert_eq!(d.adb.ui_start_budget(), SOFTWARE_UI_START, "in QEMU, `-accel off` on a KVM host");
    d.set("cpuinfo", "model name\t: simee virtual x86-64 CPU\n");
    assert_eq!(d.adb.ui_start_budget(), SOFTWARE_UI_START, "`-accel off` on a KVM host");
    d.set("cpuinfo", "model name\t: Intel(R) Xeon(R) CPU @ 2.20GHz\n");
    assert_eq!(d.adb.ui_start_budget(), d.adb.deadlines.ui_start, "a KVM guest, whatever this client can open");
    assert!(SOFTWARE_UI_START > d.adb.deadlines.ui_start * 4);
}

#[test]
fn a_software_budget_error_says_so() {
    let e = start_timeout(crate::apps::SOFTWARE_UI_START, "a\nb", true, Stop::Budget);
    assert!(e.contains("120s") && e.contains("a | b") && e.contains("runs in software mode"), "{e}");
    let e = start_timeout(Duration::from_secs(20), "", false, Stop::Exited);
    assert!(!e.contains("within") && e.contains("its process had exited"), "{e}");
}

/// #4389 review: a server that exited with its output is not launched again and not waited for:
/// the error comes in seconds with what it printed, though the budget is the software mode's.
#[cfg(unix)]
#[test]
fn a_server_that_crashed_at_once_fails_fast_with_its_stderr() {
    let mut d = FakeDevice::new("crashed");
    d.adb.deadlines.ui_start = crate::apps::SOFTWARE_UI_START;
    d.set("probe", "api 36\npushed\n");
    d.set("log", "java.lang.NoClassDefFoundError: SimeeUi\n");
    let started = Instant::now();
    let err = d.adb.ui_start_with(&no_build).expect_err("crashed");
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    assert_eq!(d.start_logs().len(), 1, "{:?}", d.calls());
    assert!(err.contains("NoClassDefFoundError") && err.contains("its process had exited"), "{err}");
}

/// A server that vanished without a word is launched again within seconds, not after the budget.
#[cfg(unix)]
#[test]
fn a_silent_death_is_noticed_in_seconds_whatever_the_budget() {
    let mut d = FakeDevice::new("vanished");
    d.adb.deadlines.ui_start = crate::apps::SOFTWARE_UI_START;
    d.set("probe", "api 36\npushed\n");
    let started = Instant::now();
    let err = d.adb.ui_start_with(&no_build).expect_err("never serves");
    assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
    assert_eq!(d.start_logs().len(), LAUNCHES as usize);
    assert!(err.contains("its process had exited"), "{err}");
}

/// #4599: one adb error while the start reads its log (`error: device offline`, the text adb's
/// client prints for a transport that dropped) is asked again, not the end of a start that serves.
#[cfg(unix)]
#[test]
fn an_adb_error_reading_the_start_log_is_retried() {
    let d = FakeDevice::new("logerr");
    d.set("probe", "api 36\npushed\n");
    d.set("launched", "4242\n");
    d.set("logerr.1", "");
    d.set("log", "simee-ui ready pid=4242 api=36 version=x\n");
    let served = d.adb.ui_start_with(&no_build).expect("served after one adb error");
    assert_eq!(served.pid, 4242, "{served:?}");
    assert_eq!(d.start_logs().len(), 1, "one launch: {:?}", d.calls());
}

/// #4599: a log that never reads ends at the start's deadline with the last adb error, and a
/// cancel ends it at once.
#[cfg(unix)]
#[test]
fn an_adb_error_that_lasts_ends_at_the_deadline_with_its_text_and_a_cancel_ends_it() {
    let d = FakeDevice::new("logerr-lasts");
    d.set("probe", "api 36\npushed\n");
    for n in 1..=200 {
        d.set(&format!("logerr.{n}"), "");
    }
    let bound = StartBound { deadline: Instant::now() + Duration::from_millis(400), canceled: Box::new(|| false) };
    let err = with_start_bound(bound, || d.adb.ui_start_with(&no_build)).expect_err("never reads");
    assert!(err.contains("device offline"), "{err}");
    let bound = StartBound { deadline: Instant::now() + Duration::from_secs(600), canceled: Box::new(|| true) };
    let started = Instant::now();
    let err = with_start_bound(bound, || d.adb.ui_start_with(&no_build)).expect_err("canceled");
    assert!(err.starts_with("canceled") && started.elapsed() < Duration::from_secs(10), "{err}");
}

/// A retry pauses: while the start's log can't be read, each ask follows the last by `POLL`, so
/// the asks over the time the retry lasted number at most one per pause, not as many as the host
/// can make.
#[cfg(unix)]
#[test]
fn reading_the_start_log_again_pauses_between_asks() {
    let d = FakeDevice::new("logerr-pause");
    d.set("probe", "api 36\npushed\n");
    for n in 1..=2000 {
        d.set(&format!("logerr.{n}"), "");
    }
    let began = Instant::now();
    let bound = StartBound { deadline: began + Duration::from_millis(600), canceled: Box::new(|| false) };
    with_start_bound(bound, || d.adb.ui_start_with(&no_build)).expect_err("never reads");
    let took = began.elapsed();
    let asks = u128::from(d.count("cats"));
    assert!(asks >= 2, "the start asked again: {asks}");
    assert!(asks <= took.as_millis() / POLL.as_millis() + 2, "{asks} asks in {took:?}: no pause of {POLL:?} between them");
}

/// The winner's server is probed while the loser waits for it. One adb error there is asked again,
/// not the end of a start that would have found the server.
#[cfg(unix)]
#[test]
fn an_adb_error_probing_the_other_start_is_retried() {
    let d = FakeDevice::new("other-err");
    d.set("probe.1", "api 36\npushed\n");
    d.set("proberr.2", "");
    d.set("probe", &format!("api 36\npid 812 {}\nalive\npushed\n", version()));
    d.set("log", "simee-ui error socket: the abstract socket @simee-ui is taken\n");
    assert_eq!(d.adb.ui_start_with(&no_build), Ok(UiServer { pid: 812, api: 36, reused: true }));
    assert_eq!(d.count("probes"), 3, "the failed probe was asked again: {:?}", d.calls());
}

/// Errors that last end the wait at the deadline, with the last one named and a pause between
/// asks; a cancel ends it at once.
#[cfg(unix)]
#[test]
fn adb_errors_that_last_end_the_wait_for_the_other_start_and_a_cancel_ends_it() {
    let d = FakeDevice::new("other-err-lasts");
    d.set("probe.1", "api 36\npushed\n");
    for n in 2..=2000 {
        d.set(&format!("proberr.{n}"), "");
    }
    d.set("log", "simee-ui error socket: the abstract socket @simee-ui is taken\n");
    let began = Instant::now();
    let bound = StartBound { deadline: began + Duration::from_millis(600), canceled: Box::new(|| false) };
    let err = with_start_bound(bound, || d.adb.ui_start_with(&no_build)).expect_err("never probes");
    let took = began.elapsed();
    assert!(err.contains("device offline") && err.contains("socket"), "{err}");
    let asks = u128::from(d.count("probes")) - 1;
    assert!(asks >= 2 && asks <= took.as_millis() / POLL.as_millis() + 2, "{asks} probes in {took:?}");

    let d = FakeDevice::new("other-err-cancel");
    d.set("probe.1", "api 36\npushed\n");
    for n in 2..=2000 {
        d.set(&format!("proberr.{n}"), "");
    }
    d.set("log", "simee-ui error socket: the abstract socket @simee-ui is taken\n");
    let bound = StartBound { deadline: Instant::now() + Duration::from_secs(600), canceled: Box::new(|| true) };
    let started = Instant::now();
    let err = with_start_bound(bound, || d.adb.ui_start_with(&no_build)).expect_err("canceled");
    assert!(err.starts_with("canceled") && started.elapsed() < Duration::from_secs(10), "{err}");
}

/// A caller's own bound (a `waitFor`'s remaining time, a cancel) cuts a start short.
#[cfg(unix)]
#[test]
fn a_callers_deadline_and_cancel_end_a_start_that_is_still_running() {
    let mut d = FakeDevice::new("bound");
    d.adb.deadlines.ui_start = crate::apps::SOFTWARE_UI_START;
    d.set("probe", "api 36\npushed\nstarting\n");
    let started = Instant::now();
    let bound = StartBound { deadline: Instant::now() + Duration::from_millis(300), canceled: Box::new(|| false) };
    let err = with_start_bound(bound, || d.adb.ui_start_with(&no_build)).expect_err("out of time");
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    assert!(err.contains("still starting") && err.contains("the call's own timeout"), "{err}");
    let bound = StartBound { deadline: Instant::now() + Duration::from_secs(600), canceled: Box::new(|| true) };
    let err = with_start_bound(bound, || d.adb.ui_start_with(&no_build)).expect_err("canceled");
    assert!(err.starts_with("canceled"), "{err}");
    assert!(start_bound().is_none(), "the bound is gone with its scope");
}

/// #4389 review: the liveness check follows the process this start launched, not any server
/// process: another server running on the device (a start of another caller) doesn't hide a death.
#[cfg(unix)]
#[test]
fn a_death_is_seen_though_another_server_process_runs() {
    let mut d = FakeDevice::new("other");
    d.adb.deadlines.ui_start = crate::apps::SOFTWARE_UI_START;
    d.set("probe", "api 36\npushed\nstarting\n");
    d.set("launched", "4242\n");
    d.set("log", "java.lang.IllegalStateException: no display\n");
    let started = Instant::now();
    let err = d.adb.ui_start_with(&no_build).expect_err("died");
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    assert_eq!(d.start_logs().len(), 1, "{:?}", d.calls());
    assert!(err.contains("IllegalStateException") && err.contains("its process had exited"), "{err}");
}

/// An adb error from the liveness check is not a death: the start goes on, and its own limit ends it.
#[cfg(unix)]
#[test]
fn a_failing_liveness_check_is_asked_again_not_taken_as_an_abort() {
    let mut d = FakeDevice::new("flaky");
    d.adb.deadlines.ui_start = Duration::from_millis(400);
    d.set("probe", "api 36\npushed\n");
    d.set("launched", "4242\n");
    d.set("alive.1", "ERR");
    d.set("alive", "alive\n");
    let err = d.adb.ui_start_with(&no_build).expect_err("never serves");
    assert_eq!(d.start_logs().len(), 1, "{:?}", d.calls());
    assert!(err.contains("still starting") && err.contains("within 400ms"), "{err}");
}

/// A server that vanished is not launched again once the caller's own time is up.
#[cfg(unix)]
#[test]
fn no_new_launch_after_the_callers_deadline() {
    let mut d = FakeDevice::new("late");
    d.adb.deadlines.ui_start = crate::apps::SOFTWARE_UI_START;
    d.set("probe", "api 36\npushed\n");
    d.set("launched", "4242\n");
    let bound = StartBound { deadline: Instant::now() + Duration::from_millis(50), canceled: Box::new(|| false) };
    let err = with_start_bound(bound, || d.adb.ui_start_with(&no_build)).expect_err("out of time");
    assert_eq!(d.start_logs().len(), 1, "{:?}", d.calls());
    assert!(err.contains("its process had exited"), "{err}");
}

// ---- A framework restart (#4524) and a slow first connect (#4538) -------------------------------

const RESTARTED_FRAME: &str =
    r#"{"t":"error","code":"restarted","msg":"system_server restarted: this server's UiAutomation connection is to the old one"}"#;

/// A reader's connections in order: each is a server answering `observe` with the frames its script
/// gives, `connects` counting how many were made.
fn scripted_servers(scripts: Vec<Vec<String>>) -> (impl FnMut() -> Result<UiClient, String>, std::rc::Rc<std::cell::Cell<usize>>) {
    let connects = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = connects.clone();
    let connect = move || {
        let n = count.get();
        count.set(n + 1);
        let frames = scripts.get(n).cloned().unwrap_or_else(|| vec![RESTARTED_FRAME.to_owned()]);
        let mut client = UiClient::new(fake_server(move |op| if op == "observe" { frames.clone() } else { vec![] }))?;
        client.device = "emulator-5554".into();
        Ok(client)
    };
    (connect, connects)
}

/// #4524: system_server restarted between two reads. The server it killed answers `restarted` (or
/// is gone and closes the connection) and exits; the read asks again on a connection to a server
/// started on the new system_server, and answers its whole frame.
#[test]
fn a_read_that_finds_the_framework_restarted_reconnects_and_answers_a_full_frame() {
    for gone in [RESTARTED_FRAME.to_owned(), "CLOSE".to_owned()] {
        let (connect, connects) = scripted_servers(vec![vec![gone], vec![observe(1, "After the restart")]]);
        let frame = read_restarting(connect, UiClient::observe).expect("a frame");
        assert_eq!(connects.get(), 2, "one new connection");
        assert_eq!((frame.device.as_str(), frame.windows.len()), ("emulator-5554", 1));
        assert_eq!(frame.windows[0].root.as_ref().expect("root").children[0].label.as_deref(), Some("After the restart"));
    }
}

/// Neighboring behavior: a healthy read is one connection, a refusal that isn't a restart is the
/// read's own, and a server that keeps restarting is asked once more only.
#[test]
fn a_read_is_asked_again_only_when_the_server_went_away_and_only_once() {
    let (connect, connects) = scripted_servers(vec![vec![observe(1, "Off")]]);
    assert!(read_restarting(connect, UiClient::observe).is_ok());
    assert_eq!(connects.get(), 1, "a healthy read connects once");
    let busy = r#"{"t":"error","code":"busy","msg":"another UiAutomation client holds the device's accessibility connection"}"#;
    let (connect, connects) = scripted_servers(vec![vec![busy.to_owned()]]);
    let err = read_restarting(connect, UiClient::observe).expect_err("busy");
    assert!(err.contains("(busy)"), "{err}");
    assert_eq!(connects.get(), 1, "a refusal is not retried");
    let (connect, connects) = scripted_servers(vec![vec![RESTARTED_FRAME.to_owned()], vec![RESTARTED_FRAME.to_owned()]]);
    let err = read_restarting(connect, UiClient::observe).expect_err("still restarting");
    assert!(err.contains(RESTARTED), "{err}");
    assert_eq!(connects.get(), 2, "asked once more, not again");
}

#[test]
fn a_server_that_went_away_is_told_from_an_action_that_may_have_run() {
    assert!(server_gone("the UI server refused `observe` (restarted): system_server restarted"));
    assert!(server_gone("the UI server closed the connection (is it running? `ui_start` starts it)"));
    assert!(server_gone("couldn't reach the UI server through adb's port 40001: Connection refused"));
    assert!(!server_gone("the UI server refused `observe` (extract): IllegalStateException: no display"));
    assert!(!server_gone(&format!("{MAY_HAVE_RUN}: the connection failed after `act` was sent (the UI server closed the connection)")));
}

#[cfg(unix)]
const CONNECT_TIMEOUT: &str = "simee-ui error connect: UiAutomation didn't connect: TimeoutException: Timeout while connecting UiAutomation@faa2326[id=-1, displayId=0, flags=1]\n";
#[cfg(unix)]
const READY: &str = "simee-ui ready pid=900 api=36 version=x\n";

/// #4538: on a first boot in software mode, UiAutomation's connect times out while system_server is
/// busy. That is a start still going on: launched again within the budget, as many times as it
/// takes (it doesn't use up the launches a silent death gets), and the call succeeds.
#[cfg(unix)]
#[test]
fn a_connect_that_times_out_is_launched_again_within_the_budget() {
    let mut d = FakeDevice::new("connect-timeout");
    d.adb.deadlines.ui_start = crate::apps::SOFTWARE_UI_START;
    d.set("probe", "api 36\npushed\n");
    for n in 1..=LAUNCHES + 1 {
        d.set(&format!("log.{n}"), CONNECT_TIMEOUT);
    }
    d.set("log", READY);
    let started = Instant::now();
    assert_eq!(d.adb.ui_start_with(&no_build), Ok(UiServer { pid: 900, api: 36, reused: false }));
    assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
    let (logs, calls) = (d.start_logs(), d.calls());
    assert_eq!(logs.len(), LAUNCHES as usize + 2, "{calls:?}");
    assert!(logs[..logs.len() - 1].iter().all(|l| calls.contains(&format!("shell rm -f {l}"))), "a failed start's log goes: {calls:?}");
    assert!(calls.contains(&format!("shell mv -f {} {LOG}", logs[logs.len() - 1])), "{calls:?}");
}

/// Neighboring behavior: a start with nothing but timeouts ends at its budget, says how long it
/// tried and what to do, and keeps the server's own words. One launch is several `adb` processes,
/// which a busy host can take longer than a short budget to start (#5210): a budget only one
/// launch fit in is tried again longer.
#[cfg(unix)]
#[test]
fn a_connect_that_keeps_timing_out_ends_at_the_budget_and_says_how_long_it_tried() {
    let mut once = Vec::new();
    for budget in [600, 5_000, 30_000].map(Duration::from_millis) {
        let mut d = FakeDevice::new("connect-timeouts");
        d.adb.deadlines.ui_start = budget;
        d.set("probe", "api 36\npushed\n");
        d.set("log", CONNECT_TIMEOUT);
        let started = Instant::now();
        let err = d.adb.ui_start_with(&no_build).expect_err("never connects");
        assert!(started.elapsed() < budget + Duration::from_secs(10), "{:?}", started.elapsed());
        let tries = d.start_logs().len();
        assert!(err.contains("TimeoutException") && err.contains("`settle`"), "{err}");
        assert!(err.contains(&format!("(a start has {budget:?})")), "{err}");
        if tries >= 2 {
            assert!(err.contains(&format!("tried {tries} times over ")), "{err}");
            return;
        }
        once = d.calls();
    }
    panic!("launched again while the budget lasted: {once:?}");
}

/// A conflict is not a slow start: `busy` and a holder found on the device end the start at once,
/// whatever the budget.
#[cfg(unix)]
#[test]
fn a_busy_start_and_a_held_connection_are_refused_at_once() {
    let mut d = FakeDevice::new("busy-at-once");
    d.adb.deadlines.ui_start = crate::apps::SOFTWARE_UI_START;
    d.set("probe", "api 36\npushed\n");
    d.set("log", "simee-ui error busy: another UiAutomation client holds the device's accessibility connection (a: already registered)\n");
    let started = Instant::now();
    let err = d.adb.ui_start_with(&no_build).expect_err("busy");
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    assert_eq!(d.start_logs().len(), 1, "{:?}", d.calls());
    assert!(err.contains("another UiAutomation client holds") && !err.contains("tried"), "{err}");
    // A timeout while a uiautomator holds the connection is its conflict, not a slow start.
    let mut d = FakeDevice::new("timeout-held");
    d.adb.deadlines.ui_start = crate::apps::SOFTWARE_UI_START;
    d.set("probe", "api 36\npushed\n--ps--\n  PID ARGS\n 4902 uiautomator\n");
    d.set("log", CONNECT_TIMEOUT);
    let err = d.adb.ui_start_with(&no_build).expect_err("held");
    assert_eq!(d.start_logs().len(), 1, "{:?}", d.calls());
    assert!(err.contains("running now: 4902 uiautomator"), "{err}");
}

/// A connect that timed out is not launched again once the caller's own time is up or it cancels,
/// and the launches a silent death gets are still all there after timeouts.
#[cfg(unix)]
#[test]
fn a_connect_timeout_respects_the_callers_bound_and_leaves_the_silent_death_launches() {
    let mut d = FakeDevice::new("timeout-bound");
    d.adb.deadlines.ui_start = crate::apps::SOFTWARE_UI_START;
    d.set("probe", "api 36\npushed\n");
    d.set("log", CONNECT_TIMEOUT);
    let bound = StartBound { deadline: Instant::now() + Duration::from_secs(3), canceled: Box::new(|| false) };
    let err = with_start_bound(bound, || d.adb.ui_start_with(&no_build)).expect_err("out of time");
    assert_eq!(d.start_logs().len(), 1, "no time left to launch again: {:?}", d.calls());
    assert!(err.contains("tried 1 time over") && err.contains("TimeoutException"), "{err}");
    let bound = StartBound { deadline: Instant::now() + Duration::from_secs(600), canceled: Box::new(|| true) };
    let err = with_start_bound(bound, || d.adb.ui_start_with(&no_build)).expect_err("canceled");
    assert!(err.starts_with("canceled"), "{err}");
    // One timeout, then servers that die without a word: still `LAUNCHES` of those.
    let mut d = FakeDevice::new("timeout-then-died");
    d.adb.deadlines.ui_start = crate::apps::SOFTWARE_UI_START;
    d.set("probe", "api 36\npushed\n");
    d.set("log.1", CONNECT_TIMEOUT);
    d.set("log", "");
    let err = d.adb.ui_start_with(&no_build).expect_err("died");
    assert_eq!(d.start_logs().len(), 1 + LAUNCHES as usize, "{:?}", d.calls());
    assert!(err.contains("its process had exited"), "{err}");
}

/// #4524: a server that stopped serving after a `restarted` answer (no pid file, its process still
/// exiting) is not reused: the start launches a new one, which is what the second ask reaches.
#[cfg(unix)]
#[test]
fn a_server_that_stopped_serving_is_replaced_not_reused() {
    let d = FakeDevice::new("retired");
    d.set("probe", "api 36\npushed\nstarting\n");
    d.set("log", READY);
    assert_eq!(d.adb.ui_start_with(&no_build), Ok(UiServer { pid: 900, api: 36, reused: false }));
    assert_eq!(d.start_logs().len(), 1, "{:?}", d.calls());
}

/// #4524: the exit file names each server that left with the framework, and a watch asks about its
/// own: another server's line, or none, answers no.
#[test]
fn the_exit_file_names_the_servers_that_left_with_the_framework() {
    assert!(exit_names("framework 812\nframework 900\n", 812));
    assert!(exit_names("framework 812\nframework 900\n", 900));
    assert!(!exit_names("framework 812\nframework 900\n", 81));
    assert!(!exit_names("framework 8120\n", 812), "a pid is matched whole");
    assert!(!exit_names("", 812));
    assert!(!exit_names("started 812\n", 812));
    let script = exit_mark_script(812);
    assert!(script.contains("tail -n 7") && script.contains("echo 'framework 812'") && script.contains("mv -f"), "{script}");
    // The host's temp file is its own shell's (`.host$$.new`), not the bare `.new` the Java writer once shared with it
    // (it now writes `.<pid>.new`, the harness above) (#4562).
    assert!(script.contains(&format!("{EXIT_FILE}.host$$.new")) && !script.contains(&format!("{EXIT_FILE}.new")), "{script}");
}

/// #4562: the mark that fails to write doesn't keep the server from being stopped.
#[cfg(unix)]
#[test]
fn a_server_is_stopped_for_a_restart_though_its_mark_could_not_be_written() {
    let d = FakeDevice::new("restart-markfail");
    d.set("probe", &format!("api 36\npid 812 {}\nalive\npushed\n", version()));
    d.set("wait", "gone\n");
    d.set("markfail", "");
    assert_eq!(d.adb.ui_stop_for_restart(), Ok(true));
    let calls = d.calls();
    assert!(calls.iter().any(|c| c.contains("echo 'framework 812'")), "the mark was tried: {calls:?}");
    assert!(calls.iter().any(|c| c.contains("kill 812")), "and the server was stopped: {calls:?}");
}

#[cfg(unix)]
#[test]
fn a_watch_asks_the_device_about_its_own_server() {
    let d = FakeDevice::new("exit-names");
    d.set("log", "framework 700\nframework 812\n");
    assert!(d.adb.ui_exited_with_framework(812));
    assert!(d.adb.ui_exited_with_framework(700), "an older line still counts: a later server's start didn't remove it");
    assert!(!d.adb.ui_exited_with_framework(900));
    d.set("log", "");
    assert!(!d.adb.ui_exited_with_framework(812));
}

/// #4524: a server stopped for a framework restart is marked as leaving with it before it is
/// stopped, so a watch on it follows it; with no server running there is nothing to mark.
#[cfg(unix)]
#[test]
fn a_server_stopped_for_a_restart_is_marked_before_it_is_stopped() {
    let d = FakeDevice::new("restart-mark");
    d.set("probe", &format!("api 36\npid 812 {}\nalive\npushed\n", version()));
    d.set("wait", "gone\n");
    assert_eq!(d.adb.ui_stop_for_restart(), Ok(true));
    let calls = d.calls();
    let at = |what: &str| calls.iter().position(|c| c.contains(what)).unwrap_or_else(|| panic!("no `{what}` in {calls:?}"));
    assert!(at("echo 'framework 812'") < at("i=0; while"), "{calls:?}");
    let d = FakeDevice::new("restart-idle");
    d.set("probe", "api 36\npushed\n");
    assert_eq!(d.adb.ui_stop_for_restart(), Ok(false));
    assert!(!d.calls().iter().any(|c| c.contains("framework")), "{:?}", d.calls());
}

/// #4524: the whole fallback path of a server whose binder never said the framework died. It
/// answers `restarted` and, as the Java server does first, gives up its pid file; the read asks
/// again, and the start that connection makes finds no server to reuse and launches one, which is
/// what answers the read.
#[cfg(unix)]
#[test]
fn a_server_that_answered_restarted_with_no_death_notice_is_replaced_for_the_second_read() {
    let d = FakeDevice::new("fallback");
    // First probe: the old server (pid 812) serves. Later probes: its pid file is gone and nothing serves.
    d.set("probe.1", &format!("api 36\npid 812 {}\nalive\npushed\n", version()));
    d.set("probe", "api 36\npushed\nstarting\n");
    d.set("log", READY);
    let adb = d.adb.clone();
    let servers = std::cell::RefCell::new(Vec::new());
    let connect = || {
        let server = adb.ui_start_with(&no_build)?;
        let frames = if server.reused { vec![RESTARTED_FRAME.to_owned()] } else { vec![observe(1, "After the restart")] };
        servers.borrow_mut().push(server);
        let mut client = UiClient::new(fake_server(move |op| if op == "observe" { frames.clone() } else { vec![] }))?;
        client.device = "emulator-5554".into();
        Ok(client)
    };
    let frame = read_restarting(connect, UiClient::observe).expect("a frame");
    assert_eq!(frame.windows[0].root.as_ref().expect("root").children[0].label.as_deref(), Some("After the restart"));
    assert_eq!(
        servers.into_inner(),
        [UiServer { pid: 812, api: 36, reused: true }, UiServer { pid: 900, api: 36, reused: false }],
        "the old server answered `restarted`, a new one answered the read"
    );
    assert_eq!(d.start_logs().len(), 1, "one launch, for the second read: {:?}", d.calls());
}

/// `SimeeUi.insetsJson` over a recorded `dumpsys window displays`: the file, the display's id and
/// size, and its cutout's boxes (`none`, or `l,t,r,b;..`).
const INSETS_HARNESS: &str = r#"
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;

public final class SimeeUiInsetsHarness {
    public static void main(String[] a) throws Exception {
        String text = new String(java.nio.file.Files.readAllBytes(java.nio.file.Paths.get(a[0])), "UTF-8");
        int id = Integer.parseInt(a[1]);
        int w = Integer.parseInt(a[2]);
        int h = Integer.parseInt(a[3]);
        List<int[]> cutout = null;
        if (!a[4].equals("none")) {
            cutout = new ArrayList<>();
            for (String r : a[4].split(";")) {
                String[] n = r.split(",");
                cutout.add(new int[] {Integer.parseInt(n[0]), Integer.parseInt(n[1]), Integer.parseInt(n[2]), Integer.parseInt(n[3])});
            }
        }
        Map<Integer, List<SimeeUi.Source>> parsed = SimeeUi.parseInsetSources(text);
        TreeMap<String, Object> insets = SimeeUi.insetsJson(parsed.get(id), w, h, cutout);
        StringBuilder sb = new StringBuilder();
        SimeeUi.json(sb, insets);
        System.out.println(sb);
    }
}
"#;

/// What `SimeeUi` decides without a device: which rotation a read vouches for, the cutout's
/// shape, the insets of a display with no source, and the names an `InsetsSource` goes by.
const GEOMETRY_HARNESS: &str = r#"
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import java.util.TreeSet;

public final class SimeeUiGeometryHarness {
    static String json(Object o) {
        StringBuilder sb = new StringBuilder();
        SimeeUi.json(sb, o);
        return sb.toString();
    }

    static List<int[]> one(int l, int t, int r, int b) {
        return new ArrayList<>(Arrays.asList(new int[] {l, t, r, b}));
    }

    static String settle(long start, Long end, boolean withInsets) {
        TreeMap<Integer, Object> described = new TreeMap<>();
        TreeMap<String, Object> d = SimeeUi.obj();
        d.put("id", 0L);
        d.put("rotation", start);
        if (withInsets) {
            TreeMap<String, Object> insets = SimeeUi.obj();
            insets.put("display_cutout_info", SimeeUi.cutoutInfo(one(0, 0, 100, 50), 1080, 2400));
            d.put("insets", insets);
        }
        described.put(0, d);
        SimeeUi.rotationNow = id -> end;
        SimeeUi.settleRotation(described, new HashMap<Integer, Long>());
        return json(d);
    }

    public static void main(String[] a) {
        // A read's rotation: the same at both ends, and, when display changes are counted, no change counted between.
        System.out.println("holds " + SimeeUi.rotationHolds(false, 0, 0, 1, 1L) + " " + SimeeUi.rotationHolds(true, 4, 4, 1, 1L));
        System.out.println("turned " + SimeeUi.rotationHolds(false, 0, 0, 1, 2L) + " " + SimeeUi.rotationHolds(true, 4, 4, 1, 0L));
        System.out.println("counted " + SimeeUi.rotationHolds(true, 4, 5, 1, 1L) + " " + SimeeUi.rotationHolds(false, 4, 5, 1, 1L));
        System.out.println("unreadable " + SimeeUi.rotationHolds(false, 0, 0, 1, null));
        // The read settles each display's rotation: kept, or left out with the cutout unknown.
        System.out.println("settled " + settle(1, 1L, true));
        System.out.println("raced " + settle(1, 3L, true));
        System.out.println("gone " + settle(1, null, false));

        // AutoMobile's DisplayCutoutInfo.fromBoundingRects on a 1080x2400 screen.
        System.out.println("none " + json(SimeeUi.cutoutInfo(null, 1080, 2400)));
        System.out.println("notch " + json(SimeeUi.cutoutInfo(one(340, 0, 740, 80), 1080, 2400)));
        System.out.println("hole " + json(SimeeUi.cutoutInfo(one(500, 40, 580, 120), 1080, 2400)));
        System.out.println("narrow " + json(SimeeUi.cutoutInfo(one(0, 0, 100, 50), 1080, 2400)));
        System.out.println("outside " + json(SimeeUi.cutoutInfo(one(1000, 0, 1200, 80), 1080, 2400)));
        List<int[]> two = one(340, 0, 740, 80);
        two.add(new int[] {0, 2300, 400, 2400});
        System.out.println("two " + json(SimeeUi.cutoutInfo(two, 1080, 2400)));
        System.out.println("empty " + json(SimeeUi.cutoutInfo(new ArrayList<int[]>(), 1080, 2400)));
        System.out.println("unknown " + json(SimeeUi.cutoutUnknown()));

        // A display the dump has no source for has no insets; the type names of two releases.
        System.out.println("nosource " + SimeeUi.insetsJson(null, 1080, 2400, null) + " " + SimeeUi.insetsJson(new ArrayList<SimeeUi.Source>(), 1080, 2400, null));
        StringBuilder types = new StringBuilder();
        for (String t : new String[] {"statusBars", "ITYPE_STATUS_BAR", "navigationBars", "ITYPE_NAVIGATION_BAR", "ITYPE_EXTRA_NAVIGATION_BAR",
                "captionBar", "displayCutout", "ITYPE_DISPLAY_CUTOUT", "systemGestures", "ITYPE_LEFT_GESTURES", "mandatorySystemGestures",
                "ITYPE_LEFT_MANDATORY_GESTURES", "tappableElement", "ITYPE_BOTTOM_TAPPABLE_ELEMENT", "ime", "ITYPE_IME"}) {
            types.append(SimeeUi.insetType(t)).append(' ');
        }
        System.out.println("types " + types.toString().trim());
    }
}
"#;

/// The insets of each recorded `dumpsys window displays` (sim-core's testdata, API 36 emulator
/// images), which the host's `safe_area` reads too: the bars, gestures and cutout as AutoMobile's
/// `WindowInsets` would give them, and the safe area agreeing with the host's reading.
#[test]
fn the_java_server_reads_the_recorded_window_manager_insets() {
    let Some((tools, java)) = host_jdk() else {
        eprintln!("SKIP: no javac, java or android.jar on this host");
        return;
    };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-core/testdata");
    let edges = |top: i64, bottom: i64, left: i64, right: i64| json!({"top": top, "bottom": bottom, "left": left, "right": right});
    let chrome = json!({"visibility": "visible", "status_bar": "visible", "navigation_bar": "visible"});
    // (file, size, the cutout's boxes, what the display's insets are)
    let cases = [
        (
            "dumpsys-window-displays-nocutout-api36.txt",
            (720, 1280),
            "none",
            json!({
                "source": "window-manager-dump", "units": "physical-pixels",
                "system_bars": {"visible": edges(48, 48, 0, 0), "stable": edges(48, 48, 0, 0)},
                "display_cutout": edges(0, 0, 0, 0), "display_cutout_info": {"classification": "none"},
                "system_gestures": edges(0, 0, 60, 60), "mandatory_system_gestures": edges(48, 64, 0, 0),
                "tappable_element": edges(48, 0, 0, 0), "system_chrome": chrome,
            }),
        ),
        (
            "dumpsys-window-displays-hole-r0-api36.txt",
            (720, 1280),
            "0,0,136,136",
            json!({
                "source": "window-manager-dump", "units": "physical-pixels",
                "system_bars": {"visible": edges(136, 48, 0, 0), "stable": edges(136, 48, 0, 0)},
                "display_cutout": edges(136, 0, 0, 0),
                "display_cutout_info": {"classification": "unknown", "bounds": [{"x": 0, "y": 0, "width": 136, "height": 136}]},
                "system_gestures": edges(0, 0, 60, 60), "mandatory_system_gestures": edges(160, 64, 0, 0),
                "tappable_element": edges(136, 0, 0, 0), "system_chrome": chrome,
            }),
        ),
        (
            // Turned a quarter: the display is 1280x720, the bar is on the bottom still and the cutout on the left.
            "dumpsys-window-displays-hole-r1-api36.txt",
            (1280, 720),
            "0,584,136,720",
            json!({
                "source": "window-manager-dump", "units": "physical-pixels",
                "system_bars": {"visible": edges(48, 48, 0, 0), "stable": edges(48, 48, 0, 0)},
                "display_cutout": edges(0, 0, 136, 0),
                "display_cutout_info": {"classification": "unknown", "bounds": [{"x": 0, "y": 584, "width": 136, "height": 136}]},
                "system_gestures": edges(0, 0, 60, 60), "mandatory_system_gestures": edges(48, 64, 0, 0),
                "tappable_element": edges(48, 0, 0, 0), "system_chrome": chrome,
            }),
        ),
    ];
    for (file, (w, h), cutout, expected) in cases {
        let path = dir.join(file);
        let out = run_harness_with(
            &tools,
            &java,
            "SimeeUiInsetsHarness",
            &[path.to_str().expect("utf-8 path"), "0", &w.to_string(), &h.to_string(), cutout],
        );
        let got: Value = serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{file}: {e}: {out}"));
        assert_eq!(got, expected, "{file}");
        // The host's own reading of the same dump: the safe area is the largest visible bar or cutout inset.
        let safe = sim_core::safe_area::android(&std::fs::read_to_string(&path).expect("fixture")).expect("a safe area").insets;
        let max = |side: &str| {
            ["system_bars", "display_cutout"]
                .iter()
                .map(|k| {
                    let e = if *k == "system_bars" { &got[k]["visible"] } else { &got[k] };
                    e[side].as_f64().unwrap_or(0.0)
                })
                .fold(0.0, f64::max)
        };
        let host = [("top", safe.top), ("bottom", safe.bottom), ("left", safe.left), ("right", safe.right)];
        for (side, inset) in host {
            assert_eq!(f64::from(inset), max(side), "{file}: the host's safe area {side}");
        }
    }
}

#[test]
fn the_java_server_vouches_for_a_rotation_only_when_the_display_held_still() {
    let Some((tools, java)) = host_jdk() else {
        eprintln!("SKIP: no javac, java or android.jar on this host");
        return;
    };
    let text = run_harness(&tools, &java, "SimeeUiGeometryHarness");
    let got: Vec<&str> = text.lines().collect();
    let unknown = r#"{"classification":"unknown"}"#;
    assert_eq!(
        got,
        [
            "holds true true",
            "turned false false",
            "counted false true",
            "unreadable false",
            // A display change counted meanwhile (A -> B -> A) is caught by the count, not the rotation.
            r#"settled {"id":0,"insets":{"display_cutout_info":{"bounds":[{"height":50,"width":100,"x":0,"y":0}],"classification":"unknown"}},"rotation":1}"#,
            r#"raced {"id":0,"insets":{"display_cutout_info":{"classification":"unknown"}}}"#,
            r#"gone {"id":0}"#,
            r#"none {"classification":"none"}"#,
            r#"notch {"bounds":[{"height":80,"width":400,"x":340,"y":0}],"classification":"notch"}"#,
            r#"hole {"bounds":[{"height":80,"width":80,"x":500,"y":40}],"classification":"hole_punch"}"#,
            r#"narrow {"bounds":[{"height":50,"width":100,"x":0,"y":0}],"classification":"unknown"}"#,
            &format!("outside {unknown}"),
            r#"two {"bounds":[{"height":80,"width":400,"x":340,"y":0},{"height":100,"width":400,"x":0,"y":2300}],"classification":"unknown"}"#,
            &format!("empty {unknown}"),
            &format!("unknown {unknown}"),
            "nosource null null",
            "types statusBars statusBars navigationBars navigationBars null captionBar displayCutout displayCutout systemGestures systemGestures mandatorySystemGestures mandatorySystemGestures tappableElement tappableElement null null",
        ],
        "{text}"
    );
}

/// `SimeeUi.addInsets` on a host JVM: the dump it reads is replaced, and the API level set to 36.
/// Each argument is a dump source for one capture, in order: a file of a recorded dump, or `throw`
/// (the window service can't be read), or `garbage` (a line of a shape the parser can't take).
/// Prints the display's JSON after each capture.
const INSETS_READ_HARNESS: &str = r#"
import java.util.HashMap;
import java.util.TreeMap;

public final class SimeeUiInsetsReadHarness {
    public static void main(String[] a) throws Exception {
        SimeeUi.apiLevel = () -> 36;
        for (String source : a) {
            SimeeUi.dumpSource = () -> {
                if (source.equals("throw")) {
                    throw new SecurityException("Permission Denial: can't dump window");
                }
                if (source.equals("garbage")) {
                    return "Display: mDisplayId=0\n  InsetsSource id=1 type=statusBars frame=[0,0][720,x] visible=true";
                }
                return new String(java.nio.file.Files.readAllBytes(java.nio.file.Paths.get(source)), "UTF-8");
            };
            TreeMap<Integer, Object> described = new TreeMap<>();
            TreeMap<String, Object> d = SimeeUi.obj();
            d.put("id", 0L);
            d.put("width", 720L);
            d.put("height", 1280L);
            d.put("rotation", 0L);
            described.put(0, d);
            SimeeUi.addInsets(described, new HashMap<Integer, android.view.Display>());
            StringBuilder sb = new StringBuilder();
            SimeeUi.json(sb, d);
            System.out.println(sb);
        }
    }
}
"#;

/// The frame a coordinate gesture names (#4470): which accessibility events change what a frame
/// shows (AutoMobile's `advancesFrameContext`), and when a frame is current.
const FRAME_HARNESS: &str = r#"
import android.view.accessibility.AccessibilityEvent;

public final class SimeeUiFrameHarness {
    static String yn(boolean b) {
        return b ? "current" : "stale";
    }

    /** A read that began now (`event` makes a content change land during it), of a screen with no windows. */
    static SimeeUi.Obs read(boolean event) {
        SimeeUi.Obs o = new SimeeUi.Obs();
        o.changesAtStart = SimeeUi.CHANGES.get();
        if (event) {
            SimeeUi.noteChange();
        }
        o.seq = SimeeUi.numbered(o.changesAtStart);
        o.displays = "[]";
        o.structural = 7;
        return o;
    }

    @SuppressWarnings("unchecked")
    static <T> T blank(Class<T> type) throws Exception {
        Class<?> unsafe = Class.forName("sun.misc.Unsafe");
        java.lang.reflect.Field f = unsafe.getDeclaredField("theUnsafe");
        f.setAccessible(true);
        return (T) unsafe.getMethod("allocateInstance", Class.class).invoke(f.get(null), type);
    }

    /** What a client has been sent, as the JSON it will write. */
    @SuppressWarnings("unchecked")
    static java.util.List<String> queued(SimeeUi.Client c) throws Exception {
        java.lang.reflect.Field f = SimeeUi.Client.class.getDeclaredField("queue");
        f.setAccessible(true);
        java.util.List<String> out = new java.util.ArrayList<>();
        for (SimeeUi.Client.Frame frame : (java.util.ArrayDeque<SimeeUi.Client.Frame>) f.get(c)) {
            out.add(frame.json);
        }
        return out;
    }

    public static void main(String[] a) throws Exception {
        // The framework is stubs here, so a read ends early, after it dropped the node cache (#2468).
        int[] forgot = {0};
        SimeeUi.forgetNodes = () -> forgot[0]++;
        for (int i = 0; i < 2; i++) {
            try {
                SimeeUi.extract();
            } catch (RuntimeException | LinkageError stub) {
                // As said.
            }
        }
        System.out.println("reads that start from no cached nodes " + forgot[0]);
        SimeeUi.Watch.uptime = () -> 1000L;
        StringBuilder types = new StringBuilder();
        for (int t : new int[] {AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED, AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED,
                AccessibilityEvent.TYPE_WINDOWS_CHANGED, AccessibilityEvent.TYPE_VIEW_TEXT_CHANGED, AccessibilityEvent.TYPE_VIEW_SCROLLED,
                AccessibilityEvent.TYPE_VIEW_CLICKED, AccessibilityEvent.TYPE_VIEW_FOCUSED, AccessibilityEvent.TYPE_NOTIFICATION_STATE_CHANGED,
                AccessibilityEvent.TYPE_ANNOUNCEMENT, AccessibilityEvent.TYPE_VIEW_ACCESSIBILITY_FOCUSED}) {
            types.append(SimeeUi.changesFrame(t) ? 'y' : 'n');
        }
        System.out.println("types " + types);

        String epoch = SimeeUi.EPOCH;
        // Five reads have been made and nothing has changed.
        SimeeUi.SEQ.set(5);
        System.out.println("fresh " + yn(SimeeUi.current(epoch, 5)) + " " + yn(SimeeUi.current(epoch, 3)) + " " + yn(SimeeUi.current("another-epoch", 5)) + " " + yn(SimeeUi.current(epoch, 6)));
        // A content change makes every read so far stale, and a read after it is current.
        SimeeUi.noteChange();
        System.out.println("changed " + yn(SimeeUi.current(epoch, 5)) + " " + yn(SimeeUi.current(epoch, 3)));
        long after = SimeeUi.numbered(SimeeUi.CHANGES.get());
        System.out.println("read after " + after + " " + yn(SimeeUi.current(epoch, after)) + " " + yn(SimeeUi.current(epoch, 5)));
        // A change while a read is under way: that read is stale from the start.
        long began = SimeeUi.CHANGES.get();
        SimeeUi.noteChange();
        long during = SimeeUi.numbered(began);
        System.out.println("during " + during + " " + yn(SimeeUi.current(epoch, during)));
        long next = SimeeUi.numbered(SimeeUi.CHANGES.get());
        System.out.println("next " + next + " " + yn(SimeeUi.current(epoch, next)) + " " + yn(SimeeUi.current(epoch, during)));
        System.out.println("epoch " + (epoch.length() == 16));

        // What UiAutomation tells the server: a content event counts, a click doesn't (no one is watching here).
        android.view.accessibility.AccessibilityEvent event = blank(android.view.accessibility.AccessibilityEvent.class);
        long counted = SimeeUi.CHANGES.get();
        SimeeUi.typeOf = e -> AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED;
        SimeeUi.LISTENER.onAccessibilityEvent(event);
        SimeeUi.typeOf = e -> AccessibilityEvent.TYPE_VIEW_CLICKED;
        SimeeUi.LISTENER.onAccessibilityEvent(event);
        System.out.println("listener " + (SimeeUi.CHANGES.get() - counted) + " " + yn(SimeeUi.current(epoch, next)));

        // The answer to an action held until the screen is quiet (#4559), on a clock its sleeps move:
        // events at the given times after the action, up to 200 ms for the first, 50 ms quiet, 500 ms in all.
        for (long[] events : new long[][] {{}, {0}, {30}, {190, 220}, {260}, {40, 80, 120, 160, 200, 240, 280, 320, 360, 400, 440, 480, 520}}) {
            long[] now = {5000};
            java.util.ArrayDeque<Long> due = new java.util.ArrayDeque<>();
            for (long e : events) {
                due.add(5000 + e);
            }
            SimeeUi.Watch.uptime = () -> now[0];
            long before = SimeeUi.CHANGES.get();
            Runnable land = () -> {
                while (!due.isEmpty() && due.peek() <= now[0]) {
                    due.poll();
                    SimeeUi.noteChange();
                }
            };
            land.run();
            SimeeUi.Act.sleeper = ms -> {
                now[0] += ms;
                land.run();
            };
            System.out.println("held " + SimeeUi.Act.acted(true, true, SimeeUi.Act.hold(200, 50, 500, before)));
        }

        // A watch whose re-read is identical: an event marked the frame its watchers hold stale, and the
        // identical read makes it current again; an event during the read, or after it, does not.
        SimeeUi.Watch.uptime = () -> 1000L;
        SimeeUi.Obs held = read(false);
        SimeeUi.Watch.base = held;
        SimeeUi.Watch.lastStructural = 7;
        SimeeUi.Client watcher = new SimeeUi.Client(null);
        SimeeUi.watchers.add(watcher);
        System.out.println("held " + yn(SimeeUi.current(epoch, held.seq)));
        SimeeUi.noteChange();
        System.out.println("event " + yn(SimeeUi.current(epoch, held.seq)));
        SimeeUi.Watch.reader = () -> read(false);
        SimeeUi.Watch.fire();
        System.out.println("identical " + yn(SimeeUi.current(epoch, held.seq)) + " base " + (SimeeUi.Watch.base == held));
        SimeeUi.noteChange();
        System.out.println("again " + yn(SimeeUi.current(epoch, held.seq)));
        SimeeUi.Watch.reader = () -> read(true);
        SimeeUi.Watch.fire();
        System.out.println("during " + yn(SimeeUi.current(epoch, held.seq)));
        SimeeUi.Watch.reader = () -> read(false);
        SimeeUi.Watch.fire();
        System.out.println("quiet " + yn(SimeeUi.current(epoch, held.seq)));

        // A watcher that joins gets the held frame's seq, which is current when the screen is the same.
        SimeeUi.noteChange();
        SimeeUi.Client joiner = new SimeeUi.Client(null);
        joiner.watching = true;
        SimeeUi.Watch.join(joiner);
        String sent = queued(joiner).get(0);
        System.out.println("joiner " + sent.contains("\"seq\":" + held.seq + ",") + " " + yn(SimeeUi.current(epoch, held.seq)));

        // The first watcher: an event that comes while its join reads is skipped by the listener (no one
        // watches yet), so the join schedules a read itself; a lone watcher that resyncs does the same.
        SimeeUi.watchers.clear();
        SimeeUi.Watch.base = null;
        SimeeUi.Watch.pending = false;
        SimeeUi.Watch.scheduled = false;
        SimeeUi.typeOf = e -> AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED;
        int[] scheduled = {0};
        SimeeUi.Watch.poster = (r, delay) -> scheduled[0]++;
        SimeeUi.Watch.reader = () -> {
            SimeeUi.Obs o = new SimeeUi.Obs();
            o.changesAtStart = SimeeUi.CHANGES.get();
            SimeeUi.LISTENER.onAccessibilityEvent(event);
            o.seq = SimeeUi.numbered(o.changesAtStart);
            o.displays = "[]";
            o.structural = 7;
            return o;
        };
        SimeeUi.Client first = new SimeeUi.Client(null);
        first.watching = true;
        SimeeUi.Watch.join(first);
        System.out.println("first " + scheduled[0] + " " + SimeeUi.Watch.pending + " " + SimeeUi.watchers.contains(first));
        SimeeUi.Watch.pending = false;
        SimeeUi.Watch.scheduled = false;
        SimeeUi.Watch.join(first);
        System.out.println("resync " + scheduled[0] + " " + SimeeUi.Watch.pending);
        // No event during the read: nothing is scheduled.
        SimeeUi.Watch.pending = false;
        SimeeUi.Watch.scheduled = false;
        SimeeUi.Watch.reader = () -> read(false);
        SimeeUi.Watch.join(first);
        System.out.println("quiet join " + scheduled[0] + " " + SimeeUi.Watch.pending);

        // Compose raises no events for this reader (#4844): a watched Compose screen is read again on
        // a timer, one at a time, until nobody watches; what it finds goes out and marks the old frame stale.
        System.out.println("hosts " + SimeeUi.hostsCompose("androidx.compose.ui.platform.ComposeView") + " "
                + SimeeUi.hostsCompose("android.view.View") + " " + SimeeUi.hostsCompose(null));
        java.util.ArrayList<Long> delays = new java.util.ArrayList<>();
        SimeeUi.Watch.poster = (r, delay) -> delays.add(delay);
        String[] focus = {"null"};
        SimeeUi.Watch.reader = () -> {
            SimeeUi.Obs o = read(false);
            o.compose = true;
            o.focus = focus[0];
            return o;
        };
        SimeeUi.Watch.join(first);
        SimeeUi.Watch.join(first);
        System.out.println("compose join " + delays);
        long shown = SimeeUi.Watch.base.seq;
        SimeeUi.Watch.animating = false;
        int before = queued(first).size();
        SimeeUi.Watch.recheck();
        System.out.println("same " + delays + " " + (queued(first).size() - before) + " " + yn(SimeeUi.current(epoch, shown)) + " " + SimeeUi.Watch.animating);
        focus[0] = "{\"window\":1,\"node\":\"a\"}";
        SimeeUi.Watch.recheck();
        System.out.println("changed " + delays + " " + (queued(first).size() - before) + " " + yn(SimeeUi.current(epoch, shown))
                + " " + yn(SimeeUi.current(epoch, SimeeUi.Watch.base.seq)));
        SimeeUi.watchers.clear();
        SimeeUi.Watch.recheck();
        System.out.println("nobody " + delays);

        // A client that stops reading, with replies already queued.
        int most = SimeeUi.MAX_QUEUED;
        SimeeUi.Client slow = new SimeeUi.Client(null);
        slow.send("reply 1");
        int taken = 0;
        for (int i = 0; i < most; i++) {
            taken += slow.push("diff " + i) ? 1 : 0;
            if (i == 0) {
                slow.send("reply 2");
            }
        }
        System.out.println("behind " + (taken == most) + " " + (queued(slow).size() == most + 2) + " " + resyncs(slow));
        System.out.println("overflow " + slow.push("one more") + " " + queued(slow) + " " + resyncs(slow));
        System.out.println("after " + slow.push("next") + " " + queued(slow) + " " + resyncs(slow));
        // Replies are never dropped: too many unread end the connection. Its socket is a stub, whose
        // every method throws.
        SimeeUi.Client deaf = new SimeeUi.Client(blank(android.net.LocalSocket.class));
        int unread = SimeeUi.MAX_REPLIES + most;
        taken = 0;
        for (int i = 0; i < unread; i++) {
            taken += deaf.send("reply") ? 1 : 0;
        }
        System.out.println("replies " + (taken == unread) + " " + deaf.closed);
        try {
            deaf.send("one more");
        } catch (RuntimeException stub) {
            // As said.
        }
        System.out.println("too many " + deaf.closed + " " + queued(deaf) + " " + deaf.send("late") + " " + deaf.push("late"));
    }

    /** Whether `c` is to be sent the whole screen once its queue drains. */
    static boolean resyncs(SimeeUi.Client c) throws Exception {
        java.lang.reflect.Field f = SimeeUi.Client.class.getDeclaredField("resync");
        f.setAccessible(true);
        return f.getBoolean(c);
    }
}
"#;

/// The window-listener overload `SimeeUi` registers: which of several `registerDisplayListener`
/// shapes it takes (a `Handler` one, never an `Executor` one of the same arity) and what it passes.
const LISTENER_HARNESS: &str = r#"
import android.hardware.display.DisplayManager.DisplayListener;
import android.os.Handler;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.Executor;

public final class SimeeUiListenerHarness {
    /** A `DisplayManagerGlobal` that lists two displays and keeps the listener it is given. */
    public static final class Fake {
        DisplayListener registered;

        public int[] getDisplayIds() {
            return new int[] {0, 1};
        }

        public void registerDisplayListener(DisplayListener l, Handler h) {
            registered = l;
        }
    }

    /** The overloads of API 29 to 36 that matter: the `Handler` ones and the `Executor` ones. */
    public static final class Releases {
        public void registerDisplayListener(DisplayListener l, Executor e, long events) {}
        public void registerDisplayListener(DisplayListener l, Executor e, long events, long privateEvents) {}
        public void registerDisplayListener(DisplayListener l, Handler h, long events, String pkg) {}
        public void registerDisplayListener(DisplayListener l, Handler h, long events) {}
        public void registerDisplayListener(DisplayListener l, Handler h, long events, long privateEvents) {}
        public void registerDisplayListener(DisplayListener l, Handler h) {}
        public void unrelated(DisplayListener l, Handler h) {}
    }

    public static final class OnlyExecutors {
        public void registerDisplayListener(DisplayListener l, Executor e, long events) {}
        public void registerDisplayListener(DisplayListener l, Executor e, long events, long privateEvents) {}
    }

    public static final class Api33 {
        public void registerDisplayListener(DisplayListener l, Executor e, long events) {}
        public void registerDisplayListener(DisplayListener l, Handler h, long events, String pkg) {}
        public void registerDisplayListener(DisplayListener l, Handler h, long events) {}
    }

    static String sig(Method m) {
        if (m == null) {
            return "none";
        }
        List<String> names = new ArrayList<>();
        for (Class<?> c : m.getParameterTypes()) {
            names.add(c.getSimpleName());
        }
        return names.toString();
    }

    static String pick(Class<?> c) {
        List<Method> all = new ArrayList<>(Arrays.asList(c.getMethods()));
        String forward = sig(SimeeUi.DisplayWatch.registerOverload(all.toArray(new Method[0])));
        Collections.reverse(all);
        String backward = sig(SimeeUi.DisplayWatch.registerOverload(all.toArray(new Method[0])));
        return forward.equals(backward) ? forward : forward + " / " + backward;
    }

    static String args(Class<?> c, int arity) throws Exception {
        for (Method m : c.getMethods()) {
            if (m.getName().equals("registerDisplayListener") && m.getParameterTypes().length == arity && m.getParameterTypes()[1] == Handler.class) {
                Object[] args = SimeeUi.DisplayWatch.registerArgs(m, "listener", null);
                return Arrays.toString(args);
            }
        }
        return "no overload";
    }

    public static void main(String[] a) throws Exception {
        System.out.println("releases " + pick(Releases.class));
        System.out.println("api33 " + pick(Api33.class));
        System.out.println("executors " + pick(OnlyExecutors.class));
        System.out.println("args3 " + args(Releases.class, 3));
        System.out.println("args4 " + args(Api33.class, 4));

        // The baseline taken when the listener registers: a first change event on a display that
        // never turned counts nothing, one that did counts once, and with no baseline the first
        // event counts whatever it says (what a server did before it took one).
        String[] state = {"720x1280/0", "1080x600/0", "800x600/0"};
        SimeeUi.DisplayWatch w = new SimeeUi.DisplayWatch();
        w.stateOf = id -> state[id];
        w.baseline(new int[] {0, 1});
        w.changed(0, false);
        w.changed(1, false);
        System.out.println("quiet " + w.generation(0) + " " + w.generation(1));
        state[1] = "600x1080/1";
        w.changed(1, false);
        w.changed(1, false);
        System.out.println("turned " + w.generation(0) + " " + w.generation(1));
        SimeeUi.DisplayWatch cold = new SimeeUi.DisplayWatch();
        cold.stateOf = id -> state[id];
        cold.changed(0, false);
        System.out.println("cold " + cold.generation(0));
        // The listener as the server registers it: the baseline is taken on the way, and the listener counts.
        state[0] = "720x1280/0";
        state[1] = "1080x600/0";
        SimeeUi.DisplayWatch attached = new SimeeUi.DisplayWatch();
        attached.stateOf = id -> state[id];
        Fake fake = new Fake();
        System.out.println("attach " + attached.attach(Fake.class, fake, null) + " " + (fake.registered != null));
        fake.registered.onDisplayChanged(0);
        fake.registered.onDisplayChanged(1);
        System.out.println("attached quiet " + attached.generation(0) + " " + attached.generation(1));
        state[1] = "600x1080/1";
        fake.registered.onDisplayChanged(1);
        System.out.println("attached turned " + attached.generation(0) + " " + attached.generation(1));
        // A display added later is counted, and its first change after that isn't a second one.
        w.changed(2, true);
        w.changed(2, false);
        System.out.println("added " + w.generation(2));
    }
}
"#;

/// `addInsets` reads the dump on every capture, and a dump it can't read or parse leaves `insets`
/// out of the display and nothing else.
#[test]
fn the_java_server_reads_the_dump_on_every_capture_and_survives_one_it_cannot_read() {
    let Some((tools, java)) = host_jdk() else {
        eprintln!("SKIP: no javac, java or android.jar on this host");
        return;
    };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-core/testdata");
    let shown = dir.join("dumpsys-window-displays-nocutout-api36.txt");
    let shown = shown.to_str().expect("utf-8 path");
    let scratch = sim_core::scratch::Scratch::new("simee-insets");
    let hidden = hidden_status_bar_dump(&dir, &scratch);
    let hidden = hidden.to_str().expect("utf-8 path");
    let out = run_harness_with(&tools, &java, "SimeeUiInsetsReadHarness", &[shown, hidden, shown, "throw", shown, "garbage"]);
    let frames: Vec<Value> = out.lines().filter(|l| l.starts_with('{')).map(|l| serde_json::from_str(l).expect("json")).collect();
    assert_eq!(frames.len(), 6, "{out}");
    let bar = |i: usize| {
        (frames[i]["insets"]["system_bars"]["visible"]["top"].clone(), frames[i]["insets"]["system_chrome"]["status_bar"].clone())
    };
    // Each capture is read afresh: the bar an app has just hidden is hidden in the next frame, and back.
    assert_eq!(bar(0), (json!(48), json!("visible")));
    assert_eq!(bar(1), (json!(0), json!("hidden")));
    assert_eq!(bar(2), (json!(48), json!("visible")));
    // A dump that can't be read, or parsed, leaves `insets` out; the display is still there.
    for i in [3, 5] {
        assert_eq!(frames[i], json!({"id": 0, "width": 720, "height": 1280, "rotation": 0}), "capture {i}");
    }
    // And the next capture is as good as ever.
    assert_eq!(bar(4), (json!(48), json!("visible")));
}

/// The recorded no-cutout dump with the status bar hidden, as an immersive app leaves it: the three
/// status bar sources (`4c6a....`: the bar, its mandatory gesture area and its tappable element)
/// not visible. Edited from the recording, not recorded.
fn hidden_status_bar_dump(dir: &Path, scratch: &Path) -> PathBuf {
    hide(dir, &["id=4c6a"], &scratch.join("hidden-status.txt"))
}

/// The recorded no-cutout dump with the sources whose line has any of `ids` not visible, written
/// to `path`.
fn hide(dir: &Path, ids: &[&str], path: &Path) -> PathBuf {
    let text = std::fs::read_to_string(dir.join("dumpsys-window-displays-nocutout-api36.txt")).expect("recorded dump");
    let edited: Vec<String> = text
        .lines()
        .map(|l| {
            if l.contains("InsetsSource") && ids.iter().any(|id| l.contains(id)) {
                l.replace("visible=true", "visible=false")
            } else {
                l.to_owned()
            }
        })
        .collect();
    assert_ne!(edited.join("\n"), text.trim_end(), "the recorded dump has no source with {ids:?}");
    std::fs::write(path, edited.join("\n")).expect("edited dump");
    path.to_owned()
}

/// A hidden bar is not in `system_bars.visible`, `tappable_element` or `mandatory_system_gestures`,
/// stays in `system_bars.stable`, and `system_chrome` says so.
#[test]
fn the_java_server_reads_hidden_bars_from_a_recorded_dump_with_them_hidden() {
    let Some((tools, java)) = host_jdk() else {
        eprintln!("SKIP: no javac, java or android.jar on this host");
        return;
    };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-core/testdata");
    let edges = |top: i64, bottom: i64, left: i64, right: i64| json!({"top": top, "bottom": bottom, "left": left, "right": right});
    let chrome = |visibility: &str, status: &str, nav: &str| json!({"visibility": visibility, "status_bar": status, "navigation_bar": nav});
    let cases = [
        (
            "status",
            vec!["id=4c6a"],
            json!({
                "system_bars": {"visible": edges(0, 48, 0, 0), "stable": edges(48, 48, 0, 0)},
                "mandatory_system_gestures": edges(0, 64, 0, 0),
                "tappable_element": edges(0, 0, 0, 0),
                "system_chrome": chrome("partial", "hidden", "visible"),
            }),
        ),
        (
            "both",
            vec!["id=4c6a", "id=8f190001", "id=8f190005", "id=8f190006"],
            json!({
                "system_bars": {"visible": edges(0, 0, 0, 0), "stable": edges(48, 48, 0, 0)},
                "mandatory_system_gestures": edges(0, 0, 0, 0),
                "tappable_element": edges(0, 0, 0, 0),
                "system_chrome": chrome("hidden", "hidden", "hidden"),
            }),
        ),
    ];
    let scratch = sim_core::scratch::Scratch::new("simee-insets");
    for (name, ids, expected) in cases {
        let path = hide(&dir, &ids, &scratch.join(name));
        let out =
            run_harness_with(&tools, &java, "SimeeUiInsetsHarness", &[path.to_str().expect("utf-8 path"), "0", "720", "1280", "none"]);
        let got: Value = serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{name}: {e}: {out}"));
        for (field, want) in expected.as_object().expect("object") {
            assert_eq!(&got[field], want, "{name}: {field}");
        }
        // What is hidden for the bars is not for the gesture areas or the cutout.
        assert_eq!(got["system_gestures"], edges(0, 0, 60, 60), "{name}");
    }
}

/// #4470: a frame is current until a content-changing event is seen, whatever else happens; a read
/// that a change overlaps is stale from the start; another epoch or a read not yet made never is.
#[test]
fn the_java_server_says_a_frame_is_stale_once_the_content_changed_since() {
    let Some((tools, java)) = host_jdk() else {
        eprintln!("SKIP: no javac, java or android.jar on this host");
        return;
    };
    let text = run_harness(&tools, &java, "SimeeUiFrameHarness");
    let got: Vec<&str> = text.lines().collect();
    assert_eq!(
        got,
        [
            // Though nothing changed between the two.
            "reads that start from no cached nodes 2",
            // Content, window state, windows, text and scroll events; not a click, focus, notification or announcement.
            "types yyyyynnnnn",
            "fresh current current stale stale",
            "changed stale stale",
            "read after 6 current stale",
            "during 7 stale",
            "next 8 current stale",
            "epoch true",
            "listener 1 stale",
            // Nothing in 200 ms: the action changed nothing.
            r#"held {"t":"acted","accepted":true,"offered":true,"held":{"ms":200,"changed":false,"quiet":true}}"#,
            // An event while the action ran, then one 30 ms after: quiet 50 ms after the last.
            r#"held {"t":"acted","accepted":true,"offered":true,"held":{"ms":50,"changed":true,"quiet":true}}"#,
            r#"held {"t":"acted","accepted":true,"offered":true,"held":{"ms":80,"changed":true,"quiet":true}}"#,
            r#"held {"t":"acted","accepted":true,"offered":true,"held":{"ms":270,"changed":true,"quiet":true}}"#,
            // Too late for the first event, and one that never stops: the cap.
            r#"held {"t":"acted","accepted":true,"offered":true,"held":{"ms":200,"changed":false,"quiet":true}}"#,
            r#"held {"t":"acted","accepted":true,"offered":true,"held":{"ms":500,"changed":true,"quiet":false}}"#,
            "held current",
            "event stale",
            "identical current base true",
            "again stale",
            "during stale",
            "quiet current",
            "joiner true current",
            "first 1 true true",
            "resync 2 true",
            "quiet join 2 false",
            "hosts true false false",
            "compose join [500]",
            "same [500, 500] 0 current false",
            "changed [500, 500, 500] 1 stale current",
            "nobody [500, 500, 500]",
            "behind true true false",
            "overflow false [reply 1, reply 2] true",
            "after true [reply 1, reply 2, next] true",
            "replies true false",
            "too many true [] false false",
        ],
        "{text}"
    );
}

#[test]
fn the_java_server_registers_the_handler_overload_of_the_display_listener() {
    let Some((tools, java)) = host_jdk() else {
        eprintln!("SKIP: no javac, java or android.jar on this host");
        return;
    };
    let text = run_harness(&tools, &java, "SimeeUiListenerHarness");
    let got: Vec<&str> = text.lines().collect();
    assert_eq!(
        got,
        [
            // The fewest arguments, and a Handler, whatever order the methods come in.
            "releases [DisplayListener, Handler]",
            "api33 [DisplayListener, Handler, long]",
            "executors none",
            // Added, removed and changed for the events, no private events, the shell's package.
            "args3 [listener, null, 7]",
            "args4 [listener, null, 7, com.android.shell]",
            "quiet 0 0",
            "turned 0 1",
            "cold 1",
            "attach true true",
            "attached quiet 0 0",
            "attached turned 0 1",
            "added 1",
        ],
        "{text}"
    );
}

#[test]
fn an_answer_limit_cuts_a_read_a_silent_server_never_answers_and_ends_with_its_scope() {
    let stream = fake_server(|_| vec![]);
    let mut client = UiClient::new(stream).expect("client");
    let start = Instant::now();
    let e = with_answer_limit(Duration::from_millis(60), || client.observe_value()).expect_err("no answer");
    assert!(e.contains("didn't answer `observe`"), "{e}");
    assert!(e.contains("within 60ms"), "the error names the limit that applied, not ANSWER_LIMIT: {e}");
    assert!(!e.contains("15s"), "{e}");
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    assert_eq!(ANSWER_BOUND.with(std::cell::Cell::get), None, "the limit ends with its scope");
}

#[test]
fn an_observe_without_a_limit_scope_names_the_default_answer_limit() {
    let stream = fake_server(|_| vec![]);
    let mut client = UiClient::new(stream).expect("client");
    // The default limit is 15 s: stand in for it by checking the text `expect` builds from its limit.
    let e = client.expect("observe", Instant::now() - Duration::from_millis(1), ANSWER_LIMIT).expect_err("late");
    assert!(e.contains("within 15s"), "{e}");
}

#[test]
fn a_framework_that_is_coming_up_is_told_from_a_start_that_failed_for_good() {
    for coming in [
        "the UI server couldn't start: connect: UiAutomation didn't connect: android.os.DeadObjectException",
        "extract: the UI server closed the connection",
        "the UI server's watch failed (restarted): system_server restarted",
        "the UI server refused `observe` (extract): IllegalStateException: no display the windows are on could be read: [0, 0, 0]",
        "connect: UiAutomation didn't connect: java.util.concurrent.TimeoutException",
        // The services are absent while the new system_server comes up (#4524 review).
        "the UI server couldn't start: connect: UiAutomation didn't connect: NullPointerException: Attempt to invoke virtual method on a null object reference",
        "connect: UiAutomation didn't connect: android.os.DeadSystemException",
    ] {
        assert!(framework_coming_up(coming), "{coming}");
    }
    for failed in [
        "busy: another UiAutomation client holds the device's accessibility connection",
        "the UI server couldn't start: no d8",
        // An NPE from anywhere but the connect is a bug to show, not a framework to wait for.
        "the UI server refused `observe` (extract): NullPointerException: Attempt to read from a null array",
        "not_booted: adb: device 'emulator-5554' not found",
        "the action may or may not have run: the connection failed after `act` was sent (closed the connection)",
    ] {
        assert!(!framework_coming_up(failed), "{failed}");
    }
}

/// #4524 review: a start canceled after it launched its server stops that process by the pid it
/// printed (never by name) and leaves no log, so nothing comes up later holding UiAutomation.
#[cfg(unix)]
#[test]
fn a_start_canceled_after_launching_stops_the_server_it_launched() {
    let d = FakeDevice::new("cancel-kills");
    d.set("probe", "api 36\npushed\n");
    d.set("launched", "812\n");
    d.set("log", "");
    let bound = StartBound { deadline: Instant::now() + Duration::from_secs(600), canceled: Box::new(|| true) };
    let err = with_start_bound(bound, || d.adb.ui_start_with(&no_build)).expect_err("canceled");
    assert!(err.starts_with("canceled"), "{err}");
    let calls = d.calls();
    let kill = calls.iter().find(|c| c.contains("kill 812")).unwrap_or_else(|| panic!("no kill: {calls:?}"));
    assert!(kill.contains("app_process"), "guarded by the command line: {kill}");
    assert!(calls.iter().any(|c| c.contains("rm -f /data/local/tmp/simee-ui-start-")), "log removed: {calls:?}");
    assert!(!calls.iter().any(|c| c.contains("pkill") || c.contains("killall")), "{calls:?}");
}
