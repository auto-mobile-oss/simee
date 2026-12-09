#![allow(clippy::unwrap_used)]
use serde_json::{Value, json};

use super::*;

fn fixture(name: &str) -> serde_json::Map<String, Value> {
    let text = std::fs::read_to_string(format!("{}/testdata/ctrlproxy/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    serde_json::from_str::<Value>(&text).unwrap().as_object().unwrap().clone()
}

#[test]
fn every_request_type_round_trips() {
    let fixtures = fixture("requests.json");
    assert_eq!(fixtures.len(), REQUESTS.len(), "a fixture per request type");
    for spec in REQUESTS {
        let payload = &fixtures[spec.name];
        let request = Request::decode(&payload.to_string()).unwrap_or_else(|e| panic!("{}: {e}", spec.name));
        assert_eq!(request.kind, spec.name);
        assert_eq!(request.request_id.as_deref(), Some("r1"));
        let again: Value = serde_json::from_str(&request.encode()).unwrap();
        assert_eq!(&again, payload, "{}", spec.name);
    }
}

#[test]
fn every_response_type_parses() {
    let fixtures = fixture("responses.json");
    assert_eq!(fixtures.len(), RESPONSES.len());
    for spec in RESPONSES {
        let message = Incoming::parse(&fixtures[spec.name].to_string()).unwrap_or_else(|e| panic!("{}: {e}", spec.name));
        assert_eq!(message.request_id().is_some(), spec.correlated && spec.name != "connected", "{}", spec.name);
    }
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
