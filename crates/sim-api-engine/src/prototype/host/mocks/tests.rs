//! Calls and channels to a mock backend, as `net` sends them there. The engine's own rules are tested
//! in `sim_prototype` (`tests/it/mock.rs`, `mock_rooms.rs`).
#![allow(clippy::unwrap_used)]

use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use sim_prototype::host::{FromDevice, parse};

use super::super::net::{Net, call, events, websocket};
use super::*;

const SHOP: &str = "https://shop.mock.automobile.invalid";

fn mocks(definition: Value) -> Mocks {
    let mocks = Mocks::default();
    mocks.define(check(&Map::from_iter([("shop".to_owned(), definition)])).unwrap()).unwrap();
    mocks
}

fn asked(fields: Value) -> Call {
    let mut body = json!({"requestId": "r", "prototypeId": "p", "method": "GET", "timeoutMs": 5000});
    body.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    let FromDevice::Call(asked) = parse("prototype_request", body.as_object().unwrap()) else { panic!("{body} refused") };
    asked
}

fn get(mocks: &Mocks, fields: Value) -> Result<Answered, Problem> {
    call(&Net::new(mocks.clone()), &asked(fields), &AtomicBool::new(false))
}

#[test]
fn a_call_is_answered_by_the_backend_its_url_names() {
    let mocks = mocks(json!({
        "collections": {"cats": [{"id": 1, "name": "Tom"}]},
        "routes": [{"method": "GET", "path": "/hello", "status": 203, "headers": {"X-A": "1"}, "body": {"to": "{query.q}"}}],
    }));
    let got = get(&mocks, json!({"url": format!("{SHOP}/hello?q=a%20b")})).unwrap();
    assert_eq!((got.status, got.headers["X-A"].as_str(), got.body), (203, "1", json!({"to": "a b"})));
    let made = get(&mocks, json!({"method": "POST", "url": format!("{SHOP}/cats"), "body": "{\"name\":\"Kit\"}"})).unwrap();
    assert_eq!((made.status, &made.body["name"]), (201, &json!("Kit")), "JSON text is read as JSON");
    let id = made.body["id"].as_str().unwrap();
    assert_eq!((id.len(), id.as_bytes()[14], id.matches('-').count()), (36, b'4', 4), "{id}");
    assert_eq!(get(&mocks, json!({"method": "POST", "url": format!("{SHOP}/cats"), "body": "words"})).unwrap().status, 400);
    let head = get(&mocks, json!({"method": "HEAD", "url": format!("{SHOP}/cats")})).unwrap();
    assert_eq!((head.status, head.body), (405, Value::Null), "a HEAD has no body");

    let seen: Vec<Value> = mocks.log("shop", 1).unwrap().iter().map(|e| json!([e["method"], e["path"], e["status"]])).collect();
    assert_eq!(json!(seen), json!([["POST", "/cats", 201], ["POST", "/cats", 400], ["HEAD", "/cats", 405]]));
    let what = mocks.describe("shop").unwrap();
    assert_eq!((&what["origin"], &what["collections"], &what["routes"]), (&json!(SHOP), &json!({"cats": 2}), &json!(1)));
}

#[test]
fn what_a_call_can_run_into_has_its_code() {
    let mocks = mocks(json!({
        "collections": {"log": []},
        "routes": [
            {"method": "GET", "path": "/slow", "delayMs": 5000},
            {"method": "GET", "path": "/big", "body": ["{query.q}", "{query.q}"]},
        ],
        "actors": [{"on": {"route": "GET /slow"}, "do": [{"append": "log", "value": {}}]}],
    }));
    let code = |fields: Value| get(&mocks, fields).unwrap_err().code;
    assert_eq!(code(json!({"url": "https://nope.mock.automobile.invalid/"})), "network");
    assert_eq!(code(json!({"url": "ws://shop.mock.automobile.invalid/"})), "invalid_url");
    assert_eq!(code(json!({"url": format!("{SHOP}/slow"), "timeoutMs": 40})), "timeout");
    assert_eq!(code(json!({"url": format!("{SHOP}/big?q={}", "z".repeat(max_response_bytes() / 2))})), "too_large");
    assert!(mocks.log("shop", 0).unwrap().is_empty() && mocks.describe("shop").unwrap()["collections"]["log"] == 0, "nothing was changed");
}

#[test]
fn a_definition_is_checked_and_a_device_has_so_many() {
    let refused = |all: Value| check(all.as_object().unwrap()).unwrap_err();
    assert!(refused(json!({"Shop": {}})).contains("\"Shop\" isn't 1 to 31"));
    assert!(refused(json!({"shop": {"rooms": [{"path": "r"}]}})).contains("at shop.rooms[0].path: path must look like"));
    let mocks = mocks(json!({}));
    let many = |from: usize, to: usize| check(&(from..to).map(|n| (format!("b{n}"), json!({}))).collect()).unwrap();
    mocks.define(many(1, MAX_MOCK_BACKENDS)).unwrap();
    assert!(mocks.define(many(1, MAX_MOCK_BACKENDS + 1)).unwrap_err().contains("at most 16"));
    mocks.define(many(1, 3)).unwrap();
    assert_eq!(mocks.ids().len(), MAX_MOCK_BACKENDS);
    assert!(mocks.clear("shop") && !mocks.clear("shop"));
    assert!(mocks.describe("shop").unwrap_err().contains("no mock backend \"shop\""));
}

/// What a channel told, one line each.
struct Told(Sender<String>);

impl Tells for Told {
    fn opened(&self, protocol: Option<&str>) -> bool {
        self.0.send(format!("opened {}", protocol.unwrap_or("-"))).is_ok()
    }

    fn message(&self, data: &str, _: Option<&str>, _: Option<&str>) -> bool {
        self.0.send(data.to_owned()).is_ok()
    }
}

/// A channel on a thread, which says how it ended last.
struct Kept {
    told: Receiver<String>,
    commands: Sender<Command>,
    stop: Arc<AtomicBool>,
}

fn keep(mocks: &Mocks, kind: &str, target: &str) -> Kept {
    let scheme = if kind == "sse" { "https" } else { "wss" };
    let body = json!({"connectionId": "c", "prototypeId": "p", "channel": "x", "kind": kind, "protocols": ["v1", "v2"],
                      "url": format!("{scheme}://shop.mock.automobile.invalid{target}")});
    let FromDevice::Open(open) = parse("prototype_channel_open", body.as_object().unwrap()) else { panic!("{body} refused") };
    let (tell, told) = mpsc::channel();
    let (commands, commanded) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let (net, stopped) = (Net::new(mocks.clone()), stop.clone());
    thread::spawn(move || {
        let tells = Told(tell);
        let ended = if open.events { events(&net, &open, &tells, &stopped) } else { websocket(&net, &open, &tells, &commanded, &stopped) };
        let _ = tells.0.send(match ended {
            Ok(Closed { code, reason }) => format!("closed {code:?} {reason:?}"),
            Err(Problem { code, status, .. }) => format!("{code} {status:?}"),
        });
    });
    Kept { told, commands, stop }
}

impl Kept {
    fn next(&self) -> String {
        self.told.recv_timeout(Duration::from_secs(10)).unwrap()
    }
}

fn chat() -> Mocks {
    mocks(json!({
        "collections": {"messages": []},
        "rooms": [{"path": "/rooms/:id", "onConnect": ["hi {query.me}"], "relay": true, "timeline": [{"afterMs": 60000, "frame": "late"}]}],
        "broadcasts": {"messages": {"room": "/rooms/{item:/room}", "frame": "{item:/text}"}},
    }))
}

#[test]
fn a_websocket_talks_in_its_room_and_closes_with_the_devices_code() {
    let mocks = chat();
    let (ana, bo) = (keep(&mocks, "websocket", "/rooms/a?me=ana"), keep(&mocks, "websocket", "/rooms/a?me=bo"));
    assert_eq!([ana.next(), ana.next(), bo.next(), bo.next()], ["opened v1", "hi ana", "opened v1", "hi bo"]);
    ana.commands.send(Command::Send("hello".into())).unwrap();
    assert_eq!(bo.next(), "hello");
    assert_eq!(mocks.publish("shop", "/rooms/a", &json!({"n": 1})), Ok(2));
    assert_eq!([ana.next(), bo.next()], [r#"{"n":1}"#, r#"{"n":1}"#]);
    get(&mocks, json!({"method": "POST", "url": format!("{SHOP}/messages"), "body": {"room": "a", "text": "stored"}})).unwrap();
    assert_eq!([ana.next(), bo.next()], ["stored", "stored"]);
    ana.commands.send(Command::Close(Some(4000), Some("bye".into()))).unwrap();
    assert_eq!(ana.next(), "closed Some(4000) Some(\"bye\")");
    // Said just before the end, and still heard.
    assert_eq!(mocks.publish("shop", "/rooms/a", &json!("last")), Ok(1));
    mocks.clear("shop");
    assert_eq!([bo.next(), bo.next()], ["last", "closed Some(1001) Some(\"Mock backend \\\"shop\\\" was cleared.\")"]);
}

#[test]
fn an_event_stream_listens_and_a_replaced_backend_ends_it() {
    let mocks = chat();
    let (stream, stopped) = (keep(&mocks, "sse", "/rooms/a?me=ana"), keep(&mocks, "sse", "/rooms/a"));
    assert_eq!([stream.next(), stream.next(), stopped.next(), stopped.next()], ["opened -", "hi ana", "opened -", "hi "]);
    stopped.stop.store(true, Ordering::Relaxed);
    assert_eq!(stopped.next(), "closed None None");
    assert_eq!(mocks.publish("shop", "/rooms/a", &json!("x")), Ok(1), "a stopped one has left");
    mocks.define(check(&Map::from_iter([("shop".to_owned(), json!({}))])).unwrap()).unwrap();
    assert_eq!([stream.next(), stream.next()], ["x", "closed None None"]);
    assert_eq!(keep(&mocks, "sse", "/rooms/a").next(), "handshake_failed Some(404)");
    mocks.clear("shop");
    assert_eq!(keep(&mocks, "websocket", "/rooms/a").next(), "network None");
}
