//! `session_open`'s `request_id` (#5478): a retry gets the session the first call opened.

use super::super::request::{Request, Underway};
use super::*;

const ID: &str = "3f2b8c1e-7a4d-4e9b-9c61-5d0a8e7f2b34";

fn asked(extra: Value) -> Value {
    let mut p = want();
    p["request_id"] = json!(ID);
    for (k, v) in extra.as_object().expect("an object") {
        p[k] = v.clone();
    }
    p
}

fn code(result: Result<Value, String>) -> String {
    result.expect_err("refused").split(':').next().unwrap_or_default().to_owned()
}

#[test]
fn a_retry_returns_the_session_the_first_open_made_also_after_a_restart() {
    let dir = state_dir("replay");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Booted")]);
    let first = t.open(&dir, &asked(json!({}))).expect("opens");
    let mut again = t.open(&dir, &asked(json!({"label": null}))).expect("replays");
    assert_eq!(again.as_object_mut().expect("object").remove("replayed"), Some(json!(true)));
    assert_eq!(again, first);
    assert_eq!(t.leases.len(), 1, "one device");
    // A new process, whose table lost the lease.
    let mut after = Fake::new(&[("a", "Booted"), ("b", "Booted")]);
    let again = after.open(&dir, &asked(json!({}))).expect("replays");
    assert_eq!((&again["session"], &again["replayed"]), (&first["session"], &json!(true)));
    assert_eq!(after.leases.keys().collect::<Vec<_>>(), [first["device"].as_str().expect("device")], "reattached");
    assert_eq!(Store::new(&dir).read().expect("reads").len(), 1);
    // The id is nowhere: not in the answers, nor in anything the broker keeps.
    let listed = list(&mut after, &dir, &json!({"all": true}), 2_000).expect("lists");
    assert!(![&first, &again, &listed].iter().any(|v| v.to_string().contains(ID)));
    for file in [dir.join("broker/sessions.jsonl"), dir.join("broker/requests").join(request_key())] {
        assert!(!std::fs::read_to_string(&file).expect("reads").contains(ID), "{}", file.display());
    }
}

fn request_key() -> String {
    Request::read(&asked(json!({}))).expect("a good id").expect("an id").key
}

#[test]
fn other_parameters_conflict_and_a_reissue_needs_none() {
    let dir = state_dir("reissue");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Booted")]);
    let reissue = json!({"request_id": ID, "reissue": true});
    assert_eq!(code(t.open(&dir, &reissue)), "session_not_found");
    let first = t.open(&dir, &asked(json!({}))).expect("opens");
    let other = asked(json!({"requirements": {"platform": "android", "os": {"major": 15}}}));
    assert_eq!(code(t.open(&dir, &other)), "request_id_conflict");
    assert_eq!(code(t.open(&dir, &asked(json!({"timeout_s": 5})))), "request_id_conflict");
    let got = t.open(&dir, &reissue).expect("reissues");
    assert_eq!((&got["session"], &got["replayed"]), (&first["session"], &json!(true)));
    assert_eq!(t.leases.len(), 1);
    // Another id is another session.
    let mut p = asked(json!({}));
    p["request_id"] = json!("K7QX2MZP4RWTA6YHN3BVCJ5DGE");
    assert_ne!(t.open(&dir, &p).expect("opens")["session"], first["session"]);
}

#[test]
fn a_guessable_id_is_refused_before_a_device_is_taken_and_not_repeated() {
    let dir = state_dir("weak-id");
    let mut t = Fake::new(&[("a", "Booted")]);
    let err = t.open(&dir, &asked(json!({"request_id": "nightly-run-7"}))).expect_err("weak");
    assert!(err.starts_with("invalid_request_id:") && !err.contains("nightly"), "{err}");
    let mut p = want();
    p["reissue"] = json!(true);
    assert_eq!(code(t.open(&dir, &p)), "invalid_requirement");
    assert!(t.calls.is_empty());
}

#[test]
fn a_replay_keeps_the_session_and_one_that_ended_is_not_handed_out() {
    let dir = state_dir("replay-ended");
    let mut t = Fake::new(&[("a", "Booted")]);
    let first = t.open(&dir, &asked(json!({}))).expect("opens");
    // The retry is its client's: the idle window starts again.
    t.clock.set(1_000 + IDLE_MS - 1);
    t.open(&dir, &asked(json!({}))).expect("replays");
    t.clock.set(1_000 + 2 * IDLE_MS - 2);
    t.open(&dir, &asked(json!({}))).expect("replays");
    t.clock.set(1_000 + 4 * IDLE_MS);
    let err = t.open(&dir, &asked(json!({}))).expect_err("over");
    assert!(err.starts_with("session_ended:") && err.contains("idle_timeout"), "{err}");
    assert!(t.leases.is_empty(), "nothing was opened");
    let seen = status(&mut t, &dir, &json!({"request_id": ID}), 1_000 + 4 * IDLE_MS).expect("its receipt");
    assert_eq!((&seen["session"], &seen["close_reason"]), (&first["session"], &json!("idle_timeout")));
}

/// A refused open took nothing, so the same id may try again.
#[test]
fn an_open_that_failed_can_be_tried_again_with_its_id() {
    let dir = state_dir("retry-failed");
    let mut t = Fake::new(&[("a", "Booted")]);
    t.leases.insert("a".into(), "someone".into());
    let p = asked(json!({"create": "never"}));
    assert_eq!(code(t.open(&dir, &p)), "device_cap");
    t.leases.clear();
    let opened = t.open(&dir, &p).expect("opens");
    assert!(opened.get("replayed").is_none(), "{opened}");
}

#[test]
fn a_retry_waits_for_the_open_under_way_and_gets_its_outcome() {
    let dir = state_dir("underway");
    let request = Request::read(&asked(json!({}))).expect("a good id").expect("an id");
    let hour = |clock| Deadline { clock, at_ms: 3_600_000, limit_s: 3_600 };
    // A retry that says when it is waiting: an open asks whether it was canceled each time it finds the open ahead still under way, and
    // on a busy host a thread only just started may not have come that far after any pause (#6316).
    let retry = |p: Value| {
        let dir = dir.to_path_buf();
        let (says, waits) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let canceled = move || {
                let _ = says.send(());
                false
            };
            let hooks = crate::CallHooks { canceled: Box::new(canceled), progress: Box::new(|_| {}) };
            crate::with_call_hooks(hooks, || Fake::new(&[("a", "Booted")]).open(&dir, &p))
        });
        waits.recv_timeout(std::time::Duration::from_secs(60)).expect("it waits for the open under way");
        thread
    };
    let while_held = |end: &dyn Fn(Underway)| {
        let first = Underway::take(&dir, &request, &hour(&|| 0)).expect("takes");
        let mut t = Fake::new(&[]);
        assert_eq!(status(&mut t, &dir, &json!({"request_id": ID}), 0).expect("reads"), json!({"state": "opening"}));
        let waiting = [retry(asked(json!({}))), retry(asked(json!({"timeout_s": 5})))];
        assert!(waiting.iter().all(|w| !w.is_finished()), "both wait");
        end(first);
        waiting.map(|w| w.join().expect("joins"))
    };
    // It fails: so do those that waited, the one with other parameters as a conflict.
    let [same, other] = while_held(&|first| first.over(&Err("device_cap: every matching device is held".into())));
    assert_eq!((code(same), code(other)), ("device_cap".into(), "request_id_conflict".into()));
    assert!(Store::new(&dir).read().expect("reads").is_empty());
    // It is canceled, its client's connection lost: the retry on a new one opens the session.
    let canceled = |first: Underway| {
        let hooks = crate::CallHooks { canceled: Box::new(|| true), progress: Box::new(|_| {}) };
        crate::with_call_hooks(hooks, || first.over(&Err("not_ready: canceled".into())));
    };
    {
        let first = Underway::take(&dir, &request, &hour(&|| 0)).expect("takes");
        let waiting = retry(asked(json!({})));
        canceled(first);
        let opened = waiting.join().expect("joins").expect("opens for itself");
        assert!(opened.get("replayed").is_none(), "{opened}");
        std::fs::remove_dir_all(dir.join("broker")).expect("a clean start");
    }
    // Its process dies: one of those that waited opens the session, and the other sees that one.
    let results = while_held(&|first| drop(first));
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1, "{results:?}");
    assert_eq!(Store::new(&dir).read().expect("reads").len(), 1);

    // No longer than its own deadline.
    let dir = state_dir("underway-late");
    let _first = Underway::take(&dir, &request, &hour(&|| 0)).expect("takes");
    assert_eq!(
        Underway::take(&dir, &request, &Deadline { clock: &|| 5_000, at_ms: 5_000, limit_s: 5 }).err().map(|e| code(Err(e))),
        Some("not_ready".into())
    );
}

#[test]
fn session_status_reads_one_session_by_either_id() {
    let dir = state_dir("status");
    let mut t = Fake::new(&[("a", "Booted")]);
    let opened = t.open(&dir, &asked(json!({}))).expect("opens");
    let mut read = |p: Value| status(&mut t, &dir, &p, 1_500);
    assert_eq!(read(json!({"session": opened["session"]})).expect("by id"), opened);
    assert_eq!(read(json!({"request_id": ID})).expect("by request"), opened);
    assert_eq!(code(read(json!({"session": "ses_nope"}))), "session_not_found");
    assert_eq!(code(read(json!({"request_id": "K7QX2MZP4RWTA6YHN3BVCJ5DGE"}))), "session_not_found");
    for neither in [json!({}), json!({"session": "s", "request_id": ID})] {
        assert!(read(neither).expect_err("one of them").starts_with("give one of"));
    }
}

/// The folder and what it captures are the first open's: a retry starts nothing again.
#[test]
fn a_replay_starts_no_second_capture() {
    let dir = state_dir("replay-artifacts");
    let mut t = Fake::new(&[("a", "Booted")]);
    let p = asked(json!({"artifacts": {"dir": dir.join("art"), "capture": ["crashes"]}}));
    let first = t.open(&dir, &p).expect("opens");
    let looked = t.called("failures_watch").len();
    let again = t.open(&dir, &p).expect("replays");
    assert_eq!((&again["artifacts"], t.called("failures_watch").len()), (&first["artifacts"], looked));
}
