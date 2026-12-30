//! `prototype` against a fake CtrlProxy: a WebSocket server on a loopback socket that sends
//! CtrlProxy's `connected` greeting, then answers each request from a recorded payload.
#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread::{self, JoinHandle};

use serde_json::json;
use tungstenite::Message;

use super::*;

mod items;
mod kept;
mod media;
mod preview;

/// The requests the fake received, in order, once the client hung up.
type Seen = JoinHandle<Vec<Value>>;

/// Serves one connection: greets with `supported`, then sends `reply`'s frames for each request,
/// until the client closes. `reply` returns nothing to close the socket instead.
pub(super) fn fake(supported: Vec<&'static str>, mut reply: impl FnMut(&Value) -> Option<Vec<Value>> + Send + 'static) -> (Client, Seen) {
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

pub(super) fn spec(text: &str) -> Value {
    json!({"id": "home", "window": {"placement": {"type": "fullscreen"}}, "root": {"type": "text", "text": text}, "data": {"title": "Home"}, "state": {"count": 0}})
}

pub(super) fn call(state: &mut State, p: Value) -> Result<Value, String> {
    let plan = parse(&p)?;
    run(state, "emulator-5554", plan, || Err("no CtrlProxy to connect to".into()), 1_000)
}

pub(super) fn state_with(client: Client) -> State {
    let mut state = State::default();
    state.adopt("emulator-5554", client);
    state
}

#[test]
fn reset_goes_with_a_show_only_when_asked_for() {
    let (client, seen) = fake(vec![], answering());
    let mut state = state_with(client);
    call(&mut state, json!({"action": "show", "spec": spec("one")})).unwrap();
    call(&mut state, json!({"action": "show", "spec": spec("two"), "reset": true})).unwrap();
    drop(state);
    let shows: Vec<Value> = seen.join().unwrap().into_iter().filter(|r| r["type"] == "show_prototype").collect();
    assert_eq!(shows.iter().map(|r| &r["reset"]).collect::<Vec<_>>(), [&Value::Null, &json!(true)]);
    let patch = json!({"action": "patch", "id": "home", "patch": [], "reset": true});
    let refused = call(&mut State::default(), patch).unwrap_err();
    assert!(refused.contains("`reset` is for `action: show` only"), "{refused}");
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
    assert!(home["revisions"][1]["device_revision"].is_null(), "what changed on the device before 7 isn't known: {home}");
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

/// A device that keeps state as CtrlProxy does: the show is revision 5; every patch and every value
/// in `typed` (the request it comes before, the key, the value) is one more; a patch of a key changed
/// after its `baseRevision` conflicts, naming only the keys it touches; a secure key is never said.
pub(super) fn keeping(typed: Vec<(usize, &'static str, Value)>) -> impl FnMut(&Value) -> Option<Vec<Value>> + Send + 'static {
    let (mut at, mut asked, mut secure) = (5, 0, Vec::<String>::new());
    let mut kept: std::collections::BTreeMap<String, (Value, u64)> = std::collections::BTreeMap::new();
    move |request| {
        asked += 1;
        for (_, key, value) in typed.iter().filter(|(before, ..)| *before == asked) {
            at += 1;
            kept.insert((*key).to_owned(), (value.clone(), at));
        }
        let extra = match request["type"].as_str().unwrap() {
            "show_prototype" => {
                secure = request["spec"]["storage"]["secure"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                kept = request["spec"]["state"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), (v.clone(), at))).collect();
                json!({})
            }
            "inspect_prototypes" => json!({"prototypes": [{"id": "home", "state": said(&kept, &secure, |_, _| true)}]}),
            "patch_prototype" => {
                let ops: Vec<(String, Value)> = request["ops"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|op| Some((op["path"].as_str()?.strip_prefix("/state/")?.to_owned(), op["value"].clone())))
                    .collect();
                let base = request["baseRevision"].as_u64();
                let stale = |name: &str, rev: u64| ops.iter().any(|(n, _)| n == name) && base.is_some_and(|b| rev > b);
                if !ops.is_empty() && base.is_none() {
                    json!({"success": false, "error": "baseRevision is required"})
                } else if kept.iter().any(|(name, (_, rev))| stale(name, *rev)) {
                    json!({"success": false, "error": "Prototype state changed", "revision": at,
                           "conflict": {"revision": at, "state": said(&kept, &secure, stale)}})
                } else {
                    at += 1;
                    kept.extend(ops.into_iter().map(|(name, value)| (name, (value, at))));
                    json!({"revision": at})
                }
            }
            _ => json!({}),
        };
        Some(vec![result(request, extra)])
    }
}

/// The public part of what a [`keeping`] device holds, of the keys `only` picks.
fn said(kept: &std::collections::BTreeMap<String, (Value, u64)>, secure: &[String], only: impl Fn(&str, u64) -> bool) -> Value {
    kept.iter()
        .filter(|(name, (_, rev))| only(name, *rev) && !secure.contains(&format!("state:{name}")))
        .map(|(name, (value, _))| (name.clone(), value.clone()))
        .collect::<Map<_, _>>()
        .into()
}

pub(super) fn form() -> Value {
    let mut form = spec("one");
    form["state"] = json!({"count": 0, "name": "", "pin": ""});
    form["requires"] = json!({"platform": ["secureStorage"]});
    form["storage"] = json!({"version": 1, "keys": ["state:count"], "secure": ["state:pin"]});
    form
}

pub(super) fn set(base: u64, key: &str, value: Value) -> Value {
    json!({"action": "patch", "id": "home", "base_revision": base, "patch": [{"op": "replace", "path": format!("/state/{key}"), "value": value}]})
}

/// The bases of the patches a fake received, in order.
fn bases(seen: Seen) -> Vec<Value> {
    seen.join().unwrap().iter().filter(|r| r["type"] == "patch_prototype").map(|r| r["baseRevision"].clone()).collect()
}

#[test]
fn the_first_state_patch_after_a_show_learns_the_devices_revision() {
    let (client, seen) = fake(vec![], keeping(vec![]));
    let mut state = state_with(client);
    call(&mut state, json!({"action": "show", "spec": form()})).unwrap();
    let landed = call(&mut state, set(1, "count", json!(3))).unwrap();
    assert_eq!((&landed["revision"], &landed["device_revision"]), (&json!(2), &json!(6)), "{landed}");
    let next = call(&mut state, set(2, "count", json!(4))).unwrap();
    assert_eq!((&next["revision"], &next["device_revision"]), (&json!(3), &json!(7)), "{next}");
    drop(state);
    assert_eq!(bases(seen), [0, 5, 6], "asked, then built on what the device holds");
}

#[test]
fn a_state_the_user_changed_is_reported_and_the_next_patch_can_build_on_it() {
    let (client, seen) = fake(vec![], keeping(vec![(2, "count", json!(9))]));
    let mut state = state_with(client);
    call(&mut state, json!({"action": "show", "spec": form()})).unwrap();
    let e = call(&mut state, set(1, "count", json!(3))).unwrap_err();
    assert!(e.contains(r#"{"count":9}"#) && e.contains("revision 2"), "{e}");
    let landed = call(&mut state, set(2, "count", json!(3))).unwrap();
    assert_eq!((&landed["revision"], &landed["device_revision"]), (&json!(3), &json!(7)), "{landed}");
    drop(state);
    assert_eq!(bases(seen), [0, 6], "the user's change is never overwritten unseen");
}

/// The device's conflict names only the patched key: a value the user gave another one is said too,
/// or the next patch would overwrite it.
#[test]
fn a_change_to_a_key_the_patch_leaves_alone_is_reported_too() {
    let (client, seen) = fake(vec![], keeping(vec![(2, "name", json!("Ada"))]));
    let mut state = state_with(client);
    call(&mut state, json!({"action": "show", "spec": form()})).unwrap();
    let e = call(&mut state, set(1, "count", json!(3))).unwrap_err();
    assert!(e.contains(r#"{"name":"Ada"}"#) && e.contains("revision 2"), "{e}");
    call(&mut state, set(2, "count", json!(3))).unwrap();
    drop(state);
    assert_eq!(bases(seen), [0, 6]);
}

/// A value typed between two patches that both land doesn't hide behind the second one's revision.
#[test]
fn a_change_before_a_patch_that_lands_is_found_by_the_next_one() {
    // Requests: show, patch, inspect, patch again; the user types before the fifth, a patch of `count`.
    let (client, seen) = fake(vec![], keeping(vec![(5, "name", json!("Ada"))]));
    let mut state = state_with(client);
    call(&mut state, json!({"action": "show", "spec": form()})).unwrap();
    call(&mut state, set(1, "count", json!(3))).unwrap();
    call(&mut state, set(2, "count", json!(4))).unwrap();
    let e = call(&mut state, set(3, "name", json!(""))).unwrap_err();
    assert!(e.contains(r#"{"name":"Ada"}"#) && e.contains("revision 4"), "{e}");
    call(&mut state, set(4, "name", json!("Grace"))).unwrap();
    drop(state);
    assert_eq!(bases(seen), [0, 5, 6, 6, 8]);
}

/// The device never says what a secure key holds, so a patch of one isn't retried by itself.
#[test]
fn a_secure_value_is_never_overwritten_without_saying_so() {
    let (client, seen) = fake(vec![], keeping(vec![(2, "pin", json!("1234")), (2, "name", json!("Ada"))]));
    let mut state = state_with(client);
    call(&mut state, json!({"action": "show", "spec": form()})).unwrap();
    let e = call(&mut state, set(1, "pin", json!("0000"))).unwrap_err();
    assert!(e.contains("pin may hold what the user typed") && e.contains(r#"{"name":"Ada"}"#) && !e.contains("1234"), "{e}");
    call(&mut state, set(2, "pin", json!("0000"))).unwrap();
    drop(state);
    assert_eq!(bases(seen), [0, 7]);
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
    let shown = run(&mut state, "emulator-5554", plan, || second.take().map(Link::from).ok_or_else(|| "connected twice".to_owned()), 2_000)
        .unwrap();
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
    run(&mut state, "emulator-5554", plan, || second.take().map(Link::from).ok_or_else(|| "connected twice".to_owned()), 2_000).unwrap();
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

#[test]
fn simulate_steps_the_clock_delivers_an_event_and_queues_an_outcome() {
    let (client, seen) = fake(vec![], |r| {
        let extra = if r["type"] == "advance_prototype_clock" { json!({"fired": 2}) } else { json!({}) };
        Some(vec![result(r, extra)])
    });
    let mut state = state_with(client);
    let clock = call(&mut state, json!({"action": "simulate", "id": "home", "advance_time_ms": 250})).unwrap();
    assert_eq!(clock, json!({"id": "home", "advanced_ms": 250, "fired": 2, "simulated": true}));
    let event = call(&mut state, json!({"action": "simulate", "id": "home", "event": "battery.changed", "data": {"level": 5}})).unwrap();
    assert_eq!(event["delivered"], "battery.changed");
    let outcome = json!({"error": {"code": "cancelled"}});
    let queued = call(&mut state, json!({"action": "simulate", "id": "home", "call": "share.open", "outcome": outcome})).unwrap();
    assert_eq!(queued["queued"], "share.open");
    drop(state);
    let seen = seen.join().unwrap();
    assert_eq!((&seen[0]["type"], &seen[0]["advanceTimeMs"]), (&json!("advance_prototype_clock"), &json!(250)));
    assert_eq!((&seen[1]["type"], &seen[1]["data"]), (&json!("simulate_prototype_platform"), &json!({"level": 5})));
    assert_eq!((&seen[2]["type"], &seen[2]["outcome"]), (&json!("queue_prototype_call_outcome"), &outcome));
}

#[test]
fn a_push_to_an_app_names_the_app_and_nothing_else_does() {
    let push = json!({"type": "message", "notification": {"title": "Ada"}});
    let ask = |event: &str, data: &Value| json!({"action": "simulate", "id": "home", "bundle_id": "com.example.home", "event": event, "data": data});
    let plan = parse(&ask("notifications.push", &push)).unwrap();
    assert_eq!(plan.app_push(), Some(("com.example.home", "home", &push)));
    let answer = pushed("com.example.home", "home", &json!({"handled": false, "delivery": "notification"}));
    let want = json!({"id": "home", "bundle_id": "com.example.home", "delivered": "notifications.push", "simulated": true, "handled": false, "delivery": "notification"});
    assert_eq!(answer, want);
    assert!(parse(&ask("battery.changed", &json!({"level": 5}))).unwrap_err().contains("goes with `event: notifications.push` only"));
    assert!(parse(&json!({"action": "status", "bundle_id": "com.example.home"})).unwrap_err().contains("is for `action: simulate`"));
}

#[test]
fn a_push_says_whether_a_handler_took_it() {
    let (client, seen) = fake(vec![], |r| Some(vec![result(r, json!({"pushHandled": true, "pushDelivery": "foreground"}))]));
    let mut state = state_with(client);
    let push = json!({"type": "message", "data": {"sender": "Ada"}});
    let ask = |push: &Value| json!({"action": "simulate", "id": "home", "event": "notifications.push", "data": push});
    let sent = call(&mut state, ask(&push)).unwrap();
    let want = json!({"id": "home", "delivered": "notifications.push", "simulated": true, "handled": true, "delivery": "foreground"});
    assert_eq!(sent, want);
    let e = call(&mut state, ask(&json!({"data": {}}))).unwrap_err();
    assert!(e.contains("`type` is a name"), "{e}");
    drop(state);
    let seen = seen.join().unwrap();
    assert_eq!((seen.len(), &seen[0]["event"], &seen[0]["data"]), (1, &json!("notifications.push"), &push));
}

#[test]
fn a_long_clock_step_is_sent_an_hour_at_a_time() {
    let step = |seen: &[Value]| seen.iter().map(|r| r["advanceTimeMs"].as_u64().unwrap()).collect::<Vec<_>>();
    let ask = |ms: u64| json!({"action": "simulate", "id": "home", "advance_time_ms": ms});
    let (client, seen) = fake(vec![], |r| Some(vec![result(r, json!({"fired": 1}))]));
    let mut state = state_with(client);
    let day = call(&mut state, ask(9_000_000)).unwrap();
    assert_eq!(day, json!({"id": "home", "advanced_ms": 9_000_000, "fired": 3, "simulated": true}));
    drop(state);
    assert_eq!(step(&seen.join().unwrap()), [3_600_000, 3_600_000, 1_800_000]);

    let (client, seen) = fake(vec![], |r| {
        let last = r["advanceTimeMs"] == 1;
        Some(vec![json!({"type": "prototype_result", "requestId": r["requestId"], "success": !last, "error": last.then_some("no more")})])
    });
    let mut state = state_with(client);
    let e = call(&mut state, ask(3_600_001)).unwrap_err();
    assert!(e.contains("no more") && e.contains("3600000 of 3600001 ms"), "{e}");
    drop(state);
    assert_eq!(step(&seen.join().unwrap()), [3_600_000, 1]);
}

#[test]
fn a_bad_injection_or_asset_is_refused_before_the_device() {
    let bad = |p: Value| parse(&p).unwrap_err();
    let sim = |extra: Value| {
        let mut p = json!({"action": "simulate", "id": "home"});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        p
    };
    assert!(bad(json!({"action": "simulate", "advance_time_ms": 1})).contains("needs `id`"));
    assert!(bad(sim(json!({}))).contains("exactly one of"));
    assert!(bad(sim(json!({"advance_time_ms": 1, "event": "battery.changed", "data": {}}))).contains("exactly one of"));
    assert!(bad(sim(json!({"advance_time_ms": 0}))).contains("1 to 604800000"));
    assert!(bad(sim(json!({"event": "battery.changed"}))).contains("needs `data`"));
    assert!(bad(sim(json!({"event": "battery.gone", "data": {}}))).contains("unknown platform event"));
    assert!(bad(sim(json!({"call": "share.open"}))).contains("needs `outcome`"));
    assert!(bad(sim(json!({"advance_time_ms": 1, "outcome": {}}))).contains("goes with `call`"));
    assert!(bad(json!({"action": "status", "event": "x"})).contains("`event` is for `action: simulate`"));
    let save = |extra: Value| {
        let mut p = json!({"action": "save", "spec": spec("a")});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        p
    };
    assert!(bad(save(json!({"icon": "logo"}))).contains("isn't one"));
    assert!(bad(save(json!({"label": ""}))).contains("1 to 120"));
    assert!(bad(save(json!({"assets": [{"id": "a", "path": "rel.png"}]}))).contains("absolute"));
    // Absolute on every host: `/no/such.png` has no drive on Windows.
    let missing = std::env::temp_dir().join("simee-no-such-asset.png");
    assert!(bad(save(json!({"assets": [{"id": "a", "path": missing}]}))).contains("can't read asset"));
    assert!(bad(json!({"action": "delete_saved"})).contains("needs `id`"));
    assert!(bad(json!({"action": "list_saved", "id": "x"})).contains("lists every prototype"));
}

#[test]
fn save_sends_its_files_first_then_pins_and_a_refused_pin_keeps_the_save() {
    let dir = sim_core::scratch::Scratch::new("simee-proto");
    let png = dir.path().join("logo.png");
    let mp4 = dir.path().join("clip.mp4");
    std::fs::write(&png, b"\x89PNG\r\n\x1a\nxx").unwrap();
    let mut clip = b"\0\0\0\x18ftypisom".to_vec();
    clip.resize(sim_prototype::asset::CHUNK_BYTES + 5, 7);
    std::fs::write(&mp4, &clip).unwrap();
    let (client, seen) = fake(vec![], |r| {
        Some(vec![match r["type"].as_str().unwrap() {
            "save_prototype" => result(r, json!({"saved": {"id": "home", "slug": "home", "replaced": false}})),
            "pin_saved_prototype" => {
                json!({"type": "prototype_result", "requestId": r["requestId"], "success": false, "timestamp": 2, "error": "device locked"})
            }
            "list_saved_prototypes" => result(r, json!({"savedPrototypes": [{"id": "home", "label": "Home", "pinned": false}]})),
            "clear_prototype_storage" => result(r, json!({"cleared": 3})),
            _ => result(r, json!({})),
        }])
    });
    let mut state = state_with(client);
    let files = json!([{"id": "logo", "path": png}, {"id": "clip", "path": mp4}]);
    let saved = call(&mut state, json!({"action": "save", "spec": spec("a"), "assets": files, "icon": "logo", "pin": true})).unwrap();
    assert_eq!((&saved["saved"]["slug"], &saved["uploaded"]), (&json!("home"), &json!(["logo", "clip"])));
    assert_eq!(saved["media_sent"], "chunks");
    assert!(saved["pin_error"].as_str().unwrap().contains("device locked"), "{saved}");
    assert_eq!(call(&mut state, json!({"action": "list_saved"})).unwrap()["saved"][0]["label"], "Home");
    assert_eq!(call(&mut state, json!({"action": "clear_storage", "id": "home"})).unwrap()["cleared"], 3);
    assert_eq!(call(&mut state, json!({"action": "delete_saved", "id": "home"})).unwrap()["deleted"], true);
    drop(state);
    let seen = seen.join().unwrap();
    let kinds: Vec<_> = seen.iter().map(|r| r["type"].as_str().unwrap()).collect();
    assert_eq!(
        kinds[..7],
        [
            "put_prototype_asset",
            "put_prototype_asset_begin",
            "put_prototype_asset_chunk",
            "put_prototype_asset_chunk",
            "put_prototype_asset_commit",
            "save_prototype",
            "pin_saved_prototype"
        ]
    );
    assert_eq!((&seen[1]["size"], &seen[3]["offset"]), (&json!(clip.len()), &json!(sim_prototype::asset::CHUNK_BYTES)));
    assert_eq!((&seen[5]["label"], &seen[5]["icon"]), (&json!("home"), &json!("logo")));
}

/// A saved prototype opens in an activity, whose budget is 4 MiB; the overlay's is 1 MiB (#4054).
#[test]
fn save_takes_a_spec_that_show_is_too_small_for() {
    let mut large = spec("a");
    large["data"]["note"] = json!("n".repeat(1_100_000));
    let bad = |p: Value| parse(&p).expect_err("refused");
    assert!(bad(json!({"action": "show", "spec": large})).contains("invalid spec"));
    assert!(parse(&json!({"action": "save", "spec": large})).is_ok());
    large["data"]["note"] = json!("n".repeat(4_194_304));
    assert!(bad(json!({"action": "save", "spec": large})).contains("invalid spec"));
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
    lock(&DEVICES).remove("emulator-4874");
    seen.join().unwrap();
}

/// #2532: what a prototype asks of its host is done with no call under way, and stops with it.
#[test]
fn what_a_prototype_asks_of_the_host_is_answered_between_calls() {
    const DEVICE: &str = "emulator-2532";
    let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let at = server.local_addr().unwrap();
    thread::spawn(move || {
        for mut c in server.incoming().flatten() {
            // The whole request is one small write.
            let _ = std::io::Read::read(&mut c, &mut [0; 4096]);
            let _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n{\"cats\":[1]}");
        }
    });
    let (tell, told) = std::sync::mpsc::channel();
    let (client, seen) = fake(vec![], move |request| {
        Some(match request["type"].as_str().unwrap() {
            "show_prototype" => vec![
                result(request, json!({})),
                json!({"type": "prototype_request", "requestId": "a1", "prototypeId": "home", "method": "GET", "url": "http://api.test/"}),
                json!({"type": "prototype_channel_open", "connectionId": "c1", "prototypeId": "home", "channel": "x", "kind": "websocket",
                       "url": "ws://127.0.0.1/"}),
            ],
            "prototype_response" | "prototype_channel_closed" => {
                tell.send(request.clone()).unwrap();
                vec![]
            }
            _ => vec![result(request, json!({}))],
        })
    });
    let shared = device_state(DEVICE);
    {
        let mut state = lock(&shared);
        state.adopt(DEVICE, client);
        state.host = Some(Host::knowing("api.test", at));
    }
    let on = |p: Value| run_shared(&shared, DEVICE, &parse(&p).unwrap(), || Err("no CtrlProxy to connect to".into()));
    let mut asking = spec("one");
    let load = json!([{"type": "request", "method": "GET", "url": "http://api.test/", "into": "/data/cats"}]);
    asking["root"] = json!({"type": "button", "label": "Load", "onTap": load});
    on(json!({"action": "show", "spec": asking})).unwrap();
    let mut answers: Vec<Value> = (0..2).map(|_| told.recv_timeout(Duration::from_secs(10)).unwrap()).collect();
    answers.sort_by_key(|a| a["type"].to_string());
    assert_eq!((&answers[0]["connectionId"], &answers[0]["error"]["code"]), (&json!("c1"), &json!("blocked_destination")));
    assert_eq!((&answers[1]["requestId"], &answers[1]["body"]), (&json!("a1"), &json!({"cats": [1]})));

    on(json!({"action": "dismiss", "id": "home"})).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while lock(&shared).host.is_some() {
        assert!(Instant::now() < end, "still serving a prototype that is gone");
        thread::sleep(Duration::from_millis(10));
    }
    lock(&DEVICES).remove(DEVICE);
    drop(shared);
    seen.join().unwrap();
}

/// #2532: a mock backend answers what the shown prototype sends to its name, on the connection it asked over.
#[test]
fn a_mock_backend_answers_a_shown_prototype() {
    const DEVICE: &str = "emulator-2533";
    const URL: &str = "https://shop.mock.automobile.invalid/cats";
    let (tell, told) = std::sync::mpsc::channel();
    let (client, seen) = fake(vec![], move |request| {
        Some(match request["type"].as_str().unwrap() {
            "show_prototype" => vec![
                result(request, json!({})),
                json!({"type": "prototype_request", "requestId": "a1", "prototypeId": "home", "method": "GET", "url": URL}),
            ],
            "prototype_response" => {
                tell.send(request.clone()).unwrap();
                vec![]
            }
            _ => vec![result(request, json!({}))],
        })
    });
    let shared = device_state(DEVICE);
    lock(&shared).adopt(DEVICE, client);
    let on = |p: Value| run_shared(&shared, DEVICE, &parse(&p)?, || Err("no CtrlProxy to connect to".into()));
    let mut asking = spec("one");
    let load = json!([{"type": "request", "method": "GET", "url": URL, "into": "/data/cats"}]);
    asking["root"] = json!({"type": "button", "label": "Load", "onTap": load});
    on(json!({"action": "show", "spec": asking, "mock_backends": {"shop": {"collections": {"cats": [{"id": 1}]}}}})).unwrap();
    let answer = told.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!((&answer["requestId"], &answer["body"]), (&json!("a1"), &json!([{"id": 1}])));

    let log = on(json!({"action": "backend_log", "backend_id": "shop"})).unwrap();
    assert_eq!(log["backend_log"], json!([{"seq": 1, "method": "GET", "path": "/cats", "query": {}, "status": 200}]));
    let file = std::env::temp_dir().join(format!("simee-mock-{}.json", std::process::id()));
    std::fs::write(&file, r#"{"rooms": [{"path": "/r"}]}"#).unwrap();
    let defined = on(json!({"action": "define_backend", "backend_id": "chat", "definition": file.to_str().unwrap()})).unwrap();
    std::fs::remove_file(&file).unwrap();
    assert_eq!((&defined["backend"]["id"], &defined["backend"]["rooms"]), (&json!("chat"), &json!(1)));
    let said = on(json!({"action": "publish", "backend_id": "chat", "room": "/r", "frame": {"a": 1}})).unwrap();
    assert_eq!(said["backend"]["delivered"], 0);
    assert_eq!(on(json!({"action": "status"})).unwrap()["mock_backends"], json!(["chat", "shop"]));
    let cleared = on(json!({"action": "clear_backend", "backend_id": "chat"})).unwrap();
    assert_eq!(cleared["backend"], json!({"id": "chat", "origin": "https://chat.mock.automobile.invalid", "cleared": true}));
    for (wrong, why) in [
        (json!({"action": "publish", "backend_id": "chat", "room": "/r", "frame": 1}), "no mock backend \"chat\""),
        (json!({"action": "publish", "backend_id": "chat", "room": "r", "frame": 1}), "`publish` needs `room`"),
        (json!({"action": "define_backend", "backend_id": "chat"}), "`define_backend` needs `definition`"),
        (json!({"action": "define_backend", "backend_id": "chat", "definition": {"x": 1}}), "at chat.x: unknown key"),
        (json!({"action": "backend_log", "id": "chat"}), "takes the backend's `backend_id`"),
        (json!({"action": "clear_backend"}), "`clear_backend` needs `backend_id`"),
        (json!({"action": "status", "backend_id": "chat"}), "`backend_id` is for `action: define_backend`"),
        (json!({"action": "show", "spec": spec("one"), "mock_backends": []}), "`mock_backends` is an object"),
    ] {
        let e = on(wrong).unwrap_err();
        assert!(e.contains(why), "{e}");
    }
    on(json!({"action": "dismiss", "id": "home"})).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while lock(&shared).host.is_some() {
        assert!(Instant::now() < end, "still serving a prototype that is gone");
        thread::sleep(Duration::from_millis(10));
    }
    lock(&DEVICES).remove(DEVICE);
    drop(shared);
    seen.join().unwrap();
}

/// A fake prototype agent: takes one connection's `hello`, then answers each line from `reply`
/// (nothing closes the socket).
fn fake_agent(reply: impl FnMut(&Value) -> Option<Vec<Value>> + Send + 'static) -> (link::Agent, Seen) {
    fake_agent_with(&[], reply)
}

/// [`fake_agent`] with more capabilities.
fn fake_agent_with(
    more: &'static [&'static str],
    mut reply: impl FnMut(&Value) -> Option<Vec<Value>> + Send + 'static,
) -> (link::Agent, Seen) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
        let hello: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(hello, json!({"type": "hello", "token": "t0"}));
        let mut supported = vec![
            "show_prototype",
            "patch_prototype",
            "dismiss_prototype",
            "get_prototype_status",
            "put_prototype_asset",
            "simulate_prototype_platform",
        ];
        supported.extend(more);
        let hello = json!({"type": "hello_result", "agentVersion": "1", "protocolVersion": 1, "capabilities": supported});
        writeln!(stream, "{hello}").unwrap();
        let mut seen = Vec::new();
        while let Some(Ok(line)) = lines.next() {
            let request: Value = serde_json::from_str(&line).unwrap();
            let frames = reply(&request);
            seen.push(request);
            let Some(frames) = frames else { break };
            for frame in frames {
                writeln!(stream, "{frame}").unwrap();
            }
        }
        seen
    });
    let wait = Duration::from_millis(500);
    (link::Agent::connect(port, "t0", Duration::from_secs(5), wait).unwrap(), seen)
}

fn on_agent(agent: link::Agent) -> State {
    let mut state = State::default();
    state.adopt("emulator-5554", Link::Agent(Box::new(agent)));
    state
}

#[test]
fn an_ios_prototype_takes_the_same_calls_through_the_agent() {
    let mut last = String::new();
    let (agent, seen) = fake_agent(move |request| {
        Some(match request["type"].as_str().unwrap() {
            "show_prototype" => {
                last = request["spec"]["id"].as_str().unwrap().to_owned();
                // A pushed event may come before the reply.
                vec![event(1, "emit", "tapped"), result(request, json!({}))]
            }
            "get_prototype_status" => vec![result(request, json!({"status": {"shown": true, "id": last, "lastSequence": 1}}))],
            _ => vec![result(request, json!({}))],
        })
    });
    let mut state = on_agent(agent);
    let shown = call(&mut state, json!({"action": "show", "spec": spec("one")})).unwrap();
    assert_eq!((shown["id"].as_str(), shown["revision"].as_u64()), (Some("home"), Some(1)), "{shown}");
    let waited = call(&mut state, json!({"action": "await_event", "id": "home", "timeout_ms": 200})).unwrap();
    assert_eq!(waited["event"]["name"], "tapped", "{waited}");

    let mut other = spec("two");
    other["id"] = json!("second");
    call(&mut state, json!({"action": "show", "spec": other})).unwrap();
    let status = call(&mut state, json!({"action": "status"})).unwrap();
    let ids: Vec<_> = status["prototypes"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["second"], "the agent holds one prototype: the new one took the old one's place");
    let inspected = call(&mut state, json!({"action": "inspect"})).unwrap();
    assert_eq!(inspected["prototypes"][0]["id"], "second", "{inspected}");
    assert!(inspected.get("status").is_none(), "the same shape as CtrlProxy's list: {inspected}");

    drop(state);
    let kinds: Vec<_> = seen.join().unwrap().iter().map(|r| r["type"].as_str().unwrap().to_owned()).collect();
    assert_eq!(kinds, ["show_prototype", "show_prototype", "get_prototype_status"]);
}

#[test]
fn an_agent_that_shows_nothing_lists_nothing() {
    let (agent, _seen) = fake_agent(|request| Some(vec![result(request, json!({"status": {"shown": false, "id": null}}))]));
    let inspected = call(&mut on_agent(agent), json!({"action": "inspect"})).unwrap();
    assert_eq!(inspected["prototypes"], json!([]), "{inspected}");
}

#[test]
fn what_the_agent_lacks_is_named_and_nothing_is_sent() {
    let (agent, seen) = fake_agent(|request| Some(vec![result(request, json!({}))]));
    let mut state = on_agent(agent);
    let e = call(&mut state, json!({"action": "simulate", "id": "home", "advance_time_ms": 100})).unwrap_err();
    assert!(e.contains("this prototype agent doesn't decode `advance_prototype_clock`"), "{e}");
    let plan = parse(&json!({"action": "list_saved"})).unwrap();
    let e = refuse_saving(&plan).unwrap_err();
    assert!(e.contains("`list_saved` is Android only"), "{e}");
    assert!(refuse_saving(&parse(&json!({"action": "status"})).unwrap()).is_ok());
    drop(state);
    assert!(seen.join().unwrap().is_empty());
}

#[test]
fn an_agents_refusal_names_the_agent_and_its_death_drops_the_connection() {
    let mut answers = 0;
    let (agent, _seen) = fake_agent(move |request| {
        answers += 1;
        (answers == 1).then(|| vec![result(request, json!({"success": false, "error": "No prototype is shown"}))])
    });
    let mut state = on_agent(agent);
    let e = call(&mut state, json!({"action": "dismiss", "all": true})).unwrap_err();
    assert!(e.contains("the prototype agent: No prototype is shown"), "{e}");
    let e = call(&mut state, json!({"action": "dismiss", "all": true})).unwrap_err();
    assert!(e.contains("closed the connection"), "{e}");
    let e = call(&mut state, json!({"action": "dismiss", "all": true})).unwrap_err();
    assert!(e.contains("no CtrlProxy to connect to"), "the next call connects afresh: {e}");
}

#[test]
fn an_agent_that_stays_silent_keeps_its_connection() {
    let mut answers = 0;
    let (agent, _seen) = fake_agent(move |request| {
        answers += 1;
        Some(if answers == 1 { vec![] } else { vec![result(request, json!({}))] })
    });
    let mut state = on_agent(agent);
    let e = call(&mut state, json!({"action": "dismiss", "all": true})).unwrap_err();
    assert!(e.contains("didn't reply to dismiss_prototype"), "{e}");
    call(&mut state, json!({"action": "dismiss", "all": true})).unwrap();
}

/// CtrlProxy closes a connection that answers no ping, and dismisses the prototype with it.
#[test]
fn a_ping_between_calls_is_answered_while_a_prototype_is_shown() {
    const DEVICE: &str = "emulator-2534";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tell, told) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        let mut ws = tungstenite::accept(listener.accept().unwrap().0).unwrap();
        ws.send(Message::text(json!({"type": "connected", "id": 1, "supportedCommands": []}).to_string())).unwrap();
        while let Ok(message) = ws.read() {
            match message {
                Message::Text(text) => {
                    let request: Value = serde_json::from_str(&text).unwrap();
                    ws.send(Message::text(result(&request, json!({})).to_string())).unwrap();
                    ws.send(Message::Ping(vec![7].into())).unwrap();
                }
                Message::Pong(data) => tell.send(data.to_vec()).unwrap(),
                _ => {}
            }
        }
    });
    let shared = device_state(DEVICE);
    lock(&shared).adopt(DEVICE, Client::connect(port, Timeouts::default()).unwrap());
    let on = |p: Value| run_shared(&shared, DEVICE, &parse(&p).unwrap(), || Err("no CtrlProxy to connect to".into()));
    on(json!({"action": "show", "spec": spec("one")})).unwrap();
    assert_eq!(told.recv_timeout(Duration::from_secs(10)).unwrap(), [7], "with no call made");

    on(json!({"action": "dismiss", "id": "home"})).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while lock(&shared).kept {
        assert!(Instant::now() < end, "still reading for a prototype that is gone");
        thread::sleep(Duration::from_millis(10));
    }
    lock(&DEVICES).remove(DEVICE);
    drop(shared);
    server.join().unwrap();
}
