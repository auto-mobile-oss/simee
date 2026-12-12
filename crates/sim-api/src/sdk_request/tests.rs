//! `sdk_request` and `sdk_capabilities` against a fake SDK over a real Unix socket, answering from
//! the golden lines `sim-core` pins (`crates/sim-core/testdata/sdk/`).

#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use sim_core::net::UnixStream;
use sim_core::scratch::Scratch;

use super::*;
use crate::sdk_host::Listener;

const APP: &str = "com.example.app";
const DEVICE: &str = "emulator-5554";

fn golden(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-core/testdata/sdk").join(name);
    serde_json::from_str(std::fs::read_to_string(path).unwrap().trim_end()).unwrap()
}

struct Sdk {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Sdk {
    fn connect(listener: &Listener) -> Sdk {
        let writer = UnixStream::connect(listener.path()).unwrap();
        let reader = writer.try_clone().unwrap();
        reader.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        Sdk { reader: BufReader::new(reader), writer }
    }

    /// Says `hello` as the golden does, with `capabilities` in place of its own, and reads `welcome`.
    fn hello(&mut self, token: &str, capabilities: Option<Value>) {
        let mut hello = golden("msg-hello.jsonl");
        hello["token"] = json!(token);
        if let Some(c) = capabilities {
            hello["capabilities"] = c;
        }
        self.send(&hello);
        assert_eq!(self.recv()["t"], "welcome");
    }

    fn send(&mut self, line: &Value) {
        writeln!(self.writer, "{line}").unwrap();
    }

    fn recv(&mut self) -> Value {
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("`{line}`: {e}"))
    }

    /// What arrives within a moment: a silent wire reads as `None`.
    fn quiet(&mut self) -> Option<Value> {
        self.reader.get_ref().set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        let mut line = String::new();
        let n = self.reader.read_line(&mut line).unwrap_or(0);
        self.reader.get_ref().set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        (n > 0).then(|| serde_json::from_str(&line).unwrap())
    }
}

/// A host with a listener and a fake SDK that has said `hello` and read its `welcome`.
struct Rig {
    host: SdkHost,
    sdk: Sdk,
    listener: Listener,
    token: String,
    _dir: Scratch,
}

fn rig(capabilities: Option<Value>) -> Rig {
    let dir = Scratch::short("sdk-request");
    std::fs::create_dir_all(&dir).unwrap();
    let host = SdkHost::new(DEVICE);
    let token = host.arm(APP).unwrap();
    let listener = host.listen_unix(&dir.path().join("sdk.sock")).unwrap();
    let mut sdk = Sdk::connect(&listener);
    sdk.hello(&token, capabilities);
    Rig { host, sdk, listener, token, _dir: dir }
}

fn with(args: Value) -> Value {
    let mut p = json!({"bundle_id": APP});
    p.as_object_mut().unwrap().extend(args.as_object().unwrap().clone());
    p
}

fn ask(host: &SdkHost, args: Value) -> Result<Value, String> {
    serve(host, Platform::Android, DEVICE, "sdk_request", &with(args))
}

/// `ask` on a thread of its own, for a request that waits on the fake.
fn ask_later(host: &SdkHost, args: Value) -> std::thread::JoinHandle<Result<Value, String>> {
    let host = host.clone();
    std::thread::spawn(move || ask(&host, args))
}

fn capabilities(host: &SdkHost) -> Result<Value, String> {
    serve(host, Platform::Android, DEVICE, "sdk_capabilities", &json!({"bundle_id": APP}))
}

#[test]
fn sdk_request_capabilities_are_the_goldens_from_hello() {
    let rig = rig(None);
    let got = capabilities(&rig.host).unwrap();
    assert_eq!(got["capabilities"], golden("msg-hello.jsonl")["capabilities"]);
    assert_eq!(got["declared"], json!(["observation"]));
    assert_eq!((got["process"].as_str(), got["backend_used"].as_str()), (Some(APP), Some("native")));
    let none = serve(&rig.host, Platform::Android, DEVICE, "sdk_capabilities", &json!({"bundle_id": "com.other"})).unwrap_err();
    assert!(none.starts_with("not_connected:"), "{none}");
}

#[test]
fn sdk_request_screen_identity_round_trips() {
    let mut rig = rig(None);
    let asker = ask_later(&rig.host, json!({"kind": "screen_identity"}));
    let req = rig.sdk.recv();
    assert_eq!(
        (req["t"].as_str(), req["kind"].as_str(), req["deadline_ms"].as_u64()),
        (Some("req"), Some("screen_identity"), Some(10_000))
    );
    assert_eq!(req["payload"], json!({}));
    let mut res = golden("msg-res-ok.jsonl");
    res["id"] = req["id"].clone();
    rig.sdk.send(&res);
    let got = asker.join().unwrap().unwrap();
    assert_eq!(got["body"], json!({"screen": "home"}));
    assert_eq!(
        (got["kind"].as_str(), got["device"].as_str(), got["backend_used"].as_str()),
        (Some("screen_identity"), Some(DEVICE), Some("native"))
    );
}

#[test]
fn sdk_request_refuses_a_kind_the_app_does_not_declare_with_nothing_on_the_wire() {
    let mut rig = rig(None);
    let e = ask(&rig.host, json!({"kind": "trigger", "payload": {"trigger": "biometric.success"}})).unwrap_err();
    assert!(e.starts_with("capability_missing:") && e.contains("it declares: observation"), "{e}");
    assert_eq!(rig.sdk.quiet(), None, "no req was sent");
    // A kind it declares is sent.
    let asker = ask_later(&rig.host, json!({"kind": "observation.snapshot"}));
    let req = rig.sdk.recv();
    assert_eq!(req["kind"], "observation.snapshot");
    rig.sdk.send(&json!({"t": "res", "id": req["id"], "ok": true, "body": {"nodes": []}}));
    assert_eq!(asker.join().unwrap().unwrap()["body"], json!({"nodes": []}));
}

#[test]
fn sdk_request_refuses_a_payload_missing_a_field_with_nothing_on_the_wire() {
    let mut rig = rig(Some(json!({"capabilities": [{"id": "trigger", "version": 1}]})));
    let e = ask(&rig.host, json!({"kind": "trigger", "payload": {}})).unwrap_err();
    assert!(e.starts_with("invalid_payload:") && e.contains("`trigger`"), "{e}");
    for args in [
        json!({"kind": "trigger", "payload": "x"}),
        json!({"kind": "storage.read"}),
        json!({"kind": "screen_identity", "timeout_ms": "soon"}),
        json!({"kind": "screen_identity", "timeout_ms": 0}),
    ] {
        let e = ask(&rig.host, args.clone()).unwrap_err();
        assert!(e.starts_with("invalid_payload:"), "{args}: {e}");
    }
    assert_eq!(rig.sdk.quiet(), None, "no req was sent");
}

#[test]
fn sdk_request_with_a_fake_that_never_answers_times_out_on_an_explicit_clock() {
    let clock = Arc::new(AtomicU64::new(0));
    let dir = Scratch::short("sdk-request-clock");
    std::fs::create_dir_all(&dir).unwrap();
    let host = SdkHost::with_manual_clock(DEVICE, clock.clone());
    let token = host.arm(APP).unwrap();
    let listener = host.listen_unix(&dir.path().join("sdk.sock")).unwrap();
    let mut sdk = Sdk::connect(&listener);
    sdk.hello(&token, None);
    let asker = ask_later(&host, json!({"kind": "screen_identity", "timeout_ms": 1000}));
    let req = sdk.recv();
    assert_eq!(req["deadline_ms"], 1000);
    // Just short of the deadline: still waiting. Past it: the connection's own `timeout`, with
    // the real time spent far under the 5 s fallback.
    clock.store(999, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(200));
    assert!(!asker.is_finished(), "answered before the deadline");
    let started = std::time::Instant::now();
    clock.store(1000, Ordering::SeqCst);
    let e = asker.join().unwrap().unwrap_err();
    assert_eq!(e, "timeout: the app didn't answer in time");
    assert!(started.elapsed() < Duration::from_secs(4), "the fallback answered, not the connection");
    // A late `res` is dropped: it answers nothing and the connection stays up.
    let mut late = golden("msg-res-ok.jsonl");
    late["id"] = req["id"].clone();
    sdk.send(&late);
    assert!(capabilities(&host).is_ok());
}

#[test]
fn sdk_request_a_ninth_concurrent_request_is_busy() {
    let mut rig = rig(None);
    let askers: Vec<_> = (0..8).map(|_| ask_later(&rig.host, json!({"kind": "screen_identity", "timeout_ms": 20_000}))).collect();
    let ids: Vec<Value> = (0..8).map(|_| rig.sdk.recv()["id"].clone()).collect();
    let e = ask(&rig.host, json!({"kind": "screen_identity"})).unwrap_err();
    assert!(e.starts_with("busy:"), "{e}");
    assert_eq!(rig.sdk.quiet(), None, "the ninth was not sent");
    for id in ids {
        rig.sdk.send(&json!({"t": "res", "id": id, "ok": true, "body": {}}));
    }
    for asker in askers {
        asker.join().unwrap().unwrap();
    }
}

#[test]
fn sdk_request_an_apps_error_comes_back_with_its_code() {
    let mut rig = rig(Some(json!({"capabilities": [{"id": "trigger", "version": 1}]})));
    let asker = ask_later(&rig.host, json!({"kind": "trigger", "payload": {"trigger": "biometric.success"}}));
    let req = rig.sdk.recv();
    assert_eq!(req["payload"], json!({"trigger": "biometric.success"}));
    let mut res = golden("msg-res.jsonl");
    res["id"] = req["id"].clone();
    rig.sdk.send(&res);
    assert_eq!(asker.join().unwrap().unwrap_err(), "not_registered: no trigger module");
}

#[test]
fn sdk_request_goes_to_the_newest_connection_of_the_app() {
    let mut old = rig(None);
    // The app restarts: a second connection says hello to the same host.
    let mut new = Sdk::connect(&old.listener);
    new.hello(&old.token, Some(json!({"capabilities": [{"id": "webview", "version": 1}]})));
    assert_eq!(capabilities(&old.host).unwrap()["declared"], json!(["webview"]));
    let asker = ask_later(&old.host, json!({"kind": "screen_identity"}));
    let req = new.recv();
    assert_eq!(req["kind"], "screen_identity");
    assert_eq!(old.sdk.quiet(), None, "the old connection was not asked");
    new.send(&json!({"t": "res", "id": req["id"], "ok": true, "body": {"screen": "new"}}));
    assert_eq!(asker.join().unwrap().unwrap()["body"], json!({"screen": "new"}));
}

#[test]
fn sdk_request_on_the_stock_backend_is_unsupported_on_both_methods_and_platforms() {
    let rig = rig(None);
    for platform in [Platform::Android, Platform::Ios] {
        for method in METHODS {
            let args = with(json!({"kind": "screen_identity", "backend": "stock"}));
            let e = serve(&rig.host, platform, DEVICE, method, &args).unwrap_err();
            assert!(e.starts_with("unsupported:"), "{method}: {e}");
        }
    }
    // `native` is the one path: it checks like `auto`.
    let e = ask(&rig.host, json!({"kind": "trigger", "payload": {"trigger": "x"}, "backend": "native"})).unwrap_err();
    assert!(e.starts_with("capability_missing:"), "{e}");
}

#[test]
fn sdk_request_hosts_are_one_per_device_in_a_process() {
    let a = SdkHost::of_device("sdk-request-registry-a");
    a.arm(APP).unwrap();
    assert_eq!(SdkHost::of_device("sdk-request-registry-a").cursor(APP), Some(0));
    assert_eq!(SdkHost::of_device("sdk-request-registry-b").cursor(APP), None);
}
