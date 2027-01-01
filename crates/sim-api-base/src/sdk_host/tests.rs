//! The host end against a fake SDK over a real Unix socket in a temporary directory.

#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Write};

use serde_json::{Value, json};
use sim_core::net::UnixStream;
use sim_core::scratch::Scratch;

use super::*;

const GOLDEN: &str = env!("CARGO_MANIFEST_DIR");

fn golden(name: &str) -> Value {
    let path = Path::new(GOLDEN).join("../../../sim-ui/testdata/sdk").join(name);
    serde_json::from_str(std::fs::read_to_string(path).unwrap().trim_end()).unwrap()
}

struct Sdk {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Sdk {
    fn connect(path: &Path) -> Sdk {
        let writer = UnixStream::connect(path).unwrap();
        let reader = writer.try_clone().unwrap();
        reader.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        Sdk { reader: BufReader::new(reader), writer }
    }

    fn send(&mut self, line: &Value) {
        writeln!(self.writer, "{line}").unwrap();
    }

    fn recv(&mut self) -> Value {
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("`{line}`: {e}"))
    }

    fn hello(&mut self, token: &str) {
        let mut hello = golden("msg-hello.jsonl");
        hello["token"] = json!(token);
        self.send(&hello);
    }
}

fn batch(id: &str) -> Value {
    let mut b = golden("msg-batch.jsonl");
    b["id"] = json!(id);
    b
}

#[test]
fn a_fake_sdk_says_hello_sends_batches_reads_them_back_and_answers_a_request() {
    let dir = Scratch::short("sdk-host");
    std::fs::create_dir_all(&dir).unwrap();
    let host = SdkHost::new("emulator-5554");
    let token = host.arm("com.example.app").unwrap();
    assert_eq!(token.len(), 64);
    let listener = host.listen_unix(&dir.path().join("sdk.sock")).unwrap();
    let mut sdk = Sdk::connect(listener.path());

    sdk.hello(&token);
    assert_eq!(sdk.recv(), golden("msg-welcome.jsonl"));
    assert_eq!(host.connected().len(), 1);
    assert_eq!(host.connected()[0].capabilities, golden("msg-hello.jsonl")["capabilities"]);

    sdk.send(&batch("b-0001"));
    sdk.send(&batch("b-0002"));
    let mut acked: Vec<Value> = vec![sdk.recv(), sdk.recv()];
    acked.sort_by_key(|a| a["id"].as_str().unwrap().to_owned());
    assert_eq!(acked[0], golden("msg-ack.jsonl"));
    assert_eq!(acked[1], json!({"t": "ack", "id": "b-0002", "result": "accepted"}));

    let read = host.events("com.example.app", 0, 100).unwrap();
    let kinds: Vec<_> = read.events.iter().map(|(_, e)| e.kind().unwrap().to_owned()).collect();
    assert_eq!(kinds, ["navigation", "crash", "hang", "navigation", "crash", "hang"]);
    assert_eq!((read.next, read.dropped), (6, 0));
    assert!(host.events("com.example.app", read.next, 100).unwrap().events.is_empty());

    // A repeat of an acked batch is acked again and stored once.
    sdk.send(&batch("b-0001"));
    assert_eq!(sdk.recv(), golden("msg-ack.jsonl"));
    assert_eq!(host.cursor("com.example.app"), Some(6));

    let answer = host.request("com.example.app", None, "trigger", json!({"trigger": "biometric.success"}), 5000).unwrap();
    let req = sdk.recv();
    assert_eq!((req["t"].as_str(), req["kind"].as_str()), (Some("req"), Some("trigger")));
    sdk.send(&json!({"t": "res", "id": req["id"], "ok": true, "body": {"handled": true}}));
    assert_eq!(answer.recv_timeout(Duration::from_secs(10)).unwrap(), Ok(Some(json!({"handled": true}))));

    assert!(host.request("com.example.app", None, "trigger", json!({}), 0).is_err(), "payload checked before sending");
    assert!(host.request("com.other", None, "capabilities", json!({}), 0).is_err(), "no connection");
}

/// #4553
#[test]
fn a_route_holds_while_the_process_that_reported_it_is_connected() {
    let dir = Scratch::short("sdk-host-route");
    std::fs::create_dir_all(&dir).unwrap();
    let host = SdkHost::new("emulator-5554");
    let token = host.arm("com.example.app").unwrap();
    let listener = host.listen_unix(&dir.path().join("sdk.sock")).unwrap();
    let start = |pid: u32| {
        let mut sdk = Sdk::connect(listener.path());
        let mut hello = golden("msg-hello.jsonl");
        (hello["token"], hello["pid"]) = (json!(token), json!(pid));
        sdk.send(&hello);
        sdk.recv();
        sdk
    };
    let gone = |n: usize| {
        let from = Instant::now();
        while host.connected().len() != n {
            assert!(from.elapsed() < Duration::from_secs(10), "{} connected", host.connected().len());
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let mut sdk = start(1);
    assert_eq!(host.route("com.example.app"), None, "connected, and silent");
    sdk.send(&batch("b-0001"));
    sdk.recv();
    let route = host.route("com.example.app").expect("a route");
    assert_eq!((route.destination.as_str(), route.arguments["id"].as_str()), ("home", "7"));
    assert_eq!(host.route("com.other"), None);
    drop(sdk);
    gone(0);
    assert_eq!(host.route("com.example.app"), None, "the app is gone");
    // The same process again, then a new one.
    let sdk = start(1);
    assert!(host.route("com.example.app").is_some());
    drop(sdk);
    gone(0);
    let mut sdk = start(2);
    assert_eq!(host.route("com.example.app"), None);
    // Events in time order, whatever order the batches come in.
    let mut go = |id: &str, destination: &str, later: i64| {
        let mut b = batch(id);
        b["events"][0]["destination"] = json!(destination);
        b["events"][0]["timestamp"] = json!(b["events"][0]["timestamp"].as_i64().unwrap() + later);
        sdk.send(&b);
        sdk.recv();
        host.route("com.example.app").map(|r| r.destination)
    };
    assert_eq!(go("b-0002", "left on disk", -5), None, "the last process's");
    assert_eq!(go("b-0003", "cart", 50).as_deref(), Some("cart"));
    assert_eq!(go("b-0004", "earlier", 20).as_deref(), Some("cart"));
}

#[test]
fn a_request_to_a_silent_app_times_out() {
    let dir = Scratch::short("sdk-host-timeout");
    std::fs::create_dir_all(&dir).unwrap();
    let host = SdkHost::new("emulator-5554");
    let token = host.arm("com.example.app").unwrap();
    let listener = host.listen_unix(&dir.path().join("sdk.sock")).unwrap();
    let mut sdk = Sdk::connect(listener.path());
    sdk.hello(&token);
    sdk.recv();
    let answer = host.request("com.example.app", None, "screen_identity", json!({}), 100).unwrap();
    assert_eq!(sdk.recv()["t"], "req");
    let outcome = answer.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(outcome.unwrap_err().code, "timeout");
}

#[test]
fn a_bad_token_is_refused_and_closed_and_leaves_no_connection() {
    let dir = Scratch::short("sdk-host-refuse");
    std::fs::create_dir_all(&dir).unwrap();
    let host = SdkHost::new("emulator-5554");
    host.arm("com.example.app").unwrap();
    let listener = host.listen_unix(&dir.path().join("sdk.sock")).unwrap();
    let mut sdk = Sdk::connect(listener.path());
    sdk.hello(&"f".repeat(64));
    assert_eq!(sdk.recv(), golden("msg-refused.jsonl"));
    let mut rest = String::new();
    assert_eq!(sdk.reader.read_line(&mut rest).unwrap(), 0, "closed after refused");
    assert!(host.connected().is_empty());
}

#[test]
fn a_connection_that_closes_is_forgotten_and_its_events_stay() {
    let dir = Scratch::short("sdk-host-close");
    std::fs::create_dir_all(&dir).unwrap();
    let host = SdkHost::new("emulator-5554");
    let token = host.arm("com.example.app").unwrap();
    let listener = host.listen_unix(&dir.path().join("sdk.sock")).unwrap();
    let mut sdk = Sdk::connect(listener.path());
    sdk.hello(&token);
    sdk.recv();
    sdk.send(&batch("b-0001"));
    sdk.recv();
    drop(sdk);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !host.connected().is_empty() {
        assert!(Instant::now() < deadline, "the connection was never forgotten");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(host.events("com.example.app", 0, 100).unwrap().events.len(), 3);
}
