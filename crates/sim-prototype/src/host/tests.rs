#![allow(clippy::unwrap_used)]

use super::*;

fn body(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn http(raw: &str) -> Result<Url, &'static str> {
    Url::parse(raw, &["http", "https"]).map_err(|p| p.code)
}

#[test]
fn a_spec_uses_the_host_unless_it_says_device() {
    let button = |action: Value| json!({"root": {"type": "button", "onTap": [{"type": "sequence", "actions": [action]}]}});
    assert!(uses_host(&button(json!({"type": "request", "url": "https://a.test"}))));
    assert!(uses_host(&button(json!({"type": "request", "via": "host"}))));
    assert!(!uses_host(&button(json!({"type": "request", "via": "device"}))));
    assert!(!uses_host(&button(json!({"type": "setState", "via": "host"}))));
    assert!(uses_host(&json!({"channels": {"a": {"via": "device"}, "b": {"kind": "sse"}}})));
    assert!(!uses_host(&json!({"channels": {"a": {"via": "device"}}})));
}

#[test]
fn a_call_is_read_with_its_timeout_bounded() {
    let frame = json!({"requestId": "r1", "prototypeId": "p", "method": "POST", "url": "https://a.test/x", "headers": {"A": "b"},
        "body": {"z": 1, "a": [2]}, "timeoutMs": 90_000});
    let FromDevice::Call(call) = parse("prototype_request", &body(frame.clone())) else { panic!("no call") };
    assert_eq!((call.id.as_str(), call.method.as_str(), call.timeout), ("r1", "POST", Duration::from_secs(30)));
    assert_eq!(encode_body(&call), Some((br#"{"a":[2],"z":1}"#.to_vec(), true)));
    let mut plain = frame.clone();
    plain.as_object_mut().unwrap().remove("timeoutMs");
    plain["body"] = json!("as it is");
    let FromDevice::Call(call) = parse("prototype_request", &body(plain)) else { panic!("no call") };
    assert_eq!((call.timeout, encode_body(&call)), (Duration::from_secs(10), Some((b"as it is".to_vec(), false))));

    for (key, bad) in
        [("method", json!("TRACE")), ("timeoutMs", json!(0)), ("headers", json!({"a": 1})), ("url", json!(3)), ("prototypeId", json!(""))]
    {
        let mut wrong = frame.clone();
        wrong[key] = bad;
        let FromDevice::Refused(answer) = parse("prototype_request", &body(wrong)) else { panic!("{key} accepted") };
        assert!(answer.starts_with(r#"{"type":"prototype_response","#), "{answer}");
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!((&answer["requestId"], &answer["error"]["code"]), (&json!("r1"), &json!("invalid_request")), "{key}");
    }
}

#[test]
fn channel_frames_are_read_and_malformed_ones_answered_when_something_waits() {
    let open =
        json!({"connectionId": "c", "prototypeId": "p", "channel": "chat", "kind": "sse", "url": "https://a.test", "lastEventId": "7"});
    let FromDevice::Open(o) = parse("prototype_channel_open", &body(open.clone())) else { panic!("no open") };
    assert!(o.events && o.protocols.is_empty() && o.last_event_id.as_deref() == Some("7"));
    let mut wrong = open;
    wrong["kind"] = json!("smoke");
    let FromDevice::Refused(answer) = parse("prototype_channel_open", &body(wrong)) else { panic!("accepted") };
    assert!(answer.starts_with(r#"{"type":"prototype_channel_closed","connectionId":"c","error":{"#), "{answer}");
    assert_eq!(parse("prototype_channel_send", &body(json!({"connectionId": "c"}))), FromDevice::Ignored);
    assert_eq!(
        parse("prototype_channel_close", &body(json!({"connectionId": "c", "code": 1000, "reason": "bye"}))),
        FromDevice::Close { id: "c".into(), code: Some(1000), reason: Some("bye".into()) }
    );
}

/// CtrlProxy routes a frame by how its text begins, so the type is always first.
#[test]
fn every_frame_for_the_device_leads_with_its_type() {
    let answered = Answered { status: 200, headers: BTreeMap::from([("a".into(), "b".into())]), body: json!({"x": 1}) };
    let problem = Problem { code: "handshake_failed", message: "no".into(), status: Some(403) };
    for (frame, kind) in [
        (response("r", Ok(answered), Duration::from_millis(12)), "prototype_response"),
        (response("r", Err(Problem::blocked()), Duration::ZERO), "prototype_response"),
        (opened("c", Some("v1")), "prototype_channel_opened"),
        (message("c", "hi", None, None), "prototype_channel_frame"),
        (closed("c", None, None, Some(&problem)), "prototype_channel_closed"),
    ] {
        assert!(frame.starts_with(&format!("{{\"type\":\"{kind}\",")), "{frame}");
        assert!(serde_json::from_str::<Value>(&frame).is_ok(), "{frame}");
    }
    let shut: Value = serde_json::from_str(&closed("c", Some(1000), Some(""), Some(&problem))).unwrap();
    assert_eq!(shut["error"]["status"], 403);
    assert!(shut.get("reason").is_none());
}

#[test]
fn headers_of_the_connection_itself_are_refused() {
    let one = |name: &str, value: &str| vec![(name.to_owned(), value.to_owned())];
    for name in ["Host", "cookie", "Proxy-Authorization", "Transfer-Encoding", "a b", ""] {
        assert!(header_problem(&one(name, "x"), false).is_some(), "{name}");
    }
    assert!(header_problem(&one("X-A", "a\r\nHost: b"), false).is_some());
    assert!(header_problem(&one("Authorization", "Bearer x"), false).is_none());
    assert!(header_problem(&one("Last-Event-ID", "1"), false).is_none());
    assert!(header_problem(&one("Last-Event-ID", "1"), true).is_some());
}

#[test]
fn urls_are_cut_and_encoded() {
    let url = http("HTTPS://Api.Test/a/./b/../c d?q=é x#frag").unwrap();
    assert_eq!((url.host.as_str(), url.port, url.target.as_str()), ("api.test", 443, "/a/c%20d?q=%C3%A9%20x"));
    assert_eq!(url.authority(), "api.test");
    assert_eq!(http("http://[2001:db8::1]:8080").unwrap().authority(), "[2001:db8::1]:8080");
    assert_eq!(http("http://a.test?x=1%2F2").unwrap().target, "/?x=1%2F2");
    for (raw, code) in [
        ("/relative", "invalid_url"),
        ("ftp://a.test/", "invalid_url"),
        ("http:///x", "invalid_url"),
        ("http://a.test:0/", "invalid_url"),
        ("http://a.test:99999/", "invalid_url"),
        ("http://a.test:8x/", "invalid_url"),
        ("http://[::1/", "invalid_url"),
        ("http://bücher.test/", "invalid_url"),
        ("http://user:pass@a.test/", "invalid_request"),
    ] {
        assert_eq!(http(raw), Err(code), "{raw}");
    }
}

#[test]
fn redirects_lead_where_the_location_says() {
    let from = http("https://a.test/dir/page?x=1").unwrap();
    for (location, target) in
        [("/top", "/top"), ("next", "/dir/next"), ("../up?y=2", "/up?y=2"), ("?z=3", "/dir/page?z=3"), ("", "/dir/page?x=1")]
    {
        let next = from.join(location).unwrap();
        assert_eq!((next.target.as_str(), next.same_origin(&from)), (target, true), "{location}");
    }
    let away = from.join("//b.test:444/x").unwrap();
    assert_eq!((away.host.as_str(), away.port, away.same_origin(&from)), ("b.test", 444, false));
    assert!(!from.join("http://a.test/").unwrap().secure());
    assert!(from.join("file:///etc/passwd").is_err());
    assert_eq!(redirected(302, "POST"), ("GET", false));
    assert_eq!(redirected(307, "POST"), ("POST", true));
    assert_eq!(redirected(303, "DELETE"), ("GET", false));
    assert_eq!(redirected(301, "GET"), ("GET", true));
}

#[test]
fn a_body_is_json_or_the_text_itself() {
    assert_eq!(decode_body(b"").unwrap(), Value::Null);
    assert_eq!(decode_body(br#"{"a":1}"#).unwrap(), json!({"a": 1}));
    assert_eq!(decode_body(b"<html>").unwrap(), json!("<html>"));
    // A number no JSON text can carry on: the text stands.
    assert_eq!(decode_body(b"1e400").unwrap(), json!("1e400"));
    assert_eq!(decode_body(b"null").unwrap_err().code, "invalid_response");
}

/// The same events however the bytes are cut.
#[test]
fn an_event_stream_reads_the_same_in_any_pieces() {
    let stream =
        "\u{feff}: hello\r\nid: 1\r\ndata: a é\r\ndata: b\r\n\r\nevent: x\rdata:  two\r\rid: 3\n\ndata\n\nretry: 5\ndata: unfinished";
    let event =
        |event: Option<&str>, data: &str, id: &str| StreamEvent { event: event.map(str::to_owned), data: data.into(), id: Some(id.into()) };
    let expected = vec![event(None, "a é\nb", "1"), event(Some("x"), " two", "1"), event(None, "", "3")];
    for size in 1..stream.len() {
        let mut parser = EventStream::default();
        let got: Vec<StreamEvent> = stream.as_bytes().chunks(size).flat_map(|c| parser.push(c).unwrap()).collect();
        assert_eq!(got, expected, "in pieces of {size}");
    }
    let mut resumed = EventStream::resumed(Some("9"));
    assert_eq!(resumed.push(b"data: a\n\n").unwrap(), vec![event(None, "a", "9")]);
}

#[test]
fn an_event_over_the_limit_is_refused_before_it_ends() {
    let mut parser = EventStream::default();
    assert_eq!(parser.push(&vec![b'a'; max_frame_bytes() + 7]).unwrap_err().code, "too_large");
    let mut parser = EventStream::default();
    let whole = format!("data: {}\n\n", "a".repeat(max_frame_bytes()));
    assert_eq!(parser.push(whole.as_bytes()).unwrap().len(), 1);
    let mut parser = EventStream::default();
    let over = format!("data: {}\n\n", "a".repeat(max_frame_bytes() + 1));
    assert_eq!(parser.push(over.as_bytes()).unwrap_err().code, "too_large");
}
