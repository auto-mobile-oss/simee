//! `simee-api-engine`'s `forward::handshake_tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::Client;
    pub(super) use crate::table::methods;
    pub(super) use crate::transport::{self, Stream};
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_api_engine::forward::*;
    pub(super) use std::path::Path;
    pub(super) use std::sync::OnceLock;
    pub(super) use std::time::{Duration, Instant};
}
use of_source::*;

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

use crate::transport::Listener;

fn socket(tag: &str) -> PathBuf {
    let path = crate::transport::test_endpoint(&format!("simee-hs-{tag}-{}.sock", std::process::id()));
    std::fs::remove_file(&path).ok();
    path
}

/// A server that answers every request with `answer(method)`.
fn answering(tag: &str, answer: fn(&str) -> String) -> PathBuf {
    let path = socket(tag);
    let listener = Listener::bind(&path).expect("bind");
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut writer = stream.try_clone().expect("clone");
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    let req: Value = serde_json::from_str(&line).expect("request");
                    let reply = answer(req["method"].as_str().unwrap_or(""));
                    writeln!(writer, "{reply}").expect("write");
                }
            });
        }
    });
    path
}

#[test]
fn a_matching_server_is_used() {
    let path = socket("match");
    crate::serve_in_background(path.clone()).expect("serve");
    // The server's first answer builds every schema for its `table_hash`. An unoptimized build on a busy
    // machine takes longer for that than the handshake waits, so it is done before.
    crate::table_hash::table_hash();
    let mut client = Client::handshake(&path, HANDSHAKE_TIMEOUT).expect("same build");
    assert_eq!(client.call("identity", &Value::Null), Ok(crate::table_hash::identity()));
    std::fs::remove_file(path).ok();
}

/// `--log-dir` gives an auto-started server a log directory its clients don't name.
#[test]
fn a_server_whose_logs_are_elsewhere_is_used() {
    crate::table::register_table();
    let ours = identity();
    let mut theirs = ours.clone();
    theirs["directories"].as_array_mut().expect("rows").push(json!({"name": "logs", "path": "/l", "set_by": "SIMEE_LOG_DIR"}));
    assert!(same_process(&theirs, ours));
    theirs["env"] = json!("another");
    assert!(!same_process(&theirs, ours));
}

#[test]
fn another_build_or_an_old_server_is_not_used() {
    crate::table::register_table();
    let other = answering("other", |_| {
        let mut id = identity().clone();
        id["build"] = json!("0.0.0+0000000000000000");
        json!({"id": 1, "ok": true, "result": id}).to_string()
    });
    let err = Client::handshake(&other, HANDSHAKE_TIMEOUT).err().expect("another build");
    assert!(err.starts_with("the server is another build"), "{err}");
    let old = answering("old", |m| json!({"id": 1, "ok": false, "error": format!("unknown method `{m}`; call `help`")}).to_string());
    let err = Client::handshake(&old, HANDSHAKE_TIMEOUT).err().expect("no handshake");
    assert_eq!(err, "unknown method `identity`; call `help`");
    std::fs::remove_file(other).ok();
    std::fs::remove_file(old).ok();
}

#[test]
fn a_server_that_never_answers_times_out() {
    crate::table::register_table();
    // Accepts and never replies (wedged), and never accepts (suspended: the kernel's backlog
    // completes the connection).
    let wedged = socket("wedged");
    let listener = Listener::bind(&wedged).expect("bind");
    std::thread::spawn(move || {
        let held: Vec<_> = listener.incoming().flatten().collect();
        drop(held);
    });
    let suspended = socket("suspended");
    let _backlog = Listener::bind(&suspended).expect("bind");
    for path in [&wedged, &suspended] {
        let start = Instant::now();
        assert!(Client::handshake(path, Duration::from_millis(300)).is_err());
        let took = start.elapsed();
        // The floor proves the deadline is honored; the ceiling only proves the call returns
        // (a loaded CI runner can overshoot a 300 ms deadline by seconds).
        assert!(took >= Duration::from_millis(250) && took < Duration::from_secs(30), "{took:?}");
    }
    std::fs::remove_file(wedged).ok();
    std::fs::remove_file(suspended).ok();
}
