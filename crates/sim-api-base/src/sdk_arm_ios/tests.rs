//! Arming against a temporary directory standing in for an app's data container; a fake SDK dials
//! the port the file names as the app would.

#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use sim_core::hostfs::MetadataExt;
use sim_core::scratch::Scratch;

use super::*;

const APP: &str = "com.example.app";

fn golden(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../sim-ui/testdata/sdk").join(name);
    serde_json::from_str(std::fs::read_to_string(path).unwrap().trim_end()).unwrap()
}

fn hello(port: u16, bundle: &str, token: &str) -> Value {
    let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut hello = golden("msg-hello.jsonl");
    hello["token"] = json!(token);
    hello["bundle_id"] = json!(bundle);
    writeln!(&stream, "{hello}").unwrap();
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn on_disk(container: &Path) -> ChannelFile {
    ChannelFile::parse(&std::fs::read_to_string(container.join(FILE)).unwrap()).unwrap()
}

#[test]
fn sdk_arm_ios_writes_the_channel_file_0600_shaped_like_the_golden() {
    let dir = Scratch::short("sai-file");
    let udid = "AAAA-file";
    let file = arm(udid, APP, &dir).unwrap();
    let path = dir.join(FILE);
    assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    let disk: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let want = golden("channel-file.json");
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&disk), keys(&want));
    assert_eq!(disk["v"], want["v"]);
    assert_eq!(disk["device"], json!(udid));
    assert_eq!(disk["token"].as_str().unwrap().len(), want["token"].as_str().unwrap().len());
    assert_eq!(on_disk(&dir), file);
    assert_eq!(file.endpoints.len(), 1);
    assert_eq!(file.endpoints[0].host, "127.0.0.1");
    assert_ne!(file.endpoints[0].port, 0);
    // No temporary file is left behind.
    assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    disarm(udid, APP, &dir).unwrap();
}

#[test]
fn sdk_arm_ios_gives_a_fake_sdk_welcome_with_the_files_token() {
    let dir = Scratch::short("sai-welcome");
    let udid = "AAAA-welcome";
    let file = arm(udid, APP, &dir).unwrap();
    let port = file.endpoints[0].port;
    let welcome = hello(port, APP, &file.token);
    assert_eq!(welcome["t"], "welcome", "{welcome}");
    assert_eq!(welcome["device"], json!(udid));
    assert_eq!(hello(port, APP, &"0".repeat(64))["t"], "refused");
    disarm(udid, APP, &dir).unwrap();
}

#[test]
fn sdk_arm_ios_disarm_removes_the_file_and_the_listener() {
    let dir = Scratch::short("sai-disarm");
    let udid = "AAAA-disarm";
    let file = arm(udid, APP, &dir).unwrap();
    let port = file.endpoints[0].port;
    disarm(udid, APP, &dir).unwrap();
    assert!(!dir.join(FILE).exists());
    assert!(!bridges().contains_key(udid));
    // Another test may be given the port next, and a program another test is starting can hold the
    // closed socket for a moment (#4740), so it may take a few tries to be refused.
    let refused = (0..200).any(|_| {
        let refused = TcpStream::connect(("127.0.0.1", port)).is_err();
        if !refused {
            std::thread::sleep(Duration::from_millis(50));
        }
        refused
    });
    assert!(refused, "the listener goes with the last app");
    // Twice is not an error.
    disarm(udid, APP, &dir).unwrap();
}

#[test]
fn sdk_arm_ios_rearming_gives_a_new_token_and_refuses_the_old_one() {
    let dir = Scratch::short("sai-rearm");
    let udid = "AAAA-rearm";
    let first = arm(udid, APP, &dir).unwrap();
    let second = arm(udid, APP, &dir).unwrap();
    assert_ne!(first.token, second.token);
    assert_eq!(on_disk(&dir).token, second.token);
    assert_eq!(first.endpoints, second.endpoints, "the listener stays");
    let port = second.endpoints[0].port;
    assert_eq!(hello(port, APP, &first.token)["t"], "refused");
    assert_eq!(hello(port, APP, &second.token)["t"], "welcome");
    disarm(udid, APP, &dir).unwrap();
}

#[test]
fn sdk_arm_ios_shares_one_listener_between_apps_and_keeps_it_until_the_last_goes() {
    let (one, two) = (Scratch::short("sai-one"), Scratch::short("sai-two"));
    let udid = "AAAA-two";
    let a = arm(udid, APP, &one).unwrap();
    let b = arm(udid, "com.example.other", &two).unwrap();
    assert_eq!(a.endpoints, b.endpoints);
    assert_ne!(a.token, b.token);
    disarm(udid, APP, &one).unwrap();
    assert_eq!(hello(b.endpoints[0].port, "com.example.other", &b.token)["t"], "welcome");
    assert_eq!(hello(a.endpoints[0].port, APP, &a.token)["t"], "refused");
    disarm(udid, "com.example.other", &two).unwrap();
}

#[test]
fn sdk_arm_ios_without_a_container_changes_nothing() {
    let dir = Scratch::short("sai-missing");
    let udid = "AAAA-missing";
    let err = arm(udid, APP, &dir.join("gone")).unwrap_err();
    assert!(err.contains("no data container"), "{err}");
    assert!(arm(udid, "", &dir).is_err());
    assert!(!bridges().contains_key(udid));
}
