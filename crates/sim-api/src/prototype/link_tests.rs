//! The agent's lines over a process's streams, with the app played by a thread.
#![allow(clippy::unwrap_used)]

use super::*;
use std::io::{PipeReader, PipeWriter, pipe};

const WAIT: Duration = Duration::from_secs(20);
const HELLO: &str = "{\"type\":\"hello_result\",\"agentVersion\":\"0.1.0\",\"protocolVersion\":1,\
     \"capabilities\":[\"get_prototype_status\",\"patch_prototype\"]}\n";

/// Starts `app` on the other end of a pair of pipes, and connects.
fn connect(call: Duration, app: impl FnOnce(BufReader<PipeReader>, PipeWriter) + Send + 'static) -> Result<Agent, String> {
    let (app_reads, to) = pipe().unwrap();
    let (from, app_writes) = pipe().unwrap();
    std::thread::spawn(move || app(BufReader::new(app_reads), app_writes));
    Agent::over_streams(to, from, "t0", WAIT, call)
}

fn read(from: &mut BufReader<PipeReader>) -> Value {
    let mut line = String::new();
    from.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn patch() -> Request {
    Request::new("patch_prototype", json!({"id": "home", "ops": []})).unwrap()
}

#[test]
fn a_patch_goes_to_the_app_and_an_event_on_the_way_is_kept() {
    let agent = connect(WAIT, |mut from, mut to| {
        assert_eq!(read(&mut from), json!({"type": "hello", "token": "t0"}));
        to.write_all(HELLO.as_bytes()).unwrap();
        let asked = read(&mut from);
        assert_eq!((&asked["type"], &asked["id"]), (&json!("patch_prototype"), &json!("home")));
        writeln!(to, "not a frame").unwrap();
        writeln!(to, "{}", json!({"type": "prototype_event", "sequence": 4})).unwrap();
        writeln!(to, "{}", json!({"type": "prototype_result", "requestId": asked["requestId"], "success": true, "revision": 2})).unwrap();
        read(&mut from);
    })
    .unwrap();
    let mut link = Link::Agent(Box::new(agent));
    assert_eq!((link.name(), link.shown_on()), ("the app on host ART", ShownOn::Android));
    assert!(link.supported().iter().any(|c| c == INSPECT));
    assert_eq!(link.lacks("show_prototype").as_deref(), Some("an app on host ART doesn't decode `show_prototype`"));
    assert_eq!(link.answer(patch()).unwrap().body["revision"], 2);
    assert_eq!(link.take_events().len(), 1);
}

#[test]
fn an_app_that_ends_is_a_dead_connection() {
    let mut agent = connect(WAIT, |mut from, mut to| {
        read(&mut from);
        to.write_all(HELLO.as_bytes()).unwrap();
        read(&mut from);
    })
    .unwrap();
    let why = agent.answer(patch()).err().unwrap();
    assert!(matches!(&why, LinkError::Dead(w) if w == "the app on host ART ended"), "{why}");
}

#[test]
fn an_app_that_reads_nothing_ends_the_wait_not_the_server() {
    let (hold, held) = sync_channel::<()>(0);
    let mut agent = connect(Duration::from_millis(200), move |mut from, mut to| {
        read(&mut from);
        to.write_all(HELLO.as_bytes()).unwrap();
        held.recv().ok();
    })
    .unwrap();
    // More than a pipe holds.
    let big = Request::new("patch_prototype", json!({"id": "home", "ops": ["x".repeat(4 << 20)]})).unwrap();
    assert!(matches!(agent.answer(big), Err(LinkError::Dead(_))));
    drop(hold);
}

#[test]
fn an_endless_line_is_cut_off() {
    let why = connect(WAIT, |mut from, mut to| {
        read(&mut from);
        while to.write_all(&[b'a'; 1 << 16]).is_ok() {}
    })
    .err()
    .unwrap();
    assert_eq!(why, "the app on host ART sent a line over 16777216 bytes");
}

#[test]
fn a_screen_belongs_to_the_answer_it_follows_and_events_are_acknowledged_with_the_next_request() {
    let hello = HELLO.replace("\"agentVersion\"", "\"appInstanceId\":\"i1\",\"agentVersion\"");
    let mut agent = connect(WAIT, move |mut from, mut to| {
        read(&mut from);
        to.write_all(hello.as_bytes()).unwrap();
        writeln!(to, "{}", json!({"type": "host", "event": "started", "ms": 7})).unwrap();
        // One of before the patch, which says nothing of it.
        writeln!(to, "{}", json!({"type": "host", "event": "screen", "lines": 1, "texts": ["old"]})).unwrap();
        let asked = read(&mut from);
        writeln!(to, "{}", json!({"type": "prototype_event", "sequence": 4})).unwrap();
        writeln!(to, "{}", json!({"type": "prototype_result", "requestId": asked["requestId"], "success": true})).unwrap();
        writeln!(to, "{}", json!({"type": "host", "event": "screen", "lines": 3, "texts": ["new"]})).unwrap();
        assert_eq!(read(&mut from), json!({"type": "ack", "appInstanceId": "i1", "sequence": 4}));
        read(&mut from);
        writeln!(to, "{}", json!({"type": "host", "event": "failed", "error": "it threw"})).unwrap();
    })
    .unwrap();
    assert_eq!(agent.started(WAIT).unwrap().unwrap()["ms"], 7);
    agent.answer(patch()).unwrap();
    assert_eq!(agent.screen(WAIT).unwrap().unwrap()["texts"], json!(["new"]));
    let why = agent.answer(patch()).err().unwrap().to_string();
    assert_eq!(why, "the app on host ART failed: it threw");
}

#[test]
fn an_app_that_says_too_much_between_two_calls_is_cut_off() {
    let (cut, was_cut) = sync_channel::<()>(1);
    let mut agent = connect(WAIT, move |mut from, mut to| {
        read(&mut from);
        to.write_all(HELLO.as_bytes()).unwrap();
        let line = [vec![b' '; 1 << 20], b"\n".to_vec()].concat();
        while to.write_all(&line).is_ok() {}
        cut.send(()).ok();
    })
    .unwrap();
    was_cut.recv_timeout(WAIT).unwrap();
    let why = agent.started(WAIT).err().unwrap().to_string();
    assert!(why.contains("between two calls"), "{why}");
}
