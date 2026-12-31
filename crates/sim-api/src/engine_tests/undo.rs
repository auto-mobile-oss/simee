//! `simee-api-engine`'s `undo::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::lease;
    pub(super) use sim_api_engine::undo::*;
    pub(super) use sim_core::platform::Platform;
    pub(super) use std::cell::{Cell, RefCell};
    pub(super) use std::collections::BTreeMap;
    pub(super) use std::sync::atomic::{AtomicU64, Ordering};
    pub(super) use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
    pub(super) use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
    pub(super) use std::time::{Duration, Instant};
}
use of_source::*;

use sim_core::platform::Platform::{Android, Ios};

use crate::lease::{act_in_test, acting, holder, table_test_acquire};

// Ids of their own: the lease table is the process's.

const LATE: fn() -> Instant = || Instant::now() + Duration::from_secs(30);

#[test]
fn an_undo_that_hangs_gives_the_device_up_and_touches_it_no_more() {
    TEST_HOLD.set(Some(Duration::from_millis(300)));
    let (go_on, held) = channel::<()>();
    let (begun, begins) = channel::<()>();
    let hung = start(Android, "undo-hung", move || {
        begun.send(()).expect("the test listens");
        held.recv().expect("let go");
        (still_ours(), refuse(Android, "undo-hung"))
    });
    begins.recv().expect("it runs");
    let ran = Arc::new(Mutex::new(false));
    let theirs = ran.clone();
    let next = start(Android, "undo-hung", move || *lock(&theirs) = true).map_err(drop).expect("its own");
    assert!(refuse(Android, "undo-hung").is_err());
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!((refuse(Android, "undo-hung"), table_test_acquire(Android, "undo-hung")), (Ok(()), Ok(())), "its time is up");
    // Another undo of it doesn't wait for the one that hangs, nor ends with it.
    TEST_HOLD.set(None);
    let again = hold(Android, "undo-hung").map_err(drop).expect("free");
    go_on.send(()).expect("it waits");
    let (ours, mine) = hung.map_err(drop).expect("free").wait(LATE()).expect("done");
    assert!(ours.is_err_and(|e| e.contains("may still be shutting down")) && mine.is_err());
    assert_eq!((next.wait(LATE()), *lock(&ran)), (None, false), "a step after it doesn't run");
    assert!(refuse(Android, "undo-hung").is_err());
    drop(again);
    assert_eq!(refuse(Android, "undo-hung"), Ok(()));
}

#[test]
fn a_cancel_during_the_wait_for_a_step_shortens_it() {
    TEST_LIMIT.set(Some(Duration::from_millis(200)));
    let (go_on, held) = channel::<()>();
    let _call = in_call();
    let step = start(Ios, "undo-shortened", move || held.recv().is_ok()).map_err(drop).expect("free");
    // Asked first as the wait begins, when the call isn't canceled yet.
    let asked = Cell::new(0);
    let canceled = move || {
        asked.set(asked.get() + 1);
        asked.get() > 4
    };
    let since = Instant::now();
    crate::with_call_hooks(crate::CallHooks { canceled: Box::new(canceled), progress: Box::new(|_| {}) }, || {
        let by = answer_by(Ios);
        assert!(by > since + Duration::from_secs(60), "not canceled yet");
        assert_eq!(step.wait(by), None);
    });
    assert!(since.elapsed() < Duration::from_secs(30), "{:?}", since.elapsed());
    assert!(refuse(Ios, "undo-shortened").is_err(), "it goes on");
    go_on.send(()).expect("it waits");
}

#[test]
fn an_undos_end_that_cannot_be_written_is_written_later() {
    let dir = sim_core::scratch::Scratch::new("simee-undo-end");
    lease::use_table_in_test(Some(Box::leak(Box::new(sim_core::device_lease_store::Store::new(dir.to_path_buf())))));
    let undo = hold(Android, "undo-end").map_err(drop).expect("free");
    let (table, aside) = (dir.join("leases.json"), dir.join("aside"));
    // Nothing can read or write the table for a moment.
    std::fs::rename(&table, &aside).expect("aside");
    std::fs::create_dir(&table).expect("in its place");
    drop(undo);
    std::fs::remove_dir(&table).expect("gone");
    std::fs::rename(&aside, &table).expect("back");
    assert!(refuse(Android, "undo-end").is_err(), "it still says so");
    let late = LATE();
    while refuse(Android, "undo-end").is_err() {
        assert!(Instant::now() < late, "never ended");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_device_being_undone_is_the_undos_alone() {
    let free = |id: &str| table_test_acquire(Android, id).is_ok() && refuse(Android, id).is_ok();
    let undo = hold(Android, "undo-free").map_err(drop).expect("free");
    assert!(!free("undo-free"));
    drop(undo);
    assert!(free("undo-free"));
    // Another owner's: left to it, whatever case an iOS UDID is written in.
    act_in_test("acquire", "undo-ios", "b");
    assert_eq!(hold(Ios, "UNDO-IOS").map(drop), Err("`b` holds its lease".to_owned()));
    // The caller's own, named on the call or on the one it is inside of: its lease stays, and gives it nothing.
    let _outer = acting(None, Some("b"));
    let _inner = acting(None, None);
    let undo = hold(Ios, "undo-ios").map_err(drop).expect("its own");
    assert_eq!(holder("undo-ios").as_deref(), Some("b"));
    assert!(refuse(Ios, "undo-IOS").is_err_and(|e| e.ends_with("try again in a few seconds")));
    // Given up meanwhile, the device is still the undo's.
    act_in_test("release", "undo-ios", "b");
    assert!(table_test_acquire(Ios, "undo-ios").is_err());
    drop(undo);
    assert!(table_test_acquire(Ios, "undo-ios").is_ok());
}

#[test]
fn a_device_stays_held_between_the_steps_of_a_call_and_until_the_last_is_over() {
    let (go_on, held) = channel::<()>();
    let (begun, begins) = channel::<()>();
    let log = Arc::new(Mutex::new(Vec::new()));
    let busy = || refuse(Android, "undo-steps").is_err();
    let call = in_call();
    let quick = start(Android, "undo-steps", || refuse(Android, "undo-steps")).map_err(drop).expect("free");
    assert_eq!(quick.wait(LATE()), Some(Ok(())), "its own thread may");
    assert!(busy(), "the call may have more to undo");
    let first = log.clone();
    let slow = start(Android, "undo-steps", move || {
        begun.send(()).expect("the test listens");
        held.recv().expect("let go");
        lock(&first).push("first");
    });
    assert!(slow.map_err(drop).expect("its own").wait(Instant::now() + Duration::from_millis(50)).is_none());
    begins.recv().expect("it runs");
    let second = log.clone();
    let last = start(Android, "undo-steps", move || {
        lock(&second).push("second");
        STEPS.with(|s| s.borrow().last().map(|h| Arc::strong_count(&h.0)))
    });
    let last = last.map_err(drop).expect("its own");
    drop(call);
    assert!(busy() && lock(&log).is_empty(), "the call has answered, and its undo goes on");
    go_on.send(()).expect("it waits");
    // Its own and its thread's: the step before it had let go of the device before this one began.
    assert_eq!(last.wait(LATE()), Some(Some(2)));
    assert_eq!(*lock(&log), ["first", "second"]);
    assert!(!busy());
}

#[test]
fn the_steps_of_a_call_share_its_time() {
    let _call = in_call();
    let first = until();
    std::thread::sleep(Duration::from_millis(5));
    let _nested = in_call();
    assert_eq!(until(), first);
    assert!(LIMIT + Duration::from_secs(2) <= crate::DRAIN, "a server that shuts down waits for it");
}

/// A retry of the canceled call by the owner of the lease (#6042): admitted by its lease alone, it would
/// boot a device the undo then shuts down.
#[test]
fn a_retry_by_the_leases_holder_is_refused_until_the_undo_is_over() {
    use serde_json::json;
    act_in_test("acquire", "undo-retry", "me");
    let mut s = crate::session::Session::default();
    let p = json!({"device": "undo-retry", "platform": "android", "owner": "me"});
    let call = |s: &mut crate::session::Session, method: &str| {
        let _ = crate::table::call(s, method, &p).map_err(|e| assert!(!e.contains("canceled call"), "{method}: {e}"));
    };
    let refused = |s: &mut crate::session::Session, method: &str| {
        let e = crate::table::call(s, method, &p).expect_err(method);
        assert!(e.starts_with("device_undoing: undo-retry is being shut down after a canceled call"), "{method}: {e}");
        let mut line = Vec::new();
        crate::respond_warning(&json!(1), &Err(e), None, None, Some("undo-retry"), &mut line);
        let response: serde_json::Value = serde_json::from_slice(&line).expect("a response line");
        let detail = json!({"code": "device_undoing", "class": "device", "retryable": true, "retry_after_ms": 2000,
            "same_device": true, "device": "undo-retry"});
        assert_eq!(response["error_detail"], detail, "{method}");
    };
    let undo = {
        let _me = acting(None, Some("me"));
        hold(Android, "undo-retry").map_err(drop).expect("its own")
    };
    for method in ["boot", "shutdown", "delete"] {
        refused(&mut s, method);
    }
    drop(undo);
    call(&mut s, "boot");
    act_in_test("release", "undo-retry", "me");
}
