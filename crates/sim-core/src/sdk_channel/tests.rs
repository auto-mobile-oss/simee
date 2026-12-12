#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use serde_json::json;

use super::*;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/sdk")
}

fn goldens(prefix: &str) -> Vec<(String, String)> {
    let mut out: Vec<_> = std::fs::read_dir(dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with(prefix))
        .map(|n| {
            let text = std::fs::read_to_string(dir().join(&n)).unwrap();
            (n, text.strip_suffix('\n').unwrap_or(&text).to_owned())
        })
        .collect();
    out.sort();
    out
}

const ALL_KINDS: [&str; 12] = [
    "capabilities",
    "screen_identity",
    "trigger",
    "observation.snapshot",
    "observation.action",
    "webview.snapshot",
    "webview.action",
    "car.templates",
    "car.action",
    "accessibility.focus",
    "accessibility.magic_tap",
    "keystore.reset",
];

#[test]
fn every_message_golden_round_trips_byte_for_byte() {
    let lines = goldens("msg-");
    assert!(lines.len() >= 13, "one golden per message type");
    for (name, line) in lines {
        let msg = Message::decode(line.as_bytes()).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(msg.encode(), line, "{name}");
        assert_eq!(msg.encode_line(), format!("{line}\n"), "{name}");
    }
}

#[test]
fn every_message_type_has_a_golden() {
    let seen: Vec<String> = goldens("msg-")
        .iter()
        .filter_map(|(_, l)| match Message::decode(l.as_bytes()).unwrap() {
            Message::Known(k) => serde_json::to_value(&k).unwrap()["t"].as_str().map(str::to_owned),
            Message::Unknown { .. } => None,
        })
        .collect();
    for t in KNOWN_TYPES {
        assert!(seen.iter().any(|s| s == t), "no golden for `{t}`");
    }
}

#[test]
fn event_goldens_round_trip_and_dropped_kinds_are_counted_not_kept() {
    let mut dropped = 0;
    for (name, line) in goldens("event-") {
        let ev = Event::decode(&line).unwrap_or_else(|e| panic!("{name}: {e}"));
        match &ev {
            Event::Dropped { kind } => {
                dropped += 1;
                assert!(DROPPED_KINDS.contains(&kind.as_str()), "{name}");
                assert_eq!(ev.encode(), format!(r#"{{"type":"{kind}"}}"#));
            }
            _ => assert_eq!(ev.encode(), line, "{name}"),
        }
    }
    assert_eq!(dropped, DROPPED_KINDS.len());
}

#[test]
fn typed_events_decode_their_fields() {
    let (_, line) = &goldens("event-crash")[0];
    let Event::Typed(typed) = Event::decode(line).unwrap() else {
        panic!("not typed");
    };
    let Typed::Crash { exception_class, exception_message, thread_name, .. } = *typed else {
        panic!("not a crash");
    };
    assert_eq!(exception_class, "java.lang.NullPointerException");
    assert_eq!(exception_message, None);
    assert_eq!(thread_name, "main");
}

#[test]
fn an_event_a_sender_leaves_optional_fields_out_of_still_decodes() {
    let ev = Event::decode(r#"{"type":"navigation","timestamp":5,"destination":"a","source":"CUSTOM"}"#).unwrap();
    assert_eq!(ev.kind(), Some("navigation"));
}

#[test]
fn an_unknown_t_survives_a_round_trip_as_raw_json() {
    let line = r#"{"t":"from_the_future","z":1,"a":[true, null]}"#;
    let msg = Message::decode(line.as_bytes()).unwrap();
    let Message::Unknown { t, .. } = &msg else {
        panic!("known");
    };
    assert_eq!(t, "from_the_future");
    assert_eq!(msg.encode(), line);
}

#[test]
fn an_unknown_event_type_survives_inside_a_batch() {
    let line = r#"{"t":"batch","id":"b","urgent":true,"events":[{"type":"hang","b":1,"a":2},{"type":"anr","timestamp":1,"applicationId":null,"pid":1,"processName":"p","importance":"i","trace":null,"reason":"r","appVersion":null,"deviceInfo":null}]}"#;
    let msg = Message::decode(line.as_bytes()).unwrap();
    assert_eq!(msg.encode(), line);
    let Message::Known(Known::Batch { events, .. }) = msg else {
        panic!("not a batch");
    };
    assert!(matches!(&events[0], Event::Unknown { kind: Some(k), .. } if k == "hang"));
    assert_eq!(events[1].kind(), Some("anr"));
}

#[test]
fn a_known_t_with_a_missing_field_is_malformed_not_unknown() {
    assert!(matches!(Message::decode(br#"{"t":"hello","token":"x"}"#), Err(LineError::Malformed(_))));
    assert!(matches!(Message::decode(br#"{"no":"t"}"#), Err(LineError::Malformed(_))));
    assert!(matches!(Message::decode(b"not json"), Err(LineError::Malformed(_))));
}

fn padded(t: &str, len: usize) -> Vec<u8> {
    let head = format!(r#"{{"t":"{t}","id":1,"ok":true,"body":""#);
    let tail = r#""}"#;
    let mut line = head.into_bytes();
    line.resize(len - tail.len(), b'x');
    line.extend_from_slice(tail.as_bytes());
    assert_eq!(line.len(), len);
    line
}

#[test]
fn a_line_one_byte_over_a_mebibyte_is_refused_with_bye() {
    let line = padded("ping", MAX_LINE + 1);
    let err = Message::decode(&line).unwrap_err();
    assert_eq!(err, LineError::TooLong { limit: MAX_LINE });
    assert_eq!(err.bye(), Some(Known::Bye { reason: "line_too_long".into() }));
    assert!(check_line(&padded("ping", MAX_LINE)).is_ok());
}

#[test]
fn a_res_may_be_four_mebibytes() {
    let line = padded("res", MAX_RES_LINE);
    assert!(check_line(&line).is_ok());
    let Message::Known(Known::Res { ok, body, .. }) = Message::decode(&line).unwrap() else {
        panic!("not a res");
    };
    assert!(ok);
    assert_eq!(body.unwrap().as_str().unwrap().len(), MAX_RES_LINE - r#"{"t":"res","id":1,"ok":true,"body":""}"#.len());
    let over = padded("res", MAX_RES_LINE + 1);
    assert!(check_line(&over).is_err());
}

#[test]
fn split_line_takes_lines_and_bounds_an_unfinished_one() {
    assert_eq!(split_line(b"{\"t\":\"ping\",\"n\":1}\nrest"), Split::Line(b"{\"t\":\"ping\",\"n\":1}", b"rest"));
    assert_eq!(split_line(b"{\"t\":\"pi"), Split::Incomplete);
    assert!(matches!(split_line(&vec![b'x'; MAX_RES_LINE + 1]), Split::TooLong(_)));
    let mut long = padded("ping", MAX_LINE + 1);
    long.push(b'\n');
    assert!(matches!(split_line(&long), Split::TooLong(_)));
}

#[test]
fn ack_results_are_the_broadcast_contracts_codes() {
    for (r, code) in [(AckResult::Accepted, 1000), (AckResult::QueueFull, 1001), (AckResult::Invalid, 1002)] {
        assert_eq!(r.code(), code);
        assert_eq!(AckResult::from_code(code), Some(r));
    }
    assert_eq!(AckResult::from_code(1003), None);
}

#[test]
fn welcome_defaults_its_windows() {
    let Message::Known(Known::Welcome(w)) = Message::decode(br#"{"t":"welcome","v":1,"device":"d"}"#).unwrap() else {
        panic!();
    };
    assert_eq!((w.window, w.max_requests), (4, 8));
}

fn payload_golden(kind: &str) -> Value {
    let name = format!("payload-{}.json", kind.replace(['.', '_'], "-"));
    let text = std::fs::read_to_string(dir().join(name)).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn each_request_kind_accepts_its_golden_payload_and_rejects_a_missing_field() {
    for kind in ALL_KINDS {
        let k = RequestKind::parse(kind).unwrap();
        assert_eq!(k.as_str(), kind);
        let payload = payload_golden(kind);
        assert_eq!(k.validate(&payload), Ok(()), "{kind}");
        assert!(matches!(k.validate(&json!(null)), Err(RequestError::NotAnObject { .. })), "{kind}");
        for field in k.required_strings() {
            let mut cut = payload.clone();
            cut.as_object_mut().unwrap().remove(*field);
            assert!(matches!(k.validate(&cut), Err(RequestError::Field { field: f, .. }) if f == *field), "{kind} without {field}");
            let mut wrong = payload.clone();
            wrong[*field] = json!(3);
            assert!(k.validate(&wrong).is_err(), "{kind} with a number {field}");
        }
    }
}

#[test]
fn custom_capability_ids_are_accepted_and_the_dropped_features_refused() {
    assert_eq!(RequestKind::parse("app.checkout-flow").unwrap(), RequestKind::Custom("app.checkout-flow".into()));
    assert_eq!(RequestKind::Custom("x".into()).validate(&json!({})), Ok(()));
    for id in RESERVED_IDS {
        assert!(matches!(RequestKind::parse(id), Err(RequestError::Reserved(_))));
    }
    for bad in ["", "Has Space", "UPPER", &"a".repeat(129)] {
        assert!(matches!(RequestKind::parse(bad), Err(RequestError::BadKind(_))), "{bad}");
    }
}

#[test]
fn a_request_is_built_validated_with_its_deadline_clamped() {
    let k = RequestKind::Trigger;
    let req = Known::request(3, &k, json!({"trigger":"t"}), 0).unwrap();
    assert!(matches!(req, Known::Req { deadline_ms: 5_000, .. }));
    let req = Known::request(3, &k, json!({"trigger":"t"}), 99_000).unwrap();
    assert!(matches!(req, Known::Req { deadline_ms: 30_000, .. }));
    assert!(Known::request(3, &k, json!({}), 1).is_err());
}

#[test]
fn the_channel_file_round_trips() {
    let text = std::fs::read_to_string(dir().join("channel-file.json")).unwrap();
    let file = ChannelFile::parse(&text).unwrap();
    assert_eq!(file.encode(), text);
    assert_eq!(file.endpoints[1], Endpoint { host: "127.0.0.1".into(), port: 41003 });
    assert_eq!(ChannelFile::parse(&file.encode()).unwrap(), file);
}

#[test]
fn a_channel_file_with_v_2_is_refused_with_a_reason() {
    let text = std::fs::read_to_string(dir().join("channel-file.json")).unwrap();
    let v2 = text.replace(r#""v":1"#, r#""v":2"#);
    let err = ChannelFile::parse(&v2).unwrap_err();
    assert_eq!(err, ChannelFileError::UnsupportedVersion(2));
    assert!(err.to_string().contains("version 2"));
}

#[test]
fn a_malformed_channel_file_is_refused() {
    for bad in [
        "",
        r#"{"device":"d"}"#,
        r#"{"v":1,"device":"d","token":"","endpoints":[{"host":"h","port":1}]}"#,
        r#"{"v":1,"device":"d","token":"t","endpoints":[]}"#,
        r#"{"v":1,"device":"d","token":"t","endpoints":[{"host":"h","port":0}]}"#,
    ] {
        assert!(matches!(ChannelFile::parse(bad), Err(ChannelFileError::Malformed(_))), "{bad}");
    }
}
