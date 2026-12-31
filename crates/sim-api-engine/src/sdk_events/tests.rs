//! `sdk_events` against a fake SDK over a real Unix socket in a temporary directory, on an explicit clock.

#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sim_core::net::UnixStream;
use sim_core::scratch::Scratch;

use super::*;

const GOLDEN: &str = env!("CARGO_MANIFEST_DIR");

fn golden(name: &str) -> Value {
    let path = Path::new(GOLDEN).join("../sim-core/testdata/sdk").join(name);
    serde_json::from_str(std::fs::read_to_string(path).unwrap().trim_end()).unwrap()
}

struct Sdk {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Sdk {
    /// Connect to `socket` as `bundle`'s app and complete the handshake.
    fn connect(socket: &Path, bundle: &str, token: &str) -> Sdk {
        let writer = UnixStream::connect(socket).unwrap();
        let reader = writer.try_clone().unwrap();
        reader.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut sdk = Sdk { reader: BufReader::new(reader), writer };
        let mut hello = golden("msg-hello.jsonl");
        hello["token"] = json!(token);
        hello["bundle_id"] = json!(bundle);
        hello["process"] = json!(bundle);
        sdk.send(&hello);
        assert_eq!(sdk.recv()["t"], "welcome");
        sdk
    }

    fn send(&mut self, line: &Value) {
        writeln!(self.writer, "{line}").unwrap();
    }

    fn recv(&mut self) -> Value {
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("`{line}`: {e}"))
    }

    /// Send the golden batch (a navigation, a crash and a hang) and wait for its ack.
    fn batch(&mut self, id: &str) {
        let mut b = golden("msg-batch.jsonl");
        b["id"] = json!(id);
        self.send(&b);
        assert_eq!(self.recv()["result"], "accepted");
    }
}

/// A clock that moves only when read: `step` each time.
struct Fake {
    now_ms: AtomicU64,
    step: Duration,
    reads: AtomicU32,
    pauses: AtomicU32,
}

impl Fake {
    fn new(step: Duration) -> Self {
        Self { now_ms: AtomicU64::new(0), step, reads: AtomicU32::new(0), pauses: AtomicU32::new(0) }
    }
}

impl Clock for Fake {
    fn now(&self) -> Duration {
        assert!(self.reads.fetch_add(1, Ordering::SeqCst) < 2000, "the wait never ended");
        Duration::from_millis(self.now_ms.fetch_add(self.step.as_millis() as u64, Ordering::SeqCst))
    }

    fn pause(&self, _: Duration) {
        self.pauses.fetch_add(1, Ordering::SeqCst);
    }
}

/// A host for a device of its own, listening in `dir`, with `bundles` armed (their tokens).
struct Rig {
    device: String,
    _listener: crate::sdk_host::Listener,
    socket: std::path::PathBuf,
    tokens: Vec<(String, String)>,
    _dir: Scratch,
}

fn rig(name: &str, bundles: &[&str], limits: Option<usize>) -> Rig {
    let dir = Scratch::short(name);
    std::fs::create_dir_all(&dir).unwrap();
    let device = format!("fake-{name}");
    let host = match limits {
        Some(events) => SdkHost::with_limits(&device, events, 1 << 20),
        None => SdkHost::new(&device),
    };
    let tokens = bundles.iter().map(|b| (b.to_string(), host.arm(b).unwrap())).collect();
    host.install(&device);
    let socket = dir.path().join("sdk.sock");
    let listener = host.listen_unix(&socket).unwrap();
    Rig { device, _listener: listener, socket, tokens, _dir: dir }
}

impl Rig {
    fn sdk(&self, bundle: &str) -> Sdk {
        let token = &self.tokens.iter().find(|(b, _)| b == bundle).unwrap().1;
        Sdk::connect(&self.socket, bundle, token)
    }

    fn read(&self, p: Value) -> Result<Value, String> {
        call_on(Platform::Android, &self.device, &p, &Fake::new(Duration::from_secs(1)))
    }
}

fn kinds(answer: &Value) -> Vec<&str> {
    answer["events"].as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap()).collect()
}

#[test]
fn a_fake_sdk_sends_three_batches_and_a_cursor_reads_only_what_follows() {
    let rig = rig("ev-cursor", &["com.example.app"], None);
    let mut sdk = rig.sdk("com.example.app");
    for id in ["b-1", "b-2", "b-3"] {
        sdk.batch(id);
    }
    let all = rig.read(json!({})).unwrap();
    assert_eq!(kinds(&all), ["navigation", "crash", "hang"].repeat(3));
    assert_eq!((all["dropped"].as_u64(), all["connected"].as_bool(), all["backend_used"].as_str()), (Some(0), Some(true), Some("native")));
    assert_eq!(all["events"][0]["bundle_id"], "com.example.app");
    assert_eq!(all["events"][0]["event"], golden("event-navigation.json"));

    let cursor = all["cursor"].as_str().unwrap();
    assert!(rig.read(json!({"cursor": cursor})).unwrap()["events"].as_array().unwrap().is_empty());
    sdk.batch("b-4");
    let later = rig.read(json!({"cursor": cursor})).unwrap();
    assert_eq!(kinds(&later), ["navigation", "crash", "hang"]);
    assert_eq!(later["events"][0]["seq"], 9);
    assert!(rig.read(json!({"cursor": later["cursor"]})).unwrap()["events"].as_array().unwrap().is_empty());
}

#[test]
fn kinds_filter_and_a_bad_kind_is_refused() {
    let rig = rig("ev-kinds", &["com.example.app"], None);
    let mut sdk = rig.sdk("com.example.app");
    sdk.batch("b-1");
    let crashes = rig.read(json!({"kinds": ["crash"]})).unwrap();
    assert_eq!(kinds(&crashes), ["crash"]);
    let two = rig.read(json!({"kinds": ["hang", "navigation"]})).unwrap();
    assert_eq!(kinds(&two), ["navigation", "hang"]);
    assert!(rig.read(json!({"kinds": ["custom"]})).unwrap()["events"].as_array().unwrap().is_empty());
    let err = rig.read(json!({"kinds": ["network"]})).unwrap_err();
    assert!(err.contains("isn't an event kind") && err.contains("crash"), "{err}");
}

#[test]
fn an_overflowed_ring_reports_dropped() {
    let rig = rig("ev-drop", &["com.example.app"], Some(4));
    let mut sdk = rig.sdk("com.example.app");
    for id in ["b-1", "b-2", "b-3"] {
        sdk.batch(id);
    }
    let read = rig.read(json!({})).unwrap();
    assert_eq!(read["dropped"], 5, "nine events through a ring of four: the last batch and one before it stay");
    assert_eq!(kinds(&read), ["hang", "navigation", "crash", "hang"]);
    assert_eq!(rig.read(json!({"cursor": read["cursor"]})).unwrap()["dropped"], 0);
}

#[test]
fn every_bundle_merges_in_arrival_order_and_bundle_id_picks_one() {
    let rig = rig("ev-merge", &["com.a", "com.b"], None);
    let (mut a, mut b) = (rig.sdk("com.a"), rig.sdk("com.b"));
    a.batch("a-1");
    b.batch("b-1");
    a.batch("a-2");
    let all = rig.read(json!({})).unwrap();
    let from: Vec<&str> = all["events"].as_array().unwrap().iter().map(|e| e["bundle_id"].as_str().unwrap()).collect();
    assert_eq!(from, ["com.a", "com.a", "com.a", "com.b", "com.b", "com.b", "com.a", "com.a", "com.a"]);
    let only = rig.read(json!({"bundle_id": "com.b"})).unwrap();
    assert_eq!(only["events"].as_array().unwrap().len(), 3);
    assert!(rig.read(json!({"bundle_id": "com.none"})).unwrap()["events"].as_array().unwrap().is_empty());
    // A cursor of every bundle also serves one.
    b.batch("b-2");
    let next = rig.read(json!({"cursor": all["cursor"], "bundle_id": "com.b"})).unwrap();
    assert_eq!(next["events"].as_array().unwrap().len(), 3);
}

#[test]
fn a_wait_returns_when_a_batch_arrives_on_a_clock_that_never_moves() {
    let rig = rig("ev-wake", &["com.example.app"], None);
    let mut sdk = rig.sdk("com.example.app");
    let start = rig.read(json!({})).unwrap();
    let cursor = start["cursor"].as_str().unwrap().to_owned();
    // Frozen: the wait can end only because the batch woke it (the clock panics after 2000 reads).
    let frozen = Fake::new(Duration::ZERO);
    let answer = std::thread::scope(|scope| {
        let waiter = scope.spawn(|| call_on(Platform::Android, &rig.device, &json!({"cursor": cursor, "wait_ms": 60_000}), &frozen));
        sdk.batch("b-1");
        waiter.join().unwrap().unwrap()
    });
    assert_eq!(kinds(&answer), ["navigation", "crash", "hang"]);
    assert_eq!(frozen.pauses.load(Ordering::SeqCst), 0, "a device with a host waits on it, not on the clock");
}

#[test]
fn a_wait_with_no_event_ends_at_wait_ms_on_the_clock() {
    let rig = rig("ev-quiet", &["com.example.app"], None);
    let clock = Fake::new(Duration::from_secs(1));
    let answer = call_on(Platform::Android, &rig.device, &json!({"wait_ms": 5_000}), &clock).unwrap();
    assert!(answer["events"].as_array().unwrap().is_empty());
    assert_eq!(answer["connected"], false, "armed, but no app has connected");
    assert!(clock.reads.load(Ordering::SeqCst) >= 5);
}

#[test]
fn a_device_with_no_channel_waits_out_wait_ms_and_is_not_connected() {
    let clock = Fake::new(Duration::from_secs(1));
    let answer = call_on(Platform::Ios, "no-such-device-ev", &json!({"wait_ms": 3_000, "cursor": "abc~x=1"}), &clock).unwrap();
    assert_eq!(answer["events"], json!([]));
    assert_eq!((answer["connected"].as_bool(), answer["cursor"].as_str()), (Some(false), Some("abc~x=1")));
    assert!(clock.pauses.load(Ordering::SeqCst) >= 2, "the wait is the clock's");
    let none = call_on(Platform::Ios, "no-such-device-ev", &json!({}), &clock).unwrap();
    assert_eq!(none["cursor"], Value::Null);
}

#[test]
fn a_cursor_of_an_older_log_is_refused_and_a_bad_one_too() {
    let first = rig("ev-gen-1", &["com.example.app"], None);
    let cursor = first.read(json!({})).unwrap()["cursor"].as_str().unwrap().to_owned();
    let second = rig("ev-gen-2", &["com.example.app"], None);
    let err = second.read(json!({"cursor": cursor})).unwrap_err();
    assert!(err.contains("older log") && err.contains("without `cursor`"), "{err}");
    assert!(first.read(json!({"cursor": "~~"})).unwrap_err().contains("isn't a cursor"));
    assert!(first.read(json!({"wait_ms": "soon"})).unwrap_err().contains("wait_ms"));
}

#[test]
fn backend_stock_is_unsupported_and_says_what_is_missing() {
    for platform in [Platform::Android, Platform::Ios] {
        let err = call_on(platform, "any", &json!({"backend": "stock"}), &Fake::new(Duration::ZERO)).unwrap_err();
        assert!(err.starts_with("unsupported:") && err.contains("SDK's own channel"), "{err}");
    }
    let native = call_on(Platform::Android, "none-ev", &json!({"backend": "native"}), &Fake::new(Duration::ZERO)).unwrap();
    assert_eq!(native["backend_used"], "native");
}

#[test]
fn the_dispatcher_serves_the_method_with_its_row() {
    let row = crate::METHODS.iter().find(|(m, ..)| *m == "sdk_events").expect("a METHODS row");
    assert!(row.1.contains("bundle_id?") && row.1.contains("wait_ms?") && row.1.contains("kinds?"));
    assert_eq!(crate::methods::platforms("sdk_events"), [Platform::Android, Platform::Ios]);
}
