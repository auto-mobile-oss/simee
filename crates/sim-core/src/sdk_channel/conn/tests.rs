#![allow(clippy::unwrap_used)]

use serde_json::json;

use super::*;

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn golden(name: &str) -> String {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/sdk").join(name);
    std::fs::read_to_string(path).unwrap().trim_end().to_owned()
}

fn conn() -> Conn {
    Conn::new(secs(0), "emulator-5554", vec![Armed { bundle_id: "com.example.app".into(), token: TOKEN.into() }])
}

fn hello_line(token: &str, bundle: &str, v: &[u32]) -> String {
    let mut hello: Value = serde_json::from_str(&golden("msg-hello.jsonl")).unwrap();
    hello["token"] = json!(token);
    hello["bundle_id"] = json!(bundle);
    hello["v"] = json!(v);
    hello.to_string()
}

fn ready() -> Conn {
    let mut c = conn();
    let out = c.on_line(secs(0), golden("msg-hello.jsonl").as_bytes());
    assert!(matches!(out[1], Action::Send(Known::Welcome(_))), "{out:?}");
    c
}

fn batch(id: &str, urgent: bool) -> Vec<u8> {
    json!({"t":"batch","id":id,"urgent":urgent,"events":[{"type":"hang","id":id}]}).to_string().into_bytes()
}

fn stores(out: &[Action]) -> Vec<&str> {
    out.iter()
        .filter_map(|a| match a {
            Action::Store { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn the_golden_hello_is_welcomed_with_the_wire_defaults() {
    let mut c = conn();
    let out = c.on_line(secs(1), golden("msg-hello.jsonl").as_bytes());
    assert_eq!(out[1], Action::Send(Known::Welcome(Welcome { v: 1, device: "emulator-5554".into(), window: 4, max_requests: 8 })));
    let Action::Welcomed(hello) = &out[0] else { panic!("{out:?}") };
    assert_eq!((hello.bundle_id.as_str(), hello.pid, hello.pending), ("com.example.app", 4242, 2));
    assert!(c.is_ready());
}

#[test]
fn a_bad_token_is_refused() {
    let mut c = conn();
    let out = c.on_line(secs(0), hello_line(&TOKEN.replace('0', "f"), "com.example.app", &[1]).as_bytes());
    assert_eq!(out, [Action::Send(Known::Refused { reason: "bad_token".into() }), Action::Close(Close::Refused)]);
    assert!(!c.is_ready());
    assert_eq!(golden("msg-refused.jsonl"), Message::Known(Known::Refused { reason: "bad_token".into() }).encode());
}

#[test]
fn an_unknown_bundle_and_an_unsupported_version_are_refused() {
    let out = conn().on_line(secs(0), hello_line(TOKEN, "com.other", &[1]).as_bytes());
    assert_eq!(out[0], Action::Send(Known::Refused { reason: "unknown_bundle".into() }));
    let out = conn().on_line(secs(0), hello_line(TOKEN, "com.example.app", &[2, 3]).as_bytes());
    assert_eq!(out[0], Action::Send(Known::Refused { reason: "version".into() }));
}

#[test]
fn a_hello_later_than_two_seconds_closes() {
    let mut c = conn();
    assert!(c.on_tick(Duration::from_millis(1999)).is_empty());
    let out = c.on_tick(secs(2));
    assert_eq!(out, [Action::Send(Known::Bye { reason: "hello_timeout".into() }), Action::Close(Close::HelloTimeout)]);
    assert!(c.on_tick(secs(3)).is_empty());
}

#[test]
fn anything_but_hello_first_closes() {
    let out = conn().on_line(secs(0), &batch("b", false));
    assert_eq!(out.last(), Some(&Action::Close(Close::Malformed)));
    assert_eq!(conn().on_line(secs(0), b"not json").last(), Some(&Action::Close(Close::Malformed)));
}

#[test]
fn a_fifth_unacked_batch_waits_for_a_slot() {
    let mut c = ready();
    for id in ["b1", "b2", "b3", "b4"] {
        assert_eq!(stores(&c.on_line(secs(0), &batch(id, false))), [id]);
    }
    assert!(c.on_line(secs(0), &batch("b5", false)).is_empty());
    let out = c.stored("b1", AckResult::Accepted);
    assert_eq!(out[0], Action::Send(Known::Ack { id: "b1".into(), result: AckResult::Accepted }));
    assert_eq!(stores(&out), ["b5"]);
}

#[test]
fn an_urgent_batch_goes_first() {
    let mut c = ready();
    for id in ["b1", "b2", "b3", "b4"] {
        c.on_line(secs(0), &batch(id, false));
    }
    assert!(c.on_line(secs(0), &batch("late", false)).is_empty());
    assert!(c.on_line(secs(0), &batch("crash", true)).is_empty());
    assert!(c.on_line(secs(0), &batch("anr", true)).is_empty());
    let mut order = Vec::new();
    for id in ["b1", "b2", "b3"] {
        order.extend(stores(&c.stored(id, AckResult::Accepted)).into_iter().map(str::to_owned));
    }
    assert_eq!(order, ["crash", "anr", "late"]);
}

#[test]
fn a_duplicate_batch_id_is_accepted_again_without_a_second_store() {
    let mut c = ready();
    assert_eq!(stores(&c.on_line(secs(0), &batch("b1", false))), ["b1"]);
    // Still being stored: no second store, and the ack comes with the first.
    assert!(c.on_line(secs(0), &batch("b1", false)).is_empty());
    c.stored("b1", AckResult::Accepted);
    let out = c.on_line(secs(0), &batch("b1", false));
    assert_eq!(out, [Action::Send(Known::Ack { id: "b1".into(), result: AckResult::Accepted })]);
}

#[test]
fn a_refused_batch_is_not_remembered_so_its_retry_is_stored() {
    let mut c = ready();
    c.on_line(secs(0), &batch("b1", false));
    let out = c.stored("b1", AckResult::QueueFull);
    assert_eq!(out, [Action::Send(Known::Ack { id: "b1".into(), result: AckResult::QueueFull })]);
    assert_eq!(stores(&c.on_line(secs(0), &batch("b1", false))), ["b1"]);
    assert!(c.stored("unknown", AckResult::Accepted).is_empty());
}

#[test]
fn three_missed_pongs_close() {
    let mut c = ready();
    assert!(c.on_tick(secs(14)).is_empty());
    for (n, t) in [(1, 15), (2, 30), (3, 45)] {
        assert_eq!(c.on_tick(secs(t)), [Action::Send(Known::Ping { n })]);
    }
    assert!(c.on_tick(secs(59)).is_empty());
    let out = c.on_tick(secs(60));
    assert_eq!(out, [Action::Send(Known::Bye { reason: "ping_timeout".into() }), Action::Close(Close::PingTimeout)]);
}

#[test]
fn a_pong_keeps_the_connection_and_traffic_defers_the_ping() {
    let mut c = ready();
    c.on_tick(secs(15));
    c.on_tick(secs(30));
    c.on_line(secs(31), golden("msg-pong.jsonl").as_bytes());
    assert!(c.on_tick(secs(45)).is_empty(), "idle is counted from the last line");
    assert_eq!(c.on_tick(secs(46)), [Action::Send(Known::Ping { n: 3 })]);
    for t in [61, 76] {
        c.on_tick(secs(t));
    }
    assert!(c.is_ready());
}

#[test]
fn a_ping_gets_its_pong() {
    let mut c = ready();
    assert_eq!(c.on_line(secs(1), golden("msg-ping.jsonl").as_bytes()), [Action::Send(Known::Pong { n: 7 })]);
}

fn trigger() -> (RequestKind, Value) {
    (RequestKind::Trigger, json!({"trigger": "biometric.success"}))
}

#[test]
fn a_request_goes_out_and_its_res_comes_back() {
    let mut c = ready();
    let (kind, payload) = trigger();
    let out = c.request(secs(1), 1, &kind, payload, 0).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(
        Message::Known(match &out[0] {
            Action::Send(k) => k.clone(),
            other => panic!("{other:?}"),
        })
        .encode(),
        golden("msg-req.jsonl")
    );
    let out = c.on_line(secs(2), golden("msg-res.jsonl").as_bytes());
    let Action::Response { id: 1, outcome: Err(e) } = &out[0] else { panic!("{out:?}") };
    assert_eq!(e.code, "not_registered");
    assert_eq!(c.in_flight(), 0);
    let ok = c.request(secs(2), 2, &kind_of(), json!({}), 1000).unwrap();
    assert!(matches!(ok[0], Action::Send(_)));
    let out = c.on_line(secs(2), br#"{"t":"res","id":2,"ok":true,"body":{"x":1}}"#);
    assert_eq!(out, [Action::Response { id: 2, outcome: Ok(Some(json!({"x": 1}))) }]);
}

fn kind_of() -> RequestKind {
    RequestKind::ScreenIdentity
}

#[test]
fn a_ninth_request_is_busy() {
    let mut c = ready();
    for id in 1..=8 {
        let out = c.request(secs(0), id, &kind_of(), json!({}), 0).unwrap();
        assert!(matches!(out[0], Action::Send(Known::Req { .. })));
    }
    let out = c.request(secs(0), 9, &kind_of(), json!({}), 0).unwrap();
    let Action::Response { id: 9, outcome: Err(e) } = &out[0] else { panic!("{out:?}") };
    assert_eq!(e.code, "busy");
    assert_eq!(c.in_flight(), 8);
}

#[test]
fn a_late_res_is_dropped() {
    let mut c = ready();
    c.request(secs(0), 1, &kind_of(), json!({}), 1000).unwrap();
    assert!(c.on_tick(Duration::from_millis(999)).is_empty());
    let out = c.on_tick(secs(1));
    let Action::Response { id: 1, outcome: Err(e) } = &out[0] else { panic!("{out:?}") };
    assert_eq!(e.code, "timeout");
    assert!(c.on_line(secs(1), br#"{"t":"res","id":1,"ok":true}"#).is_empty());
    assert!(c.on_line(secs(1), br#"{"t":"res","id":77,"ok":true}"#).is_empty());
}

#[test]
fn a_bad_request_is_refused_before_it_is_sent_and_the_deadline_is_capped() {
    let mut c = ready();
    assert!(c.request(secs(0), 1, &RequestKind::Trigger, json!({}), 0).is_err());
    let out = c.request(secs(0), 2, &kind_of(), json!({}), 999_999).unwrap();
    assert!(matches!(&out[0], Action::Send(Known::Req { deadline_ms: 30_000, .. })));
    let mut idle = conn();
    let out = idle.request(secs(0), 1, &kind_of(), json!({}), 0).unwrap();
    assert!(matches!(&out[0], Action::Response { outcome: Err(e), .. } if e.code == "failed"));
}

#[test]
fn closing_fails_the_requests_in_flight() {
    let mut c = ready();
    c.request(secs(0), 1, &kind_of(), json!({}), 0).unwrap();
    let out = c.on_line(secs(1), golden("msg-bye.jsonl").as_bytes());
    assert!(matches!(out[0], Action::Response { id: 1, outcome: Err(_) }));
    assert_eq!(out.last(), Some(&Action::Close(Close::Bye)));
}

#[test]
fn a_too_long_line_says_bye_and_closes() {
    let mut c = ready();
    let out = c.on_line(secs(0), &vec![b' '; super::super::MAX_LINE + 1]);
    assert_eq!(out, [Action::Send(Known::Bye { reason: "line_too_long".into() }), Action::Close(Close::LineTooLong)]);
}

#[test]
fn unknown_and_malformed_lines_after_hello_are_ignored_and_capabilities_pass_through() {
    let mut c = ready();
    assert!(c.on_line(secs(0), golden("msg-unknown.jsonl").as_bytes()).is_empty());
    assert!(c.on_line(secs(0), b"{").is_empty());
    let out = c.on_line(secs(0), golden("msg-capabilities.jsonl").as_bytes());
    assert!(matches!(out[0], Action::Capabilities(_)));
    assert!(c.is_ready());
}
