//! A fake CtrlProxy on a loopback socket: it greets, then runs a script per test.
#![allow(clippy::unwrap_used)]

use std::net::TcpListener;
use std::thread::{self, JoinHandle};

use serde_json::{Value, json};
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;

use super::*;

type Ws = WebSocket<TcpStream>;

fn fake(script: impl FnOnce(&mut Ws) + Send + 'static) -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        let hello = json!({"type": "connected", "id": 1, "supportedCommands": ["request_swipe"], "timestamp": 1});
        ws.send(Message::text(hello.to_string())).unwrap();
        script(&mut ws);
    });
    (port, handle)
}

fn next_request(ws: &mut Ws) -> Value {
    loop {
        if let Message::Text(t) = ws.read().unwrap() {
            return serde_json::from_str(t.as_str()).unwrap();
        }
    }
}

fn send(ws: &mut Ws, v: Value) {
    ws.send(Message::text(v.to_string())).unwrap();
}

fn quick() -> Timeouts {
    Timeouts { connect: Duration::from_secs(5), call: Duration::from_millis(400) }
}

fn tap() -> Request {
    Request::new("request_tap_coordinates", json!({"x": 1.0, "y": 2.0})).unwrap()
}

#[test]
fn request_and_response_with_an_event_between() {
    let (port, server) = fake(|ws| {
        let req = next_request(ws);
        assert_eq!(req["type"], "request_tap_coordinates");
        send(ws, json!({"type": "interaction_event", "timestamp": 2, "event": {"kind": "tap", "x": 1}}));
        send(
            ws,
            json!({"type": "tap_coordinates_result", "requestId": req["requestId"], "success": true, "totalTimeMs": 4, "timestamp": 3}),
        );
    });
    let mut client = Client::connect(port, quick()).unwrap();
    assert_eq!(client.supported_commands(), ["request_swipe"]);
    let reply = client.call(tap()).unwrap();
    assert_eq!(reply.kind, "tap_coordinates_result");
    assert_eq!(reply.body["success"], true);
    let events = client.take_events();
    assert!(matches!(&events[..], [Incoming::Message { kind, body, .. }] if kind == "interaction_event" && body["event"]["kind"] == "tap"));
    server.join().unwrap();
}

#[test]
fn a_frame_that_is_not_a_message_does_not_fail_the_call() {
    let (port, server) = fake(|ws| {
        let req = next_request(ws);
        ws.send(Message::text("not json")).unwrap();
        ws.send(Message::text(r#"["an","array"]"#)).unwrap();
        // A known type missing its required field is still a message, kept for the caller.
        send(ws, json!({"type": "interaction_event", "timestamp": 2}));
        send(ws, json!({"type": "tap_coordinates_result", "requestId": req["requestId"], "success": true, "timestamp": 3}));
    });
    let mut client = Client::connect(port, quick()).unwrap();
    assert_eq!(client.call(tap()).unwrap().kind, "tap_coordinates_result");
    assert_eq!(client.skipped_frames(), 2);
    assert_eq!(client.take_events().len(), 1);
    server.join().unwrap();
}

#[test]
fn an_error_reply_is_an_error() {
    let (port, server) = fake(|ws| {
        let req = next_request(ws);
        send(ws, json!({"type": "error", "requestId": req["requestId"], "success": false, "error": "Malformed request", "timestamp": 2}));
    });
    let mut client = Client::connect(port, quick()).unwrap();
    match client.call(tap()) {
        Err(Error::Remote { message, request_id }) => {
            assert_eq!(message, "Malformed request");
            assert_eq!(request_id.as_deref(), Some("simee-1"));
        }
        other => panic!("{other:?}"),
    }
    server.join().unwrap();
}

#[test]
fn a_closed_socket_is_reported_and_reconnect_recovers() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        for round in 0..2 {
            let (stream, _) = listener.accept().unwrap();
            let mut ws = tungstenite::accept(stream).unwrap();
            send(&mut ws, json!({"type": "connected", "id": round, "timestamp": 1}));
            let req = next_request(&mut ws);
            if round == 0 {
                ws.close(Some(CloseFrame { code: CloseCode::Away, reason: "going away".into() })).unwrap();
                ws.flush().ok();
            } else {
                send(
                    &mut ws,
                    json!({"type": "tap_coordinates_result", "requestId": req["requestId"], "success": true, "totalTimeMs": 4, "timestamp": 2}),
                );
            }
        }
    });
    let mut client = Client::connect(port, quick()).unwrap();
    assert!(matches!(client.call(tap()), Err(Error::Closed(why)) if why == "going away"));
    client.reconnect().unwrap();
    assert_eq!(client.call(tap()).unwrap().kind, "tap_coordinates_result");
    server.join().unwrap();
}

#[test]
fn a_silent_service_times_out() {
    let (port, server) = fake(|ws| {
        next_request(ws);
        // Never answers: hold the socket until the client has given up.
        thread::sleep(Duration::from_millis(900));
    });
    let mut client = Client::connect(port, quick()).unwrap();
    let started = Instant::now();
    assert!(matches!(client.call(tap()), Err(Error::Timeout { ref kind, .. }) if kind == "request_tap_coordinates"));
    assert!(started.elapsed() < Duration::from_millis(850));
    server.join().unwrap();
}

#[test]
fn nothing_listening_is_an_io_error() {
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
    assert!(matches!(Client::connect(port, quick()), Err(Error::Io(_))));
}

#[test]
fn next_event_returns_a_kept_event_then_a_pushed_one_then_times_out() {
    let (port, server) = fake(|ws| {
        let req = next_request(ws);
        send(ws, json!({"type": "interaction_event", "timestamp": 2}));
        send(ws, json!({"type": "tap_coordinates_result", "requestId": req["requestId"], "success": true, "timestamp": 3}));
        // A reply to a call that gave up, then a push event.
        send(ws, json!({"type": "tap_coordinates_result", "requestId": "late", "success": true, "timestamp": 4}));
        send(ws, json!({"type": "prototype_event", "timestamp": 5, "id": "p", "sequence": 1}));
        thread::sleep(Duration::from_millis(600));
    });
    let mut client = Client::connect(port, quick()).unwrap();
    client.call(tap()).unwrap();
    let wait = Duration::from_millis(300);
    assert!(matches!(client.next_event(wait).unwrap(), Some(Incoming::Message { kind, .. }) if kind == "interaction_event"));
    assert!(matches!(client.next_event(wait).unwrap(), Some(Incoming::Message { kind, .. }) if kind == "prototype_event"));
    assert!(client.next_event(Duration::from_millis(50)).unwrap().is_none(), "nothing more pushed");
    server.join().unwrap();
}
