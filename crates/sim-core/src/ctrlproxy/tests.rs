#![allow(clippy::unwrap_used)]
use serde_json::{Value, json};

use super::*;

fn fixture(name: &str) -> Value {
    let text = std::fs::read_to_string(format!("{}/testdata/ctrlproxy/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// The literals the Kotlin tests decode or expect: (test file, payload, whether the decoder takes it).
fn kotlin_payloads() -> Vec<(String, Value, bool)> {
    let v = fixture("payloads.json");
    v.as_array()
        .unwrap()
        .iter()
        .map(|p| (p["test"].as_str().unwrap().to_owned(), p["json"].clone(), p["accepted"].as_bool().unwrap()))
        .collect()
}

fn names(v: &Value) -> Vec<String> {
    let mut n: Vec<String> = v.as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_owned()).collect();
    n.sort();
    n
}

fn spec_names(specs: &[MessageSpec]) -> Vec<String> {
    let mut n: Vec<String> = specs.iter().map(|s| s.name.to_owned()).collect();
    n.sort();
    n
}

#[test]
fn type_names_are_the_kotlin_serial_names() {
    // `kotlin-types.json` comes from a plain scan of WebSocketRequest.kt and WebSocketResponse.kt
    // (scripts/gen-ctrlproxy-spec.py); the tables must hold exactly those names, no more, no fewer.
    let kotlin = fixture("kotlin-types.json");
    assert_eq!(spec_names(REQUESTS), names(&kotlin["requests"]));
    assert_eq!(spec_names(RESPONSES), names(&kotlin["responses"]));
    assert_eq!((REQUESTS.len(), RESPONSES.len()), (81, 64));
}

#[test]
fn every_request_type_round_trips() {
    let synthesized = fixture("synthesized.json");
    let mut real = std::collections::BTreeSet::new();
    for (test, payload, accepted) in kotlin_payloads() {
        let kind = payload["type"].as_str().unwrap();
        if request_spec(kind).is_none() || !accepted {
            continue;
        }
        let request = Request::decode(&payload.to_string()).unwrap_or_else(|e| panic!("{test}: {kind}: {e}"));
        assert_eq!(serde_json::from_str::<Value>(&request.encode()).unwrap(), payload, "{test}: {kind}");
        real.insert(kind.to_owned());
    }
    // A type no Kotlin test spells out gets a payload built from its required fields.
    for spec in REQUESTS.iter().filter(|s| !real.contains(s.name)).collect::<Vec<_>>() {
        let payload = &synthesized["requests"][spec.name];
        let request = Request::decode(&payload.to_string()).unwrap_or_else(|e| panic!("{}: {e}", spec.name));
        assert_eq!(&serde_json::from_str::<Value>(&request.encode()).unwrap(), payload, "{}", spec.name);
        real.insert(spec.name.to_owned());
    }
    assert_eq!(real.len(), REQUESTS.len(), "a payload for every request type");
}

#[test]
fn every_response_type_parses() {
    let synthesized = fixture("synthesized.json");
    let mut seen = std::collections::BTreeSet::new();
    let mut payloads: Vec<Value> = kotlin_payloads().into_iter().filter(|p| p.2).map(|p| p.1).collect();
    payloads.extend(synthesized["responses"].as_object().unwrap().values().cloned());
    for payload in payloads {
        let kind = payload["type"].as_str().unwrap().to_owned();
        let Some(spec) = response_spec(&kind) else { continue };
        let text = payload.to_string();
        check_response(&text).unwrap_or_else(|e| panic!("{kind}: {e}"));
        let message = Incoming::parse(&text).unwrap_or_else(|e| panic!("{kind}: {e}"));
        assert_eq!(message.request_id().is_some(), spec.correlated && kind != "connected", "{kind}");
        seen.insert(kind);
    }
    assert_eq!(seen.len(), RESPONSES.len(), "a payload for every response type");
}

#[test]
fn refused_literals_miss_a_required_field_or_a_nested_one() {
    // Literals the Kotlin tests expect the decoder to refuse. Some break a rule below the top level
    // (a spec's `id` format), which this table doesn't see; those still decode here.
    let refused: Vec<_> = kotlin_payloads().into_iter().filter(|p| !p.2).collect();
    assert!(!refused.is_empty());
    let missing = refused.iter().filter(|(_, p, _)| Request::decode(&p.to_string()).is_err()).count();
    assert!(missing > 0, "the table refuses what it can see");
}

#[test]
fn kotlin_test_payloads_decode() {
    // From WebSocketRequestTest: `pin saved prototype decodes optional icon`.
    let r = Request::decode(r#"{"type":"pin_saved_prototype","requestId":"pin","id":"panel","icon":"icon"}"#).unwrap();
    assert_eq!(r.request_id.as_deref(), Some("pin"));
    assert_eq!(r.fields["icon"], "icon");
    let r = Request::decode(r#"{"type":"pin_saved_prototype","id":"panel"}"#).unwrap();
    assert_eq!(r.request_id, None);
    assert_eq!(serde_json::from_str::<Value>(&r.encode()).unwrap(), json!({"type": "pin_saved_prototype", "id": "panel"}));
}

#[test]
fn requests_are_checked() {
    assert_eq!(Request::new("nope", json!({})), Err(ProtocolError::UnknownRequest("nope".into())));
    assert_eq!(
        Request::new("request_tap_coordinates", json!({"x": 1.0})),
        Err(ProtocolError::MissingField { message: "request_tap_coordinates".into(), field: "y" })
    );
    assert!(matches!(Request::new("request_tap_coordinates", json!({"x": "a", "y": 2})), Err(ProtocolError::WrongType { field: "x", .. })));
    // Integers are valid doubles: the service decodes `10` as `10.0`.
    assert!(Request::new("request_tap_coordinates", json!({"x": 10, "y": 2})).is_ok());
    assert!(Request::new("request_hierarchy", json!(null)).is_ok());
}

#[test]
fn connected_error_and_failure() {
    let c = Incoming::parse(r#"{"type":"connected","id":3,"supportedCommands":["request_swipe"],"timestamp":1}"#).unwrap();
    assert_eq!(c, Incoming::Connected { id: 3, supported_commands: vec!["request_swipe".into()] });
    let e = Incoming::parse(r#"{"type":"error","requestId":"a","success":false,"error":"Malformed request","timestamp":1}"#).unwrap();
    assert_eq!(e.request_id(), Some("a"));
    assert_eq!(e.failure().as_deref(), Some("Malformed request"));
    let f = Incoming::parse(r#"{"type":"from_the_future","requestId":"b","success":false}"#).unwrap();
    assert_eq!(f.failure().as_deref(), Some("the request failed"));
    let ok = Incoming::parse(r#"{"type":"from_the_future","success":true}"#).unwrap();
    assert_eq!((ok.request_id(), ok.failure()), (None, None));
}

#[test]
fn malformed_messages() {
    for text in ["", "[]", "{}", r#"{"type":3}"#, "{"] {
        assert!(matches!(Incoming::parse(text), Err(ProtocolError::Malformed(_))), "{text}");
    }
}

#[test]
fn interaction_event_is_an_object_on_the_wire() {
    // PerfTimingJsonSerializer embeds a `String` holding JSON as that JSON, not as a quoted string.
    let object = r#"{"type":"interaction_event","timestamp":5,"event":{"kind":"tap","x":1,"y":2}}"#;
    let quoted = r#"{"type":"interaction_event","timestamp":5,"event":"{\"kind\":\"tap\"}"}"#;
    for text in [object, quoted] {
        check_response(text).unwrap();
        assert!(matches!(Incoming::parse(text), Ok(Incoming::Message { kind, .. }) if kind == "interaction_event"));
    }
    let hu = r#"{"type":"hierarchy_update","timestamp":1,"requestId":"a","data":{"a":1},"perfTiming":{"total":3}}"#;
    check_response(hu).unwrap();
}

#[test]
fn a_known_type_missing_a_field_still_parses() {
    let text = r#"{"type":"interaction_event","timestamp":5}"#;
    assert_eq!(check_response(text), Err(ProtocolError::MissingField { message: "interaction_event".into(), field: "event" }));
    assert!(matches!(Incoming::parse(text), Ok(Incoming::Message { .. })));
}
