//! Prototypes on host ART with the app played by a thread at the other end of its socket.
#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Write};

use super::super::tests::{call as on_device, fake, form, keeping, set, state_with};
use super::*;

type Answers = Box<dyn FnMut(&Value) -> Option<Vec<Value>> + Send>;

/// An app that shows `spec` and answers as `reply` does for a device that showed it. A patch whose value is "crash"
/// lands and then ends the app. So do "vanish" after any answer, "swallow" before one and "leave" once it landed, with
/// nothing that says why.
fn app(spec: Value, mut reply: Answers, of: Stamped, used: &Use) -> Option<String> {
    let mut to = of.socket.try_clone().unwrap();
    let mut lines = 0;
    let mut say = |v: Value| {
        lines += u64::from(v["type"] != "host");
        writeln!(to, "{v}").ok();
        lines
    };
    // What a device gets with a show is in this one's APK.
    reply(&json!({"type": "show_prototype", "spec": spec}));
    for line in BufReader::new(of.socket).lines() {
        let request: Value = serde_json::from_str(&line.ok()?).unwrap();
        match request["type"].as_str().unwrap() {
            "hello" => {
                assert_eq!(request["token"], of.token.as_str());
                let can = ["get_prototype_status", "patch_prototype"];
                say(json!({"type": "hello_result", "protocolVersion": 1, "appInstanceId": "i", "capabilities": can}));
                say(json!({"type": "host", "event": "started", "package": "a.b", "activity": "a.b.Main", "ms": 9,
                           "stood_in": [{"kind": "service", "name": "x"}]}));
            }
            "get_prototype_status" => {
                let mut asked = request.clone();
                asked["type"] = json!("inspect_prototypes");
                for mut answer in reply(&asked).unwrap() {
                    let mut status = answer["prototypes"][0].take();
                    status["shown"] = json!(true);
                    answer["status"] = status;
                    say(answer);
                }
            }
            "patch_prototype" => {
                if request["ops"][0]["value"] == "swallow" {
                    return Some("signal 9".into());
                }
                let (mut sent, mut landed) = (0, true);
                for answer in reply(&request).unwrap() {
                    landed &= answer["success"] != false;
                    sent = say(answer);
                }
                if request["ops"][0]["value"] == "vanish" {
                    return Some("signal 9".into());
                }
                if landed && request["ops"][0]["value"] == "leave" {
                    return Some("signal 9".into());
                }
                if landed && request["ops"][0]["value"] == "crash" {
                    say(json!({"type": "host", "event": "failed", "error": "the app crashed on main"}));
                    return Some("the app crashed on main".into());
                }
                say(json!({"type": "host", "event": "screen", "lines": sent, "asked_ns": 1_000_000, "first_ns": 3_500_000,
                           "last_ns": 9_000_000, "settled": true, "texts": ["new"], "stood_in": []}));
            }
            _ => {}
        }
        if used.stop.load(Ordering::SeqCst) {
            return None;
        }
    }
    None
}

/// Closes the socket for every handle to it, as the end of a process does.
fn close(socket: File) {
    std::os::unix::net::UnixStream::from(std::os::fd::OwnedFd::from(socket)).shutdown(std::net::Shutdown::Both).ok();
}

/// `prototype` calls on host ART whose apps answer as [`keeping`] does with `typed`.
struct Bench {
    apps: Mutex<Apps>,
    typed: Vec<(usize, &'static str, Value)>,
}

impl Bench {
    fn new(typed: Vec<(usize, &'static str, Value)>) -> Bench {
        Bench { apps: Mutex::default(), typed }
    }

    fn call(&self, p: Value) -> Result<Value, String> {
        let plan = parse(&p)?;
        check(&plan)?;
        let spec = p["spec"].clone();
        let start = |of: Stamped, used: Arc<Use>| {
            let (spec, reply) = (spec.clone(), Box::new(keeping(self.typed.clone())));
            // The real one ends when its process does, which a test's thread learns from the flag.
            let socket = of.socket.try_clone().unwrap();
            let (watched, gone) = (used.clone(), of.socket.try_clone().unwrap());
            std::thread::spawn(move || {
                while !watched.stop.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                close(socket);
            });
            let app = move || {
                let ended = app(spec, reply, of, &used);
                close(gone);
                ended
            };
            Ok((std::thread::spawn(app), Vec::new()))
        };
        act(&self.apps, &How { stamp: &|_, _| Ok(()), start: &start }, plan, &p)
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        dismiss_apps(&self.apps, None).ok();
    }
}

fn named(id: &str) -> Value {
    let mut spec = form();
    spec["id"] = json!(id);
    spec
}

/// The same calls get the same answers from an emulator's CtrlProxy and from an app on host ART: a patch that lands, one
/// built on an old revision, one that conflicts with what the user did, one on top of that, and one that needs a restart.
#[test]
fn the_same_calls_get_the_same_answers_as_on_a_device() {
    // Before the fifth request: the show, the first patch, what the device holds, and that patch again come first.
    let typed = vec![(5, "count", json!(9))];
    let calls = [
        json!({"action": "show", "spec": form()}),
        set(1, "count", json!(3)),
        set(1, "count", json!(4)),
        set(2, "count", json!(5)),
        set(3, "count", json!(6)),
        json!({"action": "patch", "id": "home", "patch": [{"op": "replace", "path": "/window/placement/type", "value": "sheet"}]}),
        json!({"action": "patch", "id": "home", "patch": [{"op": "replace", "path": "/state/count", "value": 1}]}),
    ];
    let (client, _seen) = fake(vec![], keeping(typed.clone()));
    let mut device = state_with(client);
    let host = Bench::new(typed);
    let mut answers = Vec::new();
    for call in calls {
        let there = on_device(&mut device, call.clone());
        let mut here = host.call(call.clone());
        if let Ok(v) = &mut here {
            assert_eq!(v["via"], "host_art", "{v}");
            for own in ["device", "restarted", "stood_in", "screen"] {
                v.as_object_mut().unwrap().remove(own);
            }
            v["via"] = json!("ctrlproxy");
        }
        let there = there.map(|mut v| {
            v.as_object_mut().unwrap().remove("device");
            v
        });
        assert_eq!(here, there, "{call}");
        answers.push(there);
    }
    let refused = |i: usize| answers[i].clone().unwrap_err();
    assert_eq!(answers[1].as_ref().unwrap()["revision"], 2);
    assert!(refused(2).contains("stale"), "{}", refused(2));
    assert!(refused(3).contains(r#"{"count":9}"#), "{}", refused(3));
    assert_eq!(answers[4].as_ref().unwrap()["revision"], 4);
    assert!(refused(5).contains("`show` the changed spec"), "{}", refused(5));
    assert!(refused(6).contains("needs `base_revision`") && !refused(6).contains("`show`"), "{}", refused(6));
}

#[test]
fn a_patch_says_when_its_frame_was_drawn_and_a_new_show_that_the_app_was_started_again() {
    let b = Bench::new(vec![]);
    let show = json!({"action": "show", "spec": named("frames")});
    let shown = b.call(show.clone()).unwrap();
    assert_eq!((&shown["restarted"], &shown["device"]["start_ms"]), (&json!(false), &json!(9)), "{shown}");
    assert_eq!(shown["stood_in"][0]["name"], "x");
    let mut patch = set(1, "count", json!(3));
    patch["id"] = json!("frames");
    let screen = b.call(patch).unwrap()["screen"].clone();
    let expected = json!({"drawn": true, "first_frame_ms": 2.5, "last_frame_ms": 8.0, "settled": true, "texts": ["new"]});
    assert_eq!(screen, expected);
    let status = b.call(json!({"action": "status"})).unwrap();
    assert_eq!((&status["prototypes"][0]["shown"], &status["connected"]), (&json!(true), &json!(true)), "{status}");
    assert_eq!(b.call(show).unwrap()["restarted"], true);
    assert_eq!(b.call(json!({"action": "dismiss", "all": true})).unwrap()["dismissed"], json!(["frames"]));
    let e = b.call(json!({"action": "inspect"})).unwrap();
    assert_eq!(e["prototypes"], json!([]));
}

#[test]
fn an_app_that_fails_with_a_patch_is_told_and_gone() {
    let b = Bench::new(vec![]);
    b.call(json!({"action": "show", "spec": named("fails")})).unwrap();
    let mut patch = set(1, "name", json!("crash"));
    patch["id"] = json!("fails");
    let e = b.call(patch.clone()).unwrap_err();
    assert!(e.contains("the patch landed") && e.contains("crashed on main"), "{e}");
    while b.apps.lock().unwrap().running.values().any(|r| !r.thread.is_finished()) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let e = b.call(patch).unwrap_err();
    assert!(e.contains("no app on host ART shows \"fails\" (the app crashed on main)") && e.contains("`show` starts one"), "{e}");
}

#[test]
fn an_app_that_ends_during_a_call_is_told_with_its_reason() {
    let b = Bench::new(vec![]);
    for (how, landed) in [("vanish", false), ("swallow", false), ("leave", true)] {
        let id = format!("ends-{how}");
        b.call(json!({"action": "show", "spec": named(&id)})).unwrap();
        let mut patch = set(1, "name", json!(how));
        patch["id"] = json!(id);
        let e = b.call(patch.clone()).unwrap_err();
        assert!(e.contains("(signal 9)") && e.contains("`show` starts "), "{how}: {e}");
        assert_eq!(e.contains("the patch landed"), landed, "{how}: {e}");
        assert!(!e.contains("connects afresh"), "{how}: {e}");
        assert!(ids(&b.apps).is_empty(), "{how}");
        let e = b.call(patch).unwrap_err();
        assert!(e.contains(&format!("no app on host ART shows \"{id}\" (signal 9)")), "{how}: {e}");
    }
}

#[test]
fn the_app_unused_the_longest_makes_room_for_a_third() {
    let b = Bench::new(vec![]);
    for id in ["room1", "room2"] {
        b.call(json!({"action": "show", "spec": named(id)})).unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut patch = set(1, "count", json!(3));
    patch["id"] = json!("room1");
    b.call(patch).unwrap();
    let third = b.call(json!({"action": "show", "spec": named("room3")})).unwrap();
    assert_eq!(third["ended"], json!(["room2"]), "{third}");
    assert_eq!(ids(&b.apps).into_iter().collect::<Vec<_>>(), ["room1", "room3"]);
    let e = b.call(json!({"action": "await_event", "id": "room2"})).unwrap_err();
    assert!(e.contains("made room for \"room3\""), "{e}");
}

#[test]
fn an_app_is_not_idle_while_a_call_is_about_it() {
    let used = Arc::new(Use { stop: AtomicBool::new(false), calls: AtomicUsize::new(0), last: Mutex::new(Instant::now()) });
    std::thread::sleep(Duration::from_millis(2));
    assert!(used.idle() > Duration::ZERO);
    let busy = Busy::new(&used);
    assert_eq!(used.idle(), Duration::ZERO);
    drop(busy);
    assert!(used.idle() < Duration::from_secs(60));
}

#[test]
fn what_an_app_of_its_own_cant_do_is_refused_before_anything_starts() {
    let b = Bench::new(vec![]);
    let e = b.call(json!({"action": "clear_storage", "id": "a"})).unwrap_err();
    assert!(e.contains("isn't for host-art"), "{e}");
    let e = b.call(json!({"action": "show", "spec": form(), "mock_backends": {"a": {}}})).unwrap_err();
    assert!(e.contains("no network"), "{e}");
    assert!(call(&json!({"action": "status", "device": DEVICE, "backend": "stock"})).unwrap_err().contains("no stock path"));
}

/// The real app, never greeted: its agent gives up after 5 s, and the process ends with it.
#[test]
#[ignore = "needs host ART, a system image and a template in SIMEE_PROTOTYPE_TEMPLATE"]
fn a_real_app_that_is_never_greeted_ends() {
    let folder = WorkDir::new(&std::env::temp_dir()).unwrap();
    let apk = folder.0.join("app.apk");
    let spec = json!({"id": "ungreeted", "window": {"placement": {"type": "fullscreen"}}, "root": {"type": "text", "text": "Hello"}});
    stamp(&json!({"spec": spec}), &apk).unwrap();
    let (_ours, theirs) = pair().unwrap();
    let used = Arc::new(Use { stop: AtomicBool::new(false), calls: AtomicUsize::new(1), last: Mutex::new(Instant::now()) });
    let (app, _) = start(Stamped { apk, folder, socket: theirs, token: "t".into() }, used.clone()).unwrap();
    let end = Instant::now() + Duration::from_secs(40);
    while !app.is_finished() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    let ended = app.is_finished();
    used.stop.store(true, Ordering::SeqCst);
    let why = app.join().unwrap();
    assert!(ended, "it still ran after 40 s");
    assert_eq!(why.as_deref(), Some("it ended by itself"));
}

/// What the user typed and how far they scrolled stay with a patch to the data, to a node on the screen and to a row
/// that is scrolled off it.
#[test]
#[ignore = "needs host ART, a system image and a template in SIMEE_PROTOTYPE_TEMPLATE"]
fn typed_text_and_the_scroll_position_stay_with_a_patch() {
    let rows: Vec<Value> = (1..=40).map(|n| json!({"id": n, "name": format!("Row {n}")})).collect();
    let spec = json!({
        "id": "typed",
        "window": {"placement": {"type": "fullscreen"}},
        "state": {"name": ""},
        "data": {"title": "First title", "rows": rows},
        "root": {"type": "column", "style": {"width": "fill", "height": "fill"}, "children": [
            {"type": "text", "id": "title", "text": "{data:/title}"},
            {"type": "textField", "id": "name", "stateKey": "name", "label": "Name"},
            {"type": "list", "id": "rows", "style": {"width": "fill", "height": "fill"}, "repeat": {"items": {"path": "/rows"}, "as": "row", "key": "id"},
             "children": [{"type": "text", "text": "{row.name}", "style": {"padding": {"top": 24, "bottom": 24}}}]}
        ]}
    });
    let apps = Mutex::default();
    let steps = ["swipe 500,1900 500,900 400", "tap Name", "text Ada Lovelace"];
    let begin = |of: Stamped, used: Arc<Use>| start_with(&steps, of, used);
    let call = |p: Value| act(&apps, &How { stamp: &stamp, start: &begin }, parse(&p).unwrap(), &p);
    call(json!({"action": "show", "spec": spec})).unwrap();
    // The answer to a show doesn't wait for the steps.
    let end = Instant::now() + Duration::from_secs(20);
    let typed = loop {
        let there = call(json!({"action": "inspect"})).unwrap();
        if there.to_string().contains("Ada Lovelace") || Instant::now() > end {
            break there;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(typed.to_string().contains("Ada Lovelace"), "nothing was typed: {typed:#}");

    let patch = |op: Value| {
        let answer = call(json!({"action": "patch", "id": "typed", "patch": [op]})).unwrap();
        let texts: Vec<String> = serde_json::from_value(answer["screen"]["texts"].clone()).unwrap();
        let rows: Vec<String> = texts.iter().filter(|t| t.starts_with("Row ")).cloned().collect();
        (texts, rows)
    };
    let (texts, before) = patch(json!({"op": "replace", "path": "/data/title", "value": "Second title"}));
    assert!(texts.iter().any(|t| t == "Second title") && texts.iter().any(|t| t.contains("Ada Lovelace")), "{texts:?}");
    assert!(!before.is_empty() && !before.contains(&"Row 1".to_owned()), "the list isn't scrolled: {texts:?}");
    let node = json!({"type": "text", "id": "title", "text": "Now {data:/title}"});
    for (op, new) in [
        (json!({"op": "replaceNode", "id": "title", "node": node}), "Now Second title"),
        (json!({"op": "replace", "path": "/data/rows/0/name", "value": "Another first row"}), "Now Second title"),
    ] {
        let (texts, rows) = patch(op.clone());
        assert!(texts.iter().any(|t| t == new) && texts.iter().any(|t| t.contains("Ada Lovelace")), "{op}: {texts:?}");
        assert_eq!(rows, before, "{op}");
    }
    dismiss_apps(&apps, None).unwrap();
}
