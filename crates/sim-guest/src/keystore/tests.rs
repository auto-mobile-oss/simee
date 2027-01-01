#![allow(clippy::unwrap_used)]
use super::*;

fn reply(text: &str) -> Incoming {
    Incoming::parse(text).unwrap()
}

fn fixture_chain() -> Vec<String> {
    let v: Value = serde_json::from_str(include_str!("../../testdata/attestation/emulator-api35-attestation-chain.json")).unwrap();
    v["chainBase64Der"].as_array().unwrap().iter().map(|c| c.as_str().unwrap().to_owned()).collect()
}

fn chain_reply(chain: Value) -> Incoming {
    reply(&json!({"type": "attestation_chain", "requestId": "r", "timestamp": 1, "certificateChainBase64": chain}).to_string())
}

#[test]
fn requests_are_checked_by_the_spec() {
    let r = reset_request("com.example", Some("login"), Some("token")).unwrap();
    let v: Value = serde_json::from_str(&r.with_id("1").encode()).unwrap();
    assert_eq!(v, json!({"type": "reset_keystore", "requestId": "1", "packageName": "com.example", "scope": "login", "alias": "token"}));
    let v: Value = serde_json::from_str(&reset_request("com.example", None, None).unwrap().encode()).unwrap();
    assert_eq!(v, json!({"type": "reset_keystore", "packageName": "com.example"}));
    assert_eq!(discover_request("com.example").unwrap().kind, "discover_keystore");
    let v: Value = serde_json::from_str(&export_request().unwrap().with_id("2").encode()).unwrap();
    assert_eq!(v, json!({"type": "export_attestation", "requestId": "2"}));
}

#[test]
fn reset_round_trip_strips_unknown_fields() {
    let state = json!({
        "schemaVersion": 1, "capability": "storage.keystore", "outcome": "disabled", "reason": "DISABLED",
        "bridgeAvailable": true, "requestedScope": "login", "requestedAlias": "token", "deletedCount": 0,
        "status": null, "aliases": null, "unexpected": "must be dropped"
    });
    let r = reply(&json!({"type": "keystore_reset", "requestId": "1", "state": state}).to_string());
    let got = read_reset(Some(&r), Some("login"), Some("token"));
    assert_eq!(got.outcome, ResetOutcome::Disabled);
    assert_eq!(got.reason, Some(Reason::Disabled));
    assert!(got.bridge_available);
    assert_eq!(got.requested_scope.as_deref(), Some("login"));
    assert_eq!((got.status, got.aliases, got.deleted_count), (None, None, 0));
}

#[test]
fn reset_reads_deleted_aliases() {
    let state = json!({
        "schemaVersion": 1, "capability": "storage.keystore", "outcome": "ok", "bridgeAvailable": true,
        "status": "partial", "deletedCount": 1,
        "aliases": [{"alias": "a", "outcome": "deleted"}, {"alias": "b", "outcome": "locked"}]
    });
    let r = reply(&json!({"type": "keystore_reset", "state": state}).to_string());
    let got = read_reset(Some(&r), None, None);
    assert_eq!((got.outcome, got.status, got.deleted_count), (ResetOutcome::Ok, Some(ResetStatus::Partial), 1));
    assert_eq!(got.aliases.unwrap()[1].outcome, AliasOutcome::Locked);
}

#[test]
fn reset_refusals_say_which() {
    assert_eq!(Reset::unsupported(Some("s"), None).reason, Some(Reason::DeclaredUnsupported));
    let timeout = read_reset(None, Some("s"), Some("a"));
    assert_eq!((timeout.outcome, timeout.reason), (ResetOutcome::Unavailable, Some(Reason::BridgeUnavailable)));
    assert_eq!((timeout.requested_scope.as_deref(), timeout.requested_alias.as_deref(), timeout.deleted_count), (Some("s"), Some("a"), 0));
    assert!(!timeout.bridge_available);
    // An error reply, an outcome outside the closed set and a wrong schema version are unavailable.
    let err = reply(r#"{"type":"error","requestId":"1","error":"boom"}"#);
    assert_eq!(read_reset(Some(&err), None, None).outcome, ResetOutcome::Unavailable);
    for bad in [
        json!({"schemaVersion": 1, "capability": "storage.keystore", "outcome": "nope", "bridgeAvailable": true, "deletedCount": 0}),
        json!({"schemaVersion": 2, "capability": "storage.keystore", "outcome": "ok", "bridgeAvailable": true, "deletedCount": 0}),
        json!({"schemaVersion": 1, "capability": "storage.keystore", "outcome": "ok", "bridgeAvailable": true, "deletedCount": -1}),
    ] {
        let r = reply(&json!({"type": "keystore_reset", "state": bad}).to_string());
        assert_eq!(read_reset(Some(&r), None, None).outcome, ResetOutcome::Unavailable);
    }
}

#[test]
fn discovery_reports_scopes() {
    let state = json!({
        "schemaVersion": 1, "capability": "storage.keystore", "outcome": "ok", "bridgeAvailable": true,
        "metadata": "supported", "mutation": "declared_unsupported", "deviceLocked": "unlocked",
        "scopes": ["login", "payments"], "unexpected": 1
    });
    let r = reply(&json!({"type": "keystore_discovery", "state": state}).to_string());
    let d = read_discovery(Some(&r)).unwrap();
    assert_eq!((d.outcome, d.device_locked), (DiscoveryOutcome::Ok, DeviceLocked::Unlocked));
    assert_eq!(d.scopes, ["login", "payments"]);
}

#[test]
fn discovery_refusals_say_which() {
    let old = Discovery::unsupported();
    assert_eq!((old.outcome, old.reason), (DiscoveryOutcome::Unsupported, Some(Reason::DeclaredUnsupported)));
    assert!(old.scopes.is_empty() && !old.bridge_available);
    assert_eq!(old.device_locked, DeviceLocked::Unknown);
    let timeout = read_discovery(None).unwrap();
    assert_eq!((timeout.outcome, timeout.reason), (DiscoveryOutcome::Unavailable, Some(Reason::BridgeUnavailable)));
    let err = reply(r#"{"type":"error","requestId":"1","error":"boom"}"#);
    assert_eq!(read_discovery(Some(&err)), Err(Error::Device("boom".into())));
    let bad = json!({"schemaVersion": 1, "capability": "storage.keystore", "outcome": "ok", "bridgeAvailable": true,
        "metadata": "other", "mutation": "declared_unsupported", "deviceLocked": "locked", "scopes": []});
    let r = reply(&json!({"type": "keystore_discovery", "state": bad}).to_string());
    assert!(matches!(read_discovery(Some(&r)), Err(Error::Malformed(_))));
}

#[test]
fn chain_round_trips() {
    let r = chain_reply(json!(["leaf", "root"]));
    assert_eq!(read_chain(Some(&r)).unwrap(), ["leaf", "root"]);
}

#[test]
fn the_emulator_chain_parses_through_attestation() {
    let chain = fixture_chain();
    let r = chain_reply(json!(chain));
    let (got, att) = read_attestation(Some(&r)).unwrap();
    assert_eq!(got, chain);
    assert_eq!(att.chain.len(), chain.len());
    assert_eq!(att.app_id.unwrap().packages[0].name, "dev.jasonpearson.automobile.ctrlproxy");
}

#[test]
fn old_ctrlproxy_is_refused_before_sending() {
    let e = require_export(&["get_preferences".to_owned()]).unwrap_err();
    assert_eq!(e, Error::TooOld { command: "export_attestation" });
    let m = e.to_string();
    assert!(m.contains("installed CtrlProxy is too old"), "{m}");
    assert!(m.contains("CtrlProxy 0.0.90 or newer"), "{m}");
    assert!(require_export(&["export_attestation".to_owned()]).is_ok());
}

#[test]
fn timeout_and_device_errors_are_errors_that_say_which() {
    let t = read_chain(None).unwrap_err();
    assert_eq!(t, Error::TimedOut { command: "export_attestation" });
    assert!(t.to_string().contains("timed out"));
    let r =
        reply(r#"{"type":"error","requestId":"1","timestamp":1,"message":"Attestation unavailable","error":"Attestation unavailable"}"#);
    assert_eq!(read_chain(Some(&r)), Err(Error::Device("Attestation unavailable".into())));
    let r = reply(r#"{"type":"attestation_chain","requestId":"1","timestamp":1,"certificateChainBase64":["a","b"],"error":"no key"}"#);
    assert_eq!(read_chain(Some(&r)), Err(Error::Device("no key".into())));
}

#[test]
fn malformed_chains_are_rejected() {
    for chain in [json!([]), json!(["leaf"]), json!("bad"), json!([1, 2]), json!(["a", ""]), json!(vec!["a"; 17])] {
        assert!(matches!(read_chain(Some(&chain_reply(chain))), Err(Error::Malformed(_))));
    }
    let long = "A".repeat(CERT_MAX_LEN + 1);
    assert!(matches!(read_chain(Some(&chain_reply(json!(["a", long])))), Err(Error::Malformed(_))));
    let other = reply(r#"{"type":"keystore_reset","state":{}}"#);
    assert!(matches!(read_chain(Some(&other)), Err(Error::Malformed(_))));
    // A chain whose certificates aren't DER is the attestation parser's refusal.
    assert!(matches!(read_attestation(Some(&chain_reply(json!(["leaf", "root"])))), Err(Error::Malformed(_))));
}
