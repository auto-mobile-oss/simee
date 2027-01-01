//! `session_watch` (#5461): what a client holding a cursor is told of the sessions, and when.

use std::time::{Duration, Instant};

use sim_core::broker::incident::{Detection, Open, RecoveryPolicy};
use sim_core::broker::incident_store::{DIR, IncidentDir};

use super::super::feed::watch;
use super::*;

fn read(t: &mut Fake, dir: &Path, p: Value) -> Value {
    watch(t, &Store::new(dir), &p, &mut || false).expect("watches")
}

fn events(answer: &Value) -> Vec<(String, String, Value)> {
    let text = |v: &Value| v.as_str().expect("text").to_owned();
    answer["events"].as_array().expect("events").iter().map(|e| (text(&e["event"]), text(&e["session"]), e["reason"].clone())).collect()
}

fn id(opened: &Value) -> String {
    opened["session"].as_str().expect("session").to_owned()
}

#[test]
fn a_client_is_told_each_event_once_also_by_a_new_process() {
    let dir = state_dir("feed");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Booted")]);
    let start = read(&mut t, &dir, json!({}));
    assert_eq!(start["events"], json!([]));
    let mut p = want();
    p["label"] = json!("ci-1");
    let (one, two) = (t.open(&dir, &p).expect("opens"), t.open(&dir, &want()).expect("opens"));
    close(&mut t, &dir, &json!({"session": id(&one)}), 2_000).expect("closes");
    // The other's time is up, which any call finds.
    list(&mut t, &dir, &json!({}), 1_000 + IDLE_MS).expect("lists");

    let mut after = Fake::new(&[]);
    let got = read(&mut after, &dir, json!({"cursor": start["cursor"]}));
    let of = |event: &str, s: &Value, why: Value| (event.to_owned(), id(s), why);
    assert_eq!(
        events(&got),
        [
            of("opened", &one, Value::Null),
            of("opened", &two, Value::Null),
            of("closed", &one, json!("session_close")),
            of("lapsed", &two, json!("idle_timeout")),
        ]
    );
    let closed = &got["events"][2];
    assert_eq!((&closed["device"], &closed["label"], &closed["clean"]), (&one["device"], &json!("ci-1"), &json!(true)));
    assert!(closed["at_ms"].as_u64() > got["events"][1]["at_ms"].as_u64());
    assert!(events(&read(&mut after, &dir, json!({"cursor": got["cursor"]}))).is_empty());
    let only = read(&mut after, &dir, json!({"cursor": start["cursor"], "session": id(&two)}));
    assert_eq!(events(&only).len(), 2);
    let unknown = watch(&mut after, &Store::new(&dir), &json!({"session": "nope"}), &mut || false).expect_err("unknown");
    assert!(unknown.starts_with("session_not_found:"), "{unknown}");
    assert!(watch(&mut after, &Store::new(&dir), &json!({"cursor": "p1|7|"}), &mut || false).is_err());
}

#[test]
fn a_waiting_call_answers_within_a_second_of_the_release() {
    let dir = state_dir("feed-wait");
    let mut t = Fake::new(&[("a", "Booted")]);
    t.open(&dir, &want()).expect("opens");
    let cursor = read(&mut t, &dir, json!({}))["cursor"].clone();
    let waited = std::thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            let got = read(&mut Fake::new(&[]), &dir, json!({"cursor": cursor, "wait_ms": 60_000}));
            (events(&got)[0].0.clone(), Instant::now())
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(!waiting.is_finished());
        list(&mut t, &dir, &json!({}), 1_000 + IDLE_MS).expect("lists");
        let released = Instant::now();
        let (event, at) = waiting.join().expect("joins");
        assert_eq!(event, "lapsed");
        at.saturating_duration_since(released)
    });
    assert!(waited < Duration::from_secs(1), "{waited:?}");
}

/// The incident an emulator that exited by itself leaves.
fn incident(dir: &Path, device: &str, at: u64) {
    let open = Open {
        device: device.into(),
        avd_name: None,
        detection: Detection::DiscoveryMiss,
        process_exit: None,
        output_tail: None,
        output_unavailable: None,
        last_adb_state: None,
        last_frame: None,
        session: None,
        policy: RecoveryPolicy { on_loss: false, max_attempts: 0 },
        runtime: None,
    };
    IncidentDir::new(dir.join(DIR)).open(open, None, at).expect("opens");
}

#[test]
fn a_device_that_exits_ends_its_session_and_one_that_was_shut_down_does_not() {
    let dir = state_dir("feed-lost");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Booted")]);
    incident(&dir, "a", 10);
    let (one, two) = (t.open(&dir, &want()).expect("opens"), t.open(&dir, &want()).expect("opens"));
    let cursor = read(&mut t, &dir, json!({}))["cursor"].clone();
    let look = |t: &mut Fake| {
        let mut first = true;
        let p = json!({"cursor": cursor});
        watch(t, &Store::new(&dir), &p, &mut || std::mem::take(&mut first)).expect("watches")
    };
    for device in ["a", "b"] {
        t.devices.insert(device.into(), "Shutdown");
    }
    assert!(events(&look(&mut t)).is_empty(), "both were shut down: the incident is from before the session");
    incident(&dir, one["device"].as_str().expect("device"), 5_000);
    let got = look(&mut t);
    assert_eq!(events(&got), [("device_lost".to_owned(), id(&one), json!("device_lost"))]);
    assert_eq!(got["events"][0]["reset_reason"], "device_gone");
    // A server that starts later still tells it, and a deleted device is lost too.
    t.devices.remove(two["device"].as_str().expect("device"));
    let mut after = Fake::new(&[]);
    after.devices = t.devices.clone();
    list(&mut after, &dir, &json!({}), 6_000).expect("recovers");
    assert_eq!(events(&look(&mut after)).len(), 2);
}

#[test]
fn a_call_that_finds_its_device_gone_ends_the_session() {
    let dir = state_dir("feed-call-lost");
    let mut t = Fake::new(&[("a", "Booted")]);
    let opened = t.open(&dir, &want()).expect("opens");
    let store = Store::new(&dir);
    let state = || store.read().expect("reads")[0].state;
    let lost = "device_lost: emulator-5554 exited during tap: broken pipe";
    look_after(&mut t, &store, lost);
    assert_eq!(state(), State::Open, "the device is there: it was another failure");
    t.devices.insert("a".into(), "Shutdown");
    look_after(&mut t, &store, "device_not_booted: a isn't running; boot it first");
    assert_eq!(state(), State::Open, "somebody shut it down: it may boot again");
    incident(&dir, "a", 5_000);
    look_after(&mut t, &store, "bad_request: `x` is off the screen");
    assert_eq!(state(), State::Open, "that says nothing of the device");
    look_after(&mut t, &store, lost);
    let ended = store.read().expect("reads").remove(0);
    assert_eq!((ended.session, ended.state, ended.close_reason.as_deref()), (id(&opened), State::Failed, Some("device_lost")));
}

#[test]
fn a_lease_the_table_lost_is_recovered_and_said() {
    let dir = state_dir("feed-recovered");
    let mut t = Fake::new(&[("a", "Booted")]);
    let opened = t.open(&dir, &want()).expect("opens");
    let cursor = read(&mut t, &dir, json!({}))["cursor"].clone();
    t.leases.clear();
    list(&mut t, &dir, &json!({}), 1_500).expect("recovers");
    list(&mut t, &dir, &json!({}), 1_600).expect("nothing to do");
    assert_eq!(events(&read(&mut t, &dir, json!({"cursor": cursor}))), [("recovered".to_owned(), id(&opened), Value::Null)]);
}

#[test]
fn a_cursor_older_than_the_kept_sessions_says_so() {
    let dir = state_dir("feed-old");
    let got = read(&mut Fake::new(&[]), &dir, json!({"cursor": "s1|1000", "wait_ms": 60_000}));
    assert_eq!(got["missed_possible"], true);
    assert!(read(&mut Fake::new(&[]), &dir, json!({"cursor": got["cursor"]})).get("missed_possible").is_none());
}
