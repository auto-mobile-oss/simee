//! `prototype` against a fake CtrlProxy: a WebSocket server on a loopback socket that sends
//! CtrlProxy's `connected` greeting, then answers each request from a recorded payload.
#![allow(clippy::unwrap_used)]

use std::net::TcpListener;
use std::thread::{self, JoinHandle};

use serde_json::json;
use tungstenite::Message;

use super::*;

/// The requests the fake received, in order, once the client hung up.
type Seen = JoinHandle<Vec<Value>>;

/// Serves one connection: greets with `supported`, then sends `reply`'s frames for each request,
/// until the client closes. `reply` returns nothing to close the socket instead.
fn fake(supported: Vec<&'static str>, mut reply: impl FnMut(&Value) -> Option<Vec<Value>> + Send + 'static) -> (Client, Seen) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        let hello = json!({"type": "connected", "id": 1, "supportedCommands": supported, "timestamp": 1});
        ws.send(Message::text(hello.to_string())).unwrap();
        let mut seen = Vec::new();
        while let Ok(message) = ws.read() {
            let Message::Text(text) = message else { continue };
            let request: Value = serde_json::from_str(text.as_str()).unwrap();
            let frames = reply(&request);
            seen.push(request);
            let Some(frames) = frames else {
                let _ = ws.close(None);
                break;
            };
            for frame in frames {
                ws.send(Message::text(frame.to_string())).unwrap();
            }
        }
        seen
    });
    let timeouts = Timeouts { connect: Duration::from_secs(5), call: Duration::from_millis(500) };
    (Client::connect(port, timeouts).unwrap(), seen)
}

/// What CtrlProxy answers a request with: `prototype_result`, echoing the request's id.
fn result(request: &Value, extra: Value) -> Value {
    let mut frame = json!({"type": "prototype_result", "requestId": request["requestId"], "success": true, "timestamp": 2});
    frame.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    frame
}

fn event(sequence: u64, kind: &str, name: &str) -> Value {
    json!({"type": "prototype_event", "timestamp": 3, "id": "home", "sequence": sequence, "kind": kind, "name": name,
           "payload": {"x": 1}, "state": {}})
}

/// A fake that answers each request kind with a plain success, and a tap after a show.
fn answering() -> impl FnMut(&Value) -> Option<Vec<Value>> + Send + 'static {
    |request| {
        Some(match request["type"].as_str().unwrap() {
            "show_prototype" => vec![result(request, json!({"missingAssets": []})), event(1, "emit", "tapped")],
            "patch_prototype" => vec![result(request, json!({"revision": 7}))],
            "inspect_prototypes" => {
                vec![result(request, json!({"prototypes": [{"id": "home", "persistent": false, "state": {}, "lastSequence": 1}]}))]
            }
            _ => vec![result(request, json!({}))],
        })
    }
}

fn spec(text: &str) -> Value {
    json!({"id": "home", "window": {"placement": {"type": "fullscreen"}}, "root": {"type": "text", "text": text}, "data": {"title": "Home"}, "state": {"count": 0}})
}

fn call(state: &mut State, p: Value) -> Result<Value, String> {
    let plan = parse(&p)?;
    run(state, "emulator-5554", plan, || Err("no CtrlProxy to connect to".into()), 1_000)
}

fn state_with(client: Client) -> State {
    let mut state = State::default();
    state.adopt("emulator-5554", client);
    state
}

#[test]
fn show_then_patch_then_dismiss_send_the_right_requests_and_count_revisions() {
    let (client, seen) = fake(vec![], answering());
    let mut state = state_with(client);

    let shown = call(&mut state, json!({"action": "show", "spec": spec("one")})).unwrap();
    assert_eq!((shown["id"].as_str(), shown["revision"].as_u64()), (Some("home"), Some(1)), "{shown}");

    let ops = json!([{"op": "replace", "path": "/data/title", "value": "Hello"}]);
    let patched = call(&mut state, json!({"action": "patch", "id": "home", "patch": ops})).unwrap();
    assert_eq!((patched["revision"].as_u64(), patched["device_revision"].as_u64()), (Some(2), Some(7)), "{patched}");

    let status = call(&mut state, json!({"action": "status"})).unwrap();
    let home = &status["prototypes"][0];
    assert_eq!(home["revision"], 2, "{status}");
    assert_eq!(home["revisions"][1]["operation"], "patch");
    assert_eq!(home["revisions"][1]["device_revision"], 7);
    assert_eq!(status["connected"], true);

    let inspected = call(&mut state, json!({"action": "inspect"})).unwrap();
    assert_eq!(inspected["prototypes"][0]["id"], "home", "{inspected}");

    let dismissed = call(&mut state, json!({"action": "dismiss", "id": "home"})).unwrap();
    assert_eq!(dismissed["dismissed"], json!(["home"]));
    let after = call(&mut state, json!({"action": "status"})).unwrap();
    assert_eq!(after["prototypes"], json!([]), "a dismissed prototype is no longer shown: {after}");
    let history = call(&mut state, json!({"action": "status", "id": "home"})).unwrap();
    assert_eq!(history["prototypes"][0]["shown"], false);
    assert_eq!(history["prototypes"][0]["revision"], 2, "its revisions are kept");

    drop(state);
    let seen = seen.join().unwrap();
    let kinds: Vec<_> = seen.iter().map(|r| r["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["show_prototype", "patch_prototype", "inspect_prototypes", "dismiss_prototype"]);
    let ids: Vec<_> = seen.iter().map(|r| r["requestId"].as_str().unwrap()).collect();
    assert_eq!(ids, ["simee-1", "simee-2", "simee-3", "simee-4"], "each request has its own id");
    assert_eq!(seen[0]["spec"]["id"], "home");
    assert_eq!(seen[1]["id"], "home");
    assert_eq!(seen[1]["ops"], ops);
    assert!(seen[1].get("baseRevision").is_none(), "a data patch built on no revision sends none");
    assert_eq!(seen[3]["id"], "home");
}

#[test]
fn an_invalid_spec_is_refused_before_any_message_is_sent() {
    let (client, seen) = fake(vec![], answering());
    let mut state = state_with(client);
    let e = call(&mut state, json!({"action": "show", "spec": {"id": "home", "window": {"placement": {"type": "fullscreen"}}, "root": {"type": "no-such-node"}}}))
        .unwrap_err();
    assert!(e.contains("invalid spec at root"), "{e}");
    let e = call(&mut state, json!({"action": "show", "spec": "{\"id\": 3}"})).unwrap_err();
    assert!(e.contains("invalid spec at"), "{e}");
    drop(state);
    assert!(seen.join().unwrap().is_empty(), "nothing reached the device");
}

#[test]
fn a_stale_or_invalid_patch_is_refused_before_it_is_sent() {
    let (client, seen) = fake(vec![], answering());
    let mut state = state_with(client);
    call(&mut state, json!({"action": "show", "spec": spec("one")})).unwrap();
    let set = |value: &str| json!([{"op": "replace", "path": "/state/count", "value": value}]);
    // A /state patch must say which revision it was built on.
    let e = call(&mut state, json!({"action": "patch", "id": "home", "patch": set("a")})).unwrap_err();
    assert!(e.contains("needs `base_revision`"), "{e}");
    // Built on revision 1, which lands as 2.
    let landed = call(&mut state, json!({"action": "patch", "id": "home", "base_revision": 1, "patch": set("a")})).unwrap();
    assert_eq!(landed["revision"], 2, "{landed}");
    // Built on revision 1 again, but the latest is 2.
    let e = call(&mut state, json!({"action": "patch", "id": "home", "base_revision": 1, "patch": set("b")})).unwrap_err();
    assert!(e.contains("stale `base_revision` 1") && e.contains("revision 2"), "{e}");
    let e = call(&mut state, json!({"action": "patch", "id": "home", "base_revision": 9, "patch": set("b")})).unwrap_err();
    assert!(e.contains("no revision 9"), "{e}");
    // A patch the validator rejects, or that doesn't apply, never leaves the host.
    let bad = json!([{"op": "replaceNode", "id": "nowhere", "node": {"type": "text", "text": "x"}}]);
    let e = call(&mut state, json!({"action": "patch", "id": "home", "patch": bad})).unwrap_err();
    assert!(e.contains("fails at"), "{e}");
    let wrong = json!([{"op": "replace", "path": "/root", "value": {}}]);
    let e = call(&mut state, json!({"action": "patch", "id": "home", "patch": wrong})).unwrap_err();
    assert!(e.contains("fails at"), "{e}");
    let e = call(&mut state, json!({"action": "patch", "id": "other", "patch": set("c")})).unwrap_err();
    assert!(e.contains("Unknown prototype \"other\""), "{e}");
    drop(state);
    let seen = seen.join().unwrap();
    assert_eq!(seen.len(), 2, "only the show and the one good patch were sent: {seen:?}");
    assert_eq!(seen[1]["baseRevision"], 0, "the device's revision is unknown until it answers with one");
}

/// CtrlProxy's rule: a patch of a state key changed after `baseRevision` conflicts. The show was
/// the device's revision 5; `typed` is a value the user gave `count` at revision 6.
fn numbering(typed: Option<Value>) -> impl FnMut(&Value) -> Option<Vec<Value>> + Send + 'static {
    move |request| {
        let (at, count) = typed.clone().map_or((5, json!(0.0)), |value| (6, value));
        let conflict = json!({"success": false, "error": "Prototype state changed", "revision": at,
                              "conflict": {"revision": at, "state": {"count": count}}});
        Some(vec![match (request["type"].as_str().unwrap(), request["baseRevision"].as_u64()) {
            ("patch_prototype", Some(base)) if base < at => result(request, conflict),
            ("patch_prototype", Some(_)) => result(request, json!({"revision": at + 1})),
            ("patch_prototype", None) => result(request, json!({"success": false, "error": "baseRevision is required"})),
            _ => result(request, json!({})),
        }])
    }
}

#[test]
fn the_first_state_patch_after_a_show_learns_the_devices_revision() {
    let (client, seen) = fake(vec![], numbering(None));
    let mut state = state_with(client);
    call(&mut state, json!({"action": "show", "spec": spec("one")})).unwrap();
    let set = json!([{"op": "replace", "path": "/state/count", "value": 3}]);
    let landed = call(&mut state, json!({"action": "patch", "id": "home", "base_revision": 1, "patch": set})).unwrap();
    assert_eq!((&landed["revision"], &landed["device_revision"]), (&json!(2), &json!(6)), "{landed}");
    drop(state);
    let bases: Vec<Value> = seen.join().unwrap()[1..].iter().map(|r| r["baseRevision"].clone()).collect();
    assert_eq!(bases, [0, 5], "asked, then built on what the device holds");
}

#[test]
fn a_state_the_user_changed_is_reported_and_the_next_patch_can_build_on_it() {
    let (client, seen) = fake(vec![], numbering(Some(json!(9))));
    let mut state = state_with(client);
    call(&mut state, json!({"action": "show", "spec": spec("one")})).unwrap();
    let patch = |base: u64| json!({"action": "patch", "id": "home", "base_revision": base, "patch": [{"op": "replace", "path": "/state/count", "value": 3}]});
    let e = call(&mut state, patch(1)).unwrap_err();
    assert!(e.contains(r#"{"count":9}"#) && e.contains("revision 2"), "{e}");
    let landed = call(&mut state, patch(2)).unwrap();
    assert_eq!((&landed["revision"], &landed["device_revision"]), (&json!(3), &json!(7)), "{landed}");
    drop(state);
    let bases: Vec<Value> = seen.join().unwrap()[1..].iter().map(|r| r["baseRevision"].clone()).collect();
    assert_eq!(bases, [0, 6], "the user's change is never overwritten unseen");
}

#[test]
fn await_event_returns_a_pushed_tap_once_and_times_out_with_none() {
    let (client, seen) = fake(vec![], answering());
    let mut state = state_with(client);
    call(&mut state, json!({"action": "show", "spec": spec("one")})).unwrap();

    let first = call(&mut state, json!({"action": "await_event", "id": "home", "timeout_ms": 500})).unwrap();
    assert_eq!(first["timed_out"], false, "{first}");
    assert_eq!(first["event"], json!({"sequence": 1, "kind": "emit", "name": "tapped", "payload": {"x": 1}}));

    let status = call(&mut state, json!({"action": "status", "id": "home"})).unwrap();
    assert_eq!(status["prototypes"][0]["events"]["pending"], 0, "{status}");
    assert_eq!(status["prototypes"][0]["events"]["last_sequence"], 1);

    let none = call(&mut state, json!({"action": "await_event", "id": "home", "timeout_ms": 100})).unwrap();
    assert_eq!((none["event"].is_null(), none["timed_out"].as_bool()), (true, Some(true)), "{none}");
    drop(state);
    seen.join().unwrap();
}

#[test]
fn await_event_reads_a_frame_pushed_while_it_waits_and_filters() {
    // The tap comes after the show's reply: only a wait sees it.
    let (client, seen) = fake(vec![], |request| match request["type"].as_str().unwrap() {
        "show_prototype" => Some(vec![result(request, json!({}))]),
        "inspect_prototypes" => Some(vec![
            event(1, "change", "field"),
            event(2, "emit", "tapped"),
            event(2, "emit", "again"),
            result(request, json!({"prototypes": []})),
        ]),
        _ => Some(vec![result(request, json!({}))]),
    });
    let mut state = state_with(client);
    call(&mut state, json!({"action": "show", "spec": spec("one")})).unwrap();
    // The device sends buffered events ahead of an inspect's reply; they are kept for a wait.
    call(&mut state, json!({"action": "inspect"})).unwrap();
    let tap = call(&mut state, json!({"action": "await_event", "id": "home", "name": "tapped", "timeout_ms": 500})).unwrap();
    assert_eq!(tap["event"]["sequence"], 2, "{tap}");
    let kept = call(&mut state, json!({"action": "await_event", "id": "home", "kind": "change", "timeout_ms": 500})).unwrap();
    assert_eq!(kept["event"]["name"], "field", "an event a filter skipped stays pending: {kept}");
    let dup = call(&mut state, json!({"action": "await_event", "id": "home", "timeout_ms": 100})).unwrap();
    assert_eq!(dup["timed_out"], true, "a repeated sequence is a duplicate: {dup}");
    let e = call(&mut state, json!({"action": "await_event", "id": "never-shown", "timeout_ms": 100})).unwrap_err();
    assert!(e.contains("isn't shown"), "{e}");
    drop(state);
    seen.join().unwrap();
}

#[test]
fn a_dead_connection_is_reported_dropped_and_never_replayed() {
    let (client, first) = fake(vec![], |_| None);
    let mut state = state_with(client);
    let e = call(&mut state, json!({"action": "show", "spec": spec("one")})).unwrap_err();
    assert!(e.contains("nothing was replayed"), "{e}");
    assert!(state.clients.is_empty(), "the broken connection is dropped");
    assert!(state.revisions.ids().is_empty(), "a show that didn't land is not a revision");
    assert_eq!(first.join().unwrap().len(), 1, "the request was sent once");

    // The next call connects afresh, and sends its own request.
    let (second, seen) = fake(vec![], answering());
    let mut second = Some(second);
    let plan = parse(&json!({"action": "show", "spec": spec("one")})).unwrap();
    let shown = run(&mut state, "emulator-5554", plan, || second.take().ok_or_else(|| "connected twice".to_owned()), 2_000).unwrap();
    assert_eq!(shown["revision"], 1);
    drop(state);
    assert_eq!(seen.join().unwrap().len(), 1);
}

#[test]
fn a_connection_closed_between_calls_is_replaced_and_only_what_is_still_shown_is_kept() {
    let (client, seen) = fake(vec![], answering());
    let mut state = state_with(client);
    for id in ["home", "gone"] {
        let mut spec = spec("one");
        spec["id"] = json!(id);
        call(&mut state, json!({"action": "show", "spec": spec})).unwrap();
    }
    state.adopt("emulator-5554", fake_closing());
    thread::sleep(Duration::from_millis(300));
    seen.join().unwrap();
    // CtrlProxy restarted: its `inspect` still has "home" alone.
    let (second, seen) = fake(vec![], answering());
    let mut second = Some(second);
    let plan = parse(&json!({"action": "inspect"})).unwrap();
    run(&mut state, "emulator-5554", plan, || second.take().ok_or_else(|| "connected twice".to_owned()), 2_000).unwrap();
    let status = call(&mut state, json!({"action": "status"})).unwrap();
    assert_eq!((&status["connected"], status["prototypes"].as_array().unwrap().len()), (&json!(true), 1), "{status}");
    assert_eq!(status["prototypes"][0]["id"], "home", "{status}");
    let e = call(&mut state, json!({"action": "await_event", "id": "gone", "timeout_ms": 100})).unwrap_err();
    assert!(e.contains("isn't shown"), "{e}");
    drop(state);
    assert_eq!(seen.join().unwrap().len(), 2, "one to ask what is there, one for the call");
}

#[test]
fn status_says_a_closed_connection_is_closed() {
    let (client, seen) = fake(vec![], answering());
    let mut state = state_with(client);
    call(&mut state, json!({"action": "show", "spec": spec("one")})).unwrap();
    state.adopt("emulator-5554", fake_closing());
    thread::sleep(Duration::from_millis(300));
    let status = call(&mut state, json!({"action": "status"})).unwrap();
    assert_eq!((&status["connected"], &status["prototypes"][0]["shown"]), (&json!(false), &json!(false)), "{status}");
    drop(state);
    seen.join().unwrap();
}

#[test]
fn a_ctrlproxy_that_doesnt_decode_the_request_is_told_so() {
    let (client, seen) = fake(vec!["request_tap_coordinates"], answering());
    let mut state = state_with(client);
    let e = call(&mut state, json!({"action": "show", "spec": spec("one")})).unwrap_err();
    assert!(e.contains("doesn't decode `show_prototype`"), "{e}");
    assert!(state.clients.contains_key("emulator-5554"), "the connection is fine and is kept");
    drop(state);
    assert!(seen.join().unwrap().is_empty());
}

#[test]
fn a_device_refusal_is_the_calls_error_and_records_nothing() {
    let (client, seen) = fake(vec![], |request| {
        Some(vec![
            json!({"type": "prototype_result", "requestId": request["requestId"], "success": false, "error": "no renderer", "timestamp": 2}),
        ])
    });
    let mut state = state_with(client);
    let e = call(&mut state, json!({"action": "show", "spec": spec("one")})).unwrap_err();
    assert!(e.contains("no renderer"), "{e}");
    assert!(state.revisions.ids().is_empty());
    assert!(state.shown.is_empty());
    drop(state);
    seen.join().unwrap();
}

#[test]
fn parameters_are_checked_per_action() {
    let bad = |p: Value| parse(&p).unwrap_err();
    assert!(bad(json!({"action": "fly"})).contains("unknown action"));
    assert!(bad(json!({"action": "show"})).contains("needs `spec`"));
    assert!(bad(json!({"action": "show", "spec": spec("a"), "id": "x"})).contains("not `id`"));
    assert!(bad(json!({"action": "patch", "patch": []})).contains("needs `id`"));
    assert!(bad(json!({"action": "patch", "id": "home"})).contains("array of ops"));
    assert!(bad(json!({"action": "dismiss"})).contains("exactly one"));
    assert!(bad(json!({"action": "dismiss", "id": "home", "all": true})).contains("exactly one"));
    assert!(bad(json!({"action": "await_event"})).contains("needs `id`"));
    assert!(bad(json!({"action": "status", "timeout_ms": 5})).contains("`timeout_ms` is for `action: await_event`"));
    assert!(bad(json!({"action": "await_event", "id": "h", "timeout_ms": "soon"})).contains("whole number"));
    assert_eq!(parse(&json!({"action": "await_event", "id": "h", "timeout_ms": 9_999_999})).unwrap().wait, AWAIT_MAX);
    assert!(parse(&json!({"action": "dismiss", "all": true})).unwrap().id.is_none());
}

#[test]
fn a_connection_that_dies_during_a_wait_is_dropped_not_kept() {
    let (client, seen) = fake(vec![], answering());
    let mut state = state_with(client);
    call(&mut state, json!({"action": "show", "spec": spec("one")})).unwrap();
    // The device's socket closes while a wait is reading it.
    state.adopt("emulator-5554", fake_closing());
    call(&mut state, json!({"action": "await_event", "id": "home", "after_sequence": 1, "timeout_ms": 2000})).map(|_| ()).unwrap_err();
    assert!(state.clients.is_empty(), "the dead connection is dropped, so the next call connects afresh");
    let e = call(&mut state, json!({"action": "await_event", "id": "home", "timeout_ms": 100})).unwrap_err();
    assert!(e.contains("no CtrlProxy to connect to"), "the next call asks for a new connection: {e}");
    drop(state);
    seen.join().unwrap();
}

/// A client whose server closes the socket as soon as the client has connected.
fn fake_closing() -> Client {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        let hello = json!({"type": "connected", "id": 1, "supportedCommands": [], "timestamp": 1});
        ws.send(Message::text(hello.to_string())).unwrap();
        thread::sleep(Duration::from_millis(100));
        let _ = ws.close(None);
        let _ = ws.flush();
    });
    Client::connect(port, Timeouts { connect: Duration::from_secs(5), call: Duration::from_millis(500) }).unwrap()
}

/// #4874: an MCP client's calls each run on a thread and session of their own. What one shows, the
/// next patches, and a patch gets in while another call waits for an event.
#[test]
fn calls_on_other_threads_share_the_prototype_and_a_wait_lets_a_patch_in() {
    let (client, seen) = fake(vec![], |request| match request["type"].as_str().unwrap() {
        "patch_prototype" => Some(vec![result(request, json!({"revision": 7})), event(1, "emit", "tapped")]),
        _ => Some(vec![result(request, json!({}))]),
    });
    lock(&device_state("emulator-4874")).adopt("emulator-4874", client);
    let on = |p: Value| {
        std::thread::spawn(move || {
            let plan = parse(&p)?;
            run_shared(&device_state("emulator-4874"), "emulator-4874", &plan, || Err("no CtrlProxy to connect to".into()))
        })
    };
    on(json!({"action": "show", "spec": spec("one")})).join().unwrap().expect("shown");
    let waiting = on(json!({"action": "await_event", "id": "home", "timeout_ms": 20_000}));
    std::thread::sleep(Duration::from_millis(50));
    let ops = json!([{"op": "replace", "path": "/data/title", "value": "Hello"}]);
    let patched = on(json!({"action": "patch", "id": "home", "patch": ops})).join().unwrap().expect("patched");
    assert_eq!(patched["revision"], 2, "{patched}");
    let got = waiting.join().unwrap().expect("an event");
    assert_eq!(got["event"]["name"], "tapped", "{got}");
    let gone = on(json!({"action": "dismiss", "id": "home"})).join().unwrap().expect("dismissed");
    assert_eq!(gone["dismissed"], json!(["home"]));
    lock(&DEVICES).clear();
    seen.join().unwrap();
}
