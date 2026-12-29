use std::sync::mpsc;

use super::*;
use crate::Role;
use crate::ios_ax::{Window, WindowKind};

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn tap() -> Cause {
    Cause::simee("tap")
}

fn touches() -> Cause {
    Cause::accessibility(4002, Some("TouchEventsCompleted".into()), Some(42))
}

#[test]
fn nothing_is_due_without_a_trigger() {
    let d = Debounce::default();
    assert!(!d.pending());
    assert_eq!(d.due(Settle::Quiet), None);
    assert_eq!(d.due(Settle::Actions), None);
}

#[test]
fn a_quiet_read_waits_until_triggers_stop() {
    let t0 = Instant::now();
    let mut d = Debounce::default();
    d.trigger(t0, tap());
    assert_eq!(d.due(Settle::Quiet), Some(t0 + ms(300)));
    // Each trigger pushes the read back to 300 ms after it...
    d.trigger(t0 + ms(200), touches());
    assert_eq!(d.due(Settle::Quiet), Some(t0 + ms(500)));
    // ...but never past 2 s after the first.
    for i in 1..=20 {
        d.trigger(t0 + ms(200 * i), touches());
    }
    assert_eq!(d.due(Settle::Quiet), Some(t0 + ms(2000)));
}

#[test]
fn settled_by_actions_reads_without_the_quiet_wait() {
    let t0 = Instant::now();
    let mut d = Debounce::default();
    d.trigger(t0, tap());
    d.trigger(t0 + ms(1), touches());
    assert_eq!(d.due(Settle::Actions), Some(t0 + ms(5)));
}

#[test]
fn reads_start_at_most_every_interval() {
    let t0 = Instant::now();
    let mut d = Debounce::default();
    d.base(t0, 1, 1);
    d.trigger(t0 + ms(10), tap());
    assert_eq!(d.due(Settle::Actions), Some(t0 + ms(250)));
    // A trigger long after the last read waits only the quick delay.
    let mut d = Debounce::default();
    d.base(t0, 1, 1);
    d.trigger(t0 + ms(1000), tap());
    assert_eq!(d.due(Settle::Actions), Some(t0 + ms(1005)));
}

#[test]
fn an_unchanged_structure_opens_the_animation_window() {
    let t0 = Instant::now();
    let mut d = Debounce::default();
    d.base(t0, 1, 10);
    d.trigger(t0 + ms(300), tap());
    d.begin_read(t0 + ms(305));
    // Boxes moved, nothing else did: a change, not a structural one, and an animation.
    let (outcome, causes) = d.end_read(t0 + ms(320), 1, 11);
    assert_eq!(outcome, Outcome::Changed { structural: false });
    assert_eq!(causes.causes, vec![CauseCount { cause: tap(), count: 1 }]);
    d.trigger(t0 + ms(330), touches());
    // The interval says 555 ms; the window ends at 420 ms; a later window wins over the interval.
    assert_eq!(d.due(Settle::Actions), Some(t0 + ms(555)));
    d.begin_read(t0 + ms(555));
    assert_eq!(d.end_read(t0 + ms(600), 1, 11).0, Outcome::Same);
    d.trigger(t0 + ms(601), touches());
    d.begin_read(t0 + ms(900));
    // The animation window outlasts the interval here.
    let (outcome, _) = d.end_read(t0 + ms(1200), 1, 11);
    assert_eq!(outcome, Outcome::Same);
    d.trigger(t0 + ms(1201), touches());
    assert_eq!(d.due(Settle::Actions), Some(t0 + ms(1300)));
}

#[test]
fn a_structural_change_closes_the_window_and_says_so() {
    let t0 = Instant::now();
    let mut d = Debounce::default();
    d.base(t0, 1, 10);
    d.trigger(t0 + ms(400), tap());
    d.begin_read(t0 + ms(405));
    assert_eq!(d.end_read(t0 + ms(420), 1, 10).0, Outcome::Same);
    d.trigger(t0 + ms(430), touches());
    d.begin_read(t0 + ms(655));
    let (outcome, causes) = d.end_read(t0 + ms(670), 2, 20);
    assert_eq!(outcome, Outcome::Changed { structural: true });
    // Only the causes of the read that found it: the tap's read found nothing.
    assert_eq!(causes.causes, vec![CauseCount { cause: touches(), count: 1 }]);
    d.trigger(t0 + ms(1000), tap());
    assert_eq!(d.due(Settle::Actions), Some(t0 + ms(1005)));
}

#[test]
fn triggers_during_a_read_wait_for_the_next() {
    let t0 = Instant::now();
    let mut d = Debounce::default();
    d.trigger(t0, tap());
    d.begin_read(t0 + ms(300));
    assert!(!d.pending());
    d.trigger(t0 + ms(310), touches());
    let (_, causes) = d.end_read(t0 + ms(330), 2, 2);
    assert_eq!(causes.causes.len(), 1);
    assert!(d.pending());
    d.begin_read(t0 + ms(640));
    let (_, causes) = d.end_read(t0 + ms(650), 3, 3);
    assert_eq!(causes.causes, vec![CauseCount { cause: touches(), count: 1 }]);
}

#[test]
fn causes_merge_by_value_in_first_seen_order_and_cap() {
    let mut c = Causes::default();
    c.add(touches());
    c.add(tap());
    c.add(touches());
    c.add(Cause::accessibility(4002, Some("TouchEventsCompleted".into()), Some(43)));
    assert_eq!(c.causes.iter().map(|c| c.count).collect::<Vec<_>>(), vec![2, 1, 1]);
    assert_eq!(c.causes[1].cause, tap());
    for i in 0..30 {
        c.add(Cause::accessibility(1001, None, Some(i)));
    }
    assert_eq!(c.causes.len(), Causes::MAX);
    assert_eq!(c.dropped, 30 - (Causes::MAX as u32 - 3));
    let mut other = Causes::default();
    other.add(tap());
    other.add(tap());
    c.merge(other);
    assert_eq!(c.causes[1].count, 3);
}

#[test]
fn causes_serialize_with_their_source_and_count() {
    let mut c = Causes::default();
    c.add(tap());
    c.add(touches());
    c.add(Cause::accessibility(1021, None, None));
    assert_eq!(
        serde_json::to_value(&c).expect("json"),
        json!({"causes": [
            {"source": "simee", "method": "tap", "count": 1},
            {"source": "accessibility", "notification": 4002, "name": "event", "event": "TouchEventsCompleted", "pid": 42, "count": 1},
            {"source": "accessibility", "notification": 1021, "name": "app_switched", "count": 1},
        ]})
    );
}

#[test]
fn every_watched_notification_has_a_name_and_1025_isnt_watched() {
    for n in IOS_NOTIFICATIONS {
        assert_ne!(notification_name(n), "other", "{n}");
    }
    assert!(!IOS_NOTIFICATIONS.contains(&1025));
}

fn window(label: &str, bounds: crate::Bounds, ax: &str) -> Window {
    let mut root = A11yNode::new(Role::Group);
    let mut b = A11yNode::new(Role::Button);
    b.label = Some(label.into());
    b.bounds = Some(bounds);
    b.native.insert("ax_id".into(), json!(ax));
    b.native.insert("key".into(), json!("k"));
    root.children.push(b);
    Window {
        pid: 9,
        bundle_id: Some("a.b".into()),
        kind: WindowKind::Application,
        class: Some("UIWindow".into()),
        bounds: None,
        focused: true,
        root,
    }
}

fn obs(w: Window) -> Observation {
    Observation {
        windows: vec![w],
        focus: None,
        errors: vec![],
        enabled_app_accessibility: false,
        automation: None,
        voiceover: None,
        helper_ms: 1.0,
        turn: None,
        card_hits: vec![],
        scale: None,
    }
}

#[test]
fn hashes_tell_moves_from_changes_and_ignore_ax_identity() {
    let b = crate::Bounds { x: 0, y: 0, width: 10, height: 10 };
    let moved = crate::Bounds { x: 5, ..b };
    let (s, f) = observation_hashes(&obs(window("OK", b, "{pid=9} {uid=1}")));
    // A rebuilt element (new AX identity) and a slower read hash the same.
    let mut again = obs(window("OK", b, "{pid=9} {uid=2}"));
    again.helper_ms = 50.0;
    assert_eq!(observation_hashes(&again), (s, f));
    let (s2, f2) = observation_hashes(&obs(window("OK", moved, "{pid=9} {uid=1}")));
    assert_eq!(s2, s, "a move keeps the structure");
    assert_ne!(f2, f);
    let (s3, f3) = observation_hashes(&obs(window("Cancel", b, "{pid=9} {uid=1}")));
    assert_ne!(s3, s);
    assert_ne!(f3, f);
}

/// SpringBoard's window, then the app's (focused), as the helper lists them.
fn two_processes() -> Observation {
    let b = crate::Bounds { x: 0, y: 0, width: 10, height: 10 };
    let mut sb = window("Clock", b, "{pid=1} {uid=1}");
    sb.pid = 1;
    sb.bundle_id = Some("com.apple.springboard".into());
    sb.kind = WindowKind::System;
    sb.focused = false;
    let mut o = obs(sb);
    o.windows.push(window("OK", b, "{pid=9} {uid=2}"));
    o.focus = crate::ios_ax::focus(&mut o.windows);
    o
}

#[test]
fn a_failed_read_keeps_the_last_good_windows_and_is_no_change() {
    let previous = two_processes();
    assert_eq!(previous.focus.as_ref().map(|f| f.window), Some(1));
    let (s, f) = observation_hashes(&previous);
    let mut d = Debounce::default();
    let t0 = Instant::now();
    d.base(t0, s, f);

    // The app's read failed: the helper lists SpringBoard's window only, and the app in `errors`.
    let mut failed = previous.clone();
    failed.windows.truncate(1);
    failed.focus = None;
    failed.windows[0].focused = false;
    failed.errors.push(crate::ios_ax::ProcessError { pid: 9, bundle_id: Some("a.b".into()), error: "-25218".into() });
    let (fs, ff) = observation_hashes(&failed);
    assert_ne!((fs, ff), (s, f), "unkept, it looks like the window went");

    keep_failed(&previous, &mut failed);
    assert_eq!(failed.windows, previous.windows);
    assert_eq!(failed.focus, previous.focus);
    assert_eq!(failed.errors.len(), 1, "the failure is still said");
    let (fs, ff) = observation_hashes(&failed);
    d.trigger(t0 + ms(300), tap());
    d.begin_read(t0 + ms(300));
    assert_eq!(d.end_read(t0 + ms(400), fs, ff).0, Outcome::Same);

    // The next good read is no change either.
    let good = two_processes();
    let (gs, gf) = observation_hashes(&good);
    d.trigger(t0 + ms(700), tap());
    d.begin_read(t0 + ms(700));
    assert_eq!(d.end_read(t0 + ms(800), gs, gf).0, Outcome::Same);

    // A process that is simply gone (no error) is a change: nothing is kept for it.
    let mut gone = two_processes();
    gone.windows.truncate(1);
    keep_failed(&previous, &mut gone);
    assert_eq!(gone.windows.len(), 1);
    // Nor is anything kept for a failed process that still listed a window.
    let mut partial = two_processes();
    partial.errors.push(crate::ios_ax::ProcessError { pid: 9, bundle_id: None, error: "x".into() });
    keep_failed(&previous, &mut partial);
    assert_eq!(partial.windows.len(), 2);
}

#[test]
fn a_kept_window_goes_back_at_its_own_process_place() {
    let b = crate::Bounds { x: 0, y: 0, width: 10, height: 10 };
    let of = |pid: i32, label: &str| {
        let mut w = window(label, b, "{pid=0} {uid=0}");
        w.pid = pid;
        w.focused = false;
        w
    };
    let pids = |o: &Observation| o.windows.iter().map(|w| w.pid).collect::<Vec<_>>();
    // SpringBoard (pid 1) with one window, the app (pid 9) with two, another app (pid 12) with one.
    let mut previous = obs(of(1, "Clock"));
    previous.windows.extend([of(9, "A"), of(9, "B"), of(12, "C")]);
    // The app's read failed while SpringBoard put up two more windows (an alert, a banner).
    let mut next = obs(of(1, "Clock"));
    next.windows.extend([of(1, "Alert"), of(1, "Banner"), of(12, "C")]);
    next.errors.push(crate::ios_ax::ProcessError { pid: 9, bundle_id: None, error: "-25218".into() });
    keep_failed(&previous, &mut next);
    // At index 1 (its old place) it would split SpringBoard's windows.
    assert_eq!(pids(&next), [1, 1, 1, 9, 9, 12]);
    let labels: Vec<_> = next.windows.iter().map(|w| w.root.children[0].label.clone().unwrap_or_default()).collect();
    assert_eq!(labels, ["Clock", "Alert", "Banner", "A", "B", "C"]);

    // A failed first process goes first; two failed processes keep their order.
    let mut next = obs(of(12, "C"));
    next.errors.push(crate::ios_ax::ProcessError { pid: 1, bundle_id: None, error: "x".into() });
    next.errors.push(crate::ios_ax::ProcessError { pid: 9, bundle_id: None, error: "x".into() });
    keep_failed(&previous, &mut next);
    assert_eq!(pids(&next), [1, 9, 9, 12]);
}

#[test]
fn the_helpers_watch_frames_parse() {
    assert_eq!(
        parse_ios_watch(br#"{"t":"watching","automation":false,"enabled_app_accessibility":true}"#),
        Ok(IosWatchMessage::Watching { automation: false, enabled_app_accessibility: true })
    );
    assert_eq!(
        parse_ios_watch(br#"{"t":"trigger","n":4002,"pid":42,"event":"TouchEventsCompleted","ms":12.5}"#),
        Ok(IosWatchMessage::Trigger(touches()))
    );
    assert_eq!(
        parse_ios_watch(br#"{"t":"trigger","n":1021,"pid":0}"#),
        Ok(IosWatchMessage::Trigger(Cause::accessibility(1021, None, None)))
    );
    assert_eq!(
        parse_ios_watch(br#"{"t":"settle","automation":true,"apps":1,"idle":1,"animations_done":1,"ms":2.6}"#),
        Ok(IosWatchMessage::Settled(Settled { automation: true, apps: 1, idle: 1, animations_done: 1, ms: 3 }))
    );
    assert!(
        parse_ios_watch(br#"{"t":"error","code":"unavailable","message":"AXObserverCreate"}"#)
            .expect_err("refused")
            .contains("AXObserverCreate")
    );
    // A transient UI event (#3048) is passed on whole: `sim_core::ui_events::from_ios` reads it.
    let announced = br#"{"t":"event","type":"announcement","text":"Saved","pid":42,"bundle":"a.b","ms":12.5}"#;
    assert_eq!(parse_ios_watch(announced), Ok(IosWatchMessage::Event(serde_json::from_slice(announced).expect("json"))));
    assert!(parse_ios_watch(br#"{"t":"event"}"#).is_err(), "an event says its type");
    assert!(parse_ios_watch(br#"{"t":"trigger"}"#).is_err());
    assert!(parse_ios_watch(br#"{"t":"later"}"#).is_err());
    assert!(parse_ios_watch(b"x").is_err());
    let req: Value = serde_json::from_slice(&ios_settle_request(Some(7), 900)).expect("json");
    assert_eq!(req, json!({"op": "settle", "springboard": 7, "wait_ms": 900}));
    let req: Value = serde_json::from_slice(&ios_watch_request()).expect("json");
    assert_eq!(req, json!({"op": "watch"}));
}

#[test]
fn pokes_reach_only_the_devices_watchers_while_subscribed() {
    // Device names unique to this test: the registry is the process's.
    let (tx, rx) = mpsc::channel();
    let (other_tx, other_rx) = mpsc::channel();
    let sub = pokes::subscribe("watch-test-A", tx);
    let other = pokes::subscribe("watch-test-B", other_tx);
    assert!(pokes::any());
    assert!(pokes::watched("watch-test-A") && pokes::watched("WATCH-TEST-a"), "an id's case doesn't matter");
    assert!(!pokes::watched("watch-test-C"));
    pokes::poke("watch-test-A", tap());
    assert_eq!(rx.try_recv(), Ok(pokes::Event::Trigger(tap())));
    assert!(other_rx.try_recv().is_err());
    pokes::poke("Watch-Test-A", tap());
    assert_eq!(rx.try_recv(), Ok(pokes::Event::Trigger(tap())));
    drop(sub);
    assert!(!pokes::watched("watch-test-A"));
    pokes::poke("watch-test-A", tap());
    assert!(rx.try_recv().is_err());
    drop(other);
}

#[test]
fn causes_go_on_the_wire_with_their_source_and_count() {
    let mut causes = Causes::default();
    causes.add(Cause::simee("tap"));
    causes.add(Cause::accessibility(1021, None, Some(812)));
    causes.add(Cause::simee("tap"));
    causes.add(Cause::Retry);
    assert_eq!(
        causes.to_wire(),
        vec![
            json!({"source": "simee", "method": "tap", "count": 2}),
            json!({"source": "accessibility", "notification": 1021, "name": "app_switched", "pid": 812, "count": 1}),
            json!({"source": "retry", "count": 1}),
        ]
    );
    let mut many = Causes::default();
    for n in 0..(Causes::MAX as u32 + 3) {
        many.add(Cause::accessibility(n, None, None));
    }
    assert_eq!(many.to_wire().last(), Some(&json!({"source": "more", "count": 3})));
}

#[test]
fn a_failed_read_is_retried_with_backoff_until_it_gives_up_and_a_good_read_resets() {
    let t0 = Instant::now();
    let mut retry = Retry::default();
    retry.after_read(t0, &[]);
    assert_eq!(retry.due(), None, "a good read schedules nothing");
    retry.after_read(t0, &[7]);
    assert_eq!(retry.due(), Some(t0 + Retry::FIRST));
    assert!(!retry.take(t0), "not before it is due");
    assert!(retry.take(t0 + Retry::FIRST));
    assert_eq!(retry.due(), None, "taken once");
    // Backing off: 0.5 s, 1 s, 2 s, 4 s, 4 s...
    let mut at = t0 + Retry::FIRST;
    let mut steps = Vec::new();
    loop {
        retry.after_read(at, &[7]);
        let Some(next) = retry.due() else { break };
        steps.push(next - at);
        assert!(retry.take(next));
        at = next;
    }
    assert_eq!(steps[..4], [Duration::from_secs(1), Duration::from_secs(2), Retry::MAX_STEP, Retry::MAX_STEP]);
    assert!(
        at - t0 >= Retry::GIVE_UP && at - t0 <= Retry::GIVE_UP + Retry::MAX_STEP,
        "the last read is the first past GIVE_UP; gave up {:?} after the first failure",
        at - t0
    );
    // A good read starts it over.
    retry.after_read(at, &[]);
    retry.after_read(at, &[7]);
    assert_eq!(retry.due(), Some(at + Retry::FIRST));
}

#[test]
fn a_process_that_starts_failing_gets_its_own_retry_window() {
    // An app (pid 7) that never answers: its retries give up after GIVE_UP.
    let t0 = Instant::now();
    let mut retry = Retry::default();
    let mut at = t0;
    retry.after_read(at, &[7]);
    while let Some(next) = retry.due() {
        assert!(retry.take(next));
        at = next;
        retry.after_read(at, &[7]);
    }
    assert!(at - t0 >= Retry::GIVE_UP);
    // Still failing, nothing new: no retry.
    let later = at + ms(500);
    retry.after_read(later, &[7]);
    assert_eq!(retry.due(), None, "the same process keeps its spent window");
    // An app launched later (pid 8) fails too: the window starts over for it, from the first step.
    retry.after_read(later, &[7, 8]);
    assert_eq!(retry.due(), Some(later + Retry::FIRST));
    assert!(retry.take(later + Retry::FIRST));
    retry.after_read(later + Retry::FIRST, &[7, 8]);
    assert_eq!(retry.due(), Some(later + Retry::FIRST + ms(1000)), "backing off as before");
    // One of them answering isn't a new failure: the backoff goes on.
    let t = later + Retry::FIRST + ms(1000);
    assert!(retry.take(t));
    retry.after_read(t, &[8]);
    assert_eq!(retry.due(), Some(t + ms(2000)));
}

#[test]
fn a_flapping_process_does_not_restart_the_window() {
    // pid 7 never answers, pid 8 answers every other read: [7,8], [7], [7,8], ... must still give
    // up after GIVE_UP, not read every 0.5-1 s forever.
    let t0 = Instant::now();
    let mut retry = Retry::default();
    let mut at = t0;
    let mut flip = false;
    retry.after_read(at, &[7, 8]);
    while let Some(next) = retry.due() {
        assert!(retry.take(next));
        at = next;
        flip = !flip;
        retry.after_read(at, if flip { &[7] } else { &[7, 8] });
        assert!(at - t0 < Retry::GIVE_UP + Retry::MAX_STEP, "the window was restarted");
    }
    assert!(at - t0 >= Retry::GIVE_UP);
}

#[test]
fn held_causes_go_with_the_next_diff_only_within_the_window() {
    let t0 = Instant::now();
    let one = |c: Cause| {
        let mut causes = Causes::default();
        causes.add(c);
        causes
    };
    let switched = || Cause::accessibility(1021, None, None);
    // A tap's read moved only what the wire leaves out; the next diff, soon after, carries it.
    let mut held = HeldCauses::default();
    held.hold(t0, one(tap()));
    let got = held.take(t0 + ms(400), one(touches()));
    assert_eq!(got.causes.iter().map(|c| c.cause.clone()).collect::<Vec<_>>(), [tap(), touches()]);
    assert_eq!(held.take(t0 + ms(500), Causes::default()), Causes::default(), "taken once");
    // Minutes later, an app_switched diff doesn't carry the tap.
    held.hold(t0, one(tap()));
    held.hold(t0 + HeldCauses::WINDOW, one(touches()));
    let late = held.take(t0 + HeldCauses::WINDOW + ms(1), one(switched()));
    assert_eq!(late.causes.iter().map(|c| c.cause.clone()).collect::<Vec<_>>(), [touches(), switched()], "the tap is past the window");
    held.hold(t0, one(tap()));
    assert_eq!(held.take(t0 + Duration::from_secs(180), one(switched())), one(switched()));
    // A read with no causes holds nothing.
    held.hold(t0, Causes::default());
    assert_eq!(held, HeldCauses::default());
}
