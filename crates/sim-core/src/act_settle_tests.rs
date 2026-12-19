use std::cell::{Cell, RefCell};

use serde_json::{Value, json};

use super::*;

fn node(key: &str, label: &str, children: Vec<Value>) -> Value {
    json!({"key": key, "role": "text", "label": label, "identifier": null, "bounds": {"x": 0, "y": 0, "width": 10, "height": 10},
           "native": {}, "actions": [], "children": children})
}

fn window(id: i64, kind: &str, app: &str, root: Value) -> Value {
    json!({"id": id, "kind": kind, "app": app, "title": null, "bounds": {"x": 0, "y": 0, "width": 720, "height": 1280},
           "display": 0, "layer": 0, "active": true, "focused": true, "pip": false, "hash": "h", "root": root})
}

fn frame(windows: Vec<Value>) -> Value {
    json!({"wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1, "device_uptime_ms": 1, "source": "uiautomation",
           "read_ms": 1, "displays": [], "windows": windows})
}

/// An app screen of one list whose rows are `rows` and whose clock reads `clock`.
fn screen(rows: &[&str], clock: &str) -> Value {
    let kids: Vec<Value> = rows.iter().map(|r| node(r, r, vec![])).collect();
    frame(vec![
        window(1, "app", "com.example", node("root", "", kids)),
        window(2, "status_bar", "com.android.systemui", node("bar", clock, vec![])),
    ])
}

fn opts() -> Options {
    Options { lead_ms: 0, ..Options::default() }
}

/// What a test's clock and reads did.
struct Rig {
    now: Cell<u64>,
    sleeps: RefCell<Vec<u64>>,
}

impl Rig {
    fn new() -> Rig {
        Rig { now: Cell::new(1000), sleeps: RefCell::new(Vec::new()) }
    }

    /// Runs a wait whose reads are `frames` in turn (the last repeated), each read costing `read_ms`.
    fn wait(&self, options: Options, frames: Vec<Value>, read_ms: u64) -> Outcome {
        let n = Cell::new(0usize);
        wait(
            options,
            || {
                self.now.set(self.now.get() + read_ms);
                let i = n.get().min(frames.len() - 1);
                n.set(n.get() + 1);
                Ok(frames[i].clone())
            },
            || self.now.get(),
            |ms| {
                self.sleeps.borrow_mut().push(ms);
                self.now.set(self.now.get() + ms);
            },
        )
    }
}

#[test]
fn a_still_screen_settles_on_the_second_read_one_poll_after_the_first() {
    let rig = Rig::new();
    let out = rig.wait(opts(), vec![screen(&["a", "b"], "10:00")], 5);
    assert!(out.settled);
    assert_eq!((out.polls, out.waited_ms), (2, 5 + 150 + 5));
    assert_eq!(*rig.sleeps.borrow(), [150]);
    assert!(out.unsettled_by.is_empty() && out.error.is_none());
}

#[test]
fn the_status_bars_clock_is_not_instability() {
    let rig = Rig::new();
    let out = rig.wait(opts(), vec![screen(&["a"], "10:00"), screen(&["a"], "10:01")], 1);
    assert!(out.settled, "{out:?}");
    assert_eq!(out.polls, 2);
}

#[test]
fn a_screen_that_keeps_changing_runs_to_the_timeout_and_names_what_moved() {
    let rig = Rig::new();
    let rows: Vec<Value> = (0..40).map(|i| screen(&["a", &format!("row{i}")], "")).collect();
    let out = rig.wait(Options { timeout_ms: 600, ..opts() }, rows, 10);
    assert!(!out.settled);
    // 10 + 150 + 10 + 150 + 10 + 150 + 10 = 490; a 4th pause would end past 600.
    assert_eq!(out.polls, 4);
    assert!(out.waited_ms <= 600, "{out:?}");
    assert!(out.unsettled_by.iter().any(|n| n.starts_with("1:")), "{:?}", out.unsettled_by);
    assert!(out.frame.is_some());
}

#[test]
fn a_screen_that_stops_moving_settles_on_the_first_frame_of_the_still_run() {
    let rig = Rig::new();
    let out =
        rig.wait(opts(), vec![screen(&["a"], ""), screen(&["a", "b"], ""), screen(&["a", "b", "c"], ""), screen(&["a", "b", "c"], "")], 1);
    assert!(out.settled);
    assert_eq!(out.polls, 4);
    let rows = out.frame.as_ref().expect("frame")["windows"][0]["root"]["children"].as_array().expect("rows").len();
    assert_eq!(rows, 3);
}

#[test]
fn a_ticking_text_is_masked_once_it_changes_in_two_of_three_comparisons() {
    // One node keeps its key and counts up on every read; nothing else moves.
    let frames: Vec<Value> = (0..12)
        .map(|i| {
            frame(vec![window(
                1,
                "app",
                "com.example",
                node("root", "", vec![node("a", "a", vec![]), node("clock", &format!("t{i}"), vec![])]),
            )])
        })
        .collect();
    let rig = Rig::new();
    let out = rig.wait(opts(), frames, 1);
    assert!(out.settled, "{out:?}");
    assert_eq!(out.volatile_nodes, 1);
    // Reads: 1 (base), 2 (tick 1: loud), 3 (tick 2: masked, run 2 of the same screen).
    assert_eq!(out.polls, 3);
}

#[test]
fn a_ticking_text_does_not_hide_a_real_change_beside_it() {
    let frames: Vec<Value> = (0..30)
        .map(|i| {
            let mut kids = vec![node("clock", &format!("t{i}"), vec![])];
            kids.extend((0..=i).map(|r| node(&format!("r{r}"), "row", vec![])));
            frame(vec![window(1, "app", "com.example", node("root", "", kids))])
        })
        .collect();
    let rig = Rig::new();
    let out = rig.wait(Options { timeout_ms: 700, ..opts() }, frames, 1);
    assert!(!out.settled);
    assert_eq!(out.volatile_nodes, 1);
}

#[test]
fn another_screen_starts_the_count_over_and_forgets_what_ticked() {
    let first = frame(vec![window(1, "app", "com.example", node("root", "", vec![node("a", "a", vec![])]))]);
    let second = frame(vec![window(3, "app", "com.other", node("root", "", vec![node("a", "a", vec![])]))]);
    let rig = Rig::new();
    let out = rig.wait(opts(), vec![first, second], 1);
    assert!(out.settled);
    assert_eq!(out.polls, 3, "the new screen needs its own two reads");
}

#[test]
fn a_dialog_appearing_is_a_change() {
    let base = screen(&["a"], "");
    let mut with_dialog = base.clone();
    with_dialog["windows"].as_array_mut().expect("windows").push(window(9, "alert", "android", node("d", "Allow?", vec![])));
    let rig = Rig::new();
    let out = rig.wait(opts(), vec![base, with_dialog], 1);
    assert_eq!(out.polls, 3);
    assert!(out.settled);
}

#[test]
fn stable_reads_one_settles_on_the_first_frame_with_no_wait() {
    let rig = Rig::new();
    let out = rig.wait(Options { stable_reads: 1, ..opts() }, vec![screen(&["a"], "")], 7);
    assert!(out.settled);
    assert_eq!((out.polls, out.waited_ms), (1, 7));
    assert!(rig.sleeps.borrow().is_empty());
}

#[test]
fn a_failed_read_ends_the_wait_with_its_error_and_the_last_good_frame() {
    let n = Cell::new(0);
    let out = wait(
        opts(),
        || {
            n.set(n.get() + 1);
            if n.get() == 1 { Ok(screen(&["a"], "")) } else { Err("not_booted: gone".into()) }
        },
        || 0,
        |_| {},
    );
    assert!(!out.settled);
    assert_eq!(out.error.as_deref(), Some("not_booted: gone"));
    assert!(out.frame.is_some());
    assert_eq!(out.polls, 1);
}

#[test]
fn a_frame_that_isnt_one_is_an_error_not_a_panic() {
    let out = wait(opts(), || Ok(json!({"nope": 1})), || 0, |_| {});
    assert!(out.error.as_deref().is_some_and(|e| e.contains("observe frame")), "{out:?}");
    assert!(out.frame.is_none());
}

#[test]
fn the_result_says_how_long_it_waited_and_what_it_read_by() {
    let rig = Rig::new();
    let out = rig.wait(opts(), vec![screen(&["a"], "")], 5);
    let j = out.to_json("reader");
    assert_eq!(j, json!({"settled": true, "waited_ms": 160, "polls": 2, "via": "reader"}));
}

#[test]
fn options_parse_true_false_objects_and_refuse_the_rest() {
    assert_eq!(Options::parse(None, false), Ok(None));
    assert_eq!(Options::parse(None, true), Ok(Some(Options::default())));
    assert_eq!(Options::parse(Some(&json!(false)), true), Ok(None), "false opts out of a default-on wait");
    assert_eq!(Options::parse(Some(&json!(true)), false), Ok(Some(Options::default())));
    assert_eq!(
        Options::parse(Some(&json!({"timeout_ms": 900, "stable_reads": 3})), false),
        Ok(Some(Options { timeout_ms: 900, stable_reads: 3, ..Options::default() }))
    );
    for bad in [
        json!("yes"),
        json!({"timeout_ms": 0}),
        json!({"timeout_ms": 99999999}),
        json!({"poll_ms": 0}),
        json!({"stable_reads": 0}),
        json!({"lead_ms": 99999}),
        json!({"speed": 1}),
        json!({"timeout_ms": "x"}),
    ] {
        assert!(Options::parse(Some(&bad), false).is_err(), "{bad}");
    }
}

#[test]
fn a_tap_is_judged_by_the_fingerprint_before_and_after() {
    let a = Snapshot::of(&ObserveFrame::from_value(&screen(&["a"], "10:00")).expect("frame"));
    let same_with_new_clock = Snapshot::of(&ObserveFrame::from_value(&screen(&["a"], "10:05")).expect("frame"));
    let other = Snapshot::of(&ObserveFrame::from_value(&screen(&["a", "b"], "10:00")).expect("frame"));
    assert_eq!(judge(Some(a.fingerprint()), Some(same_with_new_clock.fingerprint())), Judgment::Unchanged);
    assert_eq!(judge(Some(a.fingerprint()), Some(other.fingerprint())), Judgment::Changed);
    assert_eq!(judge(None, Some(1)), Judgment::Unavailable);
    assert_eq!(judge(Some(1), None), Judgment::Unavailable);
}

#[test]
fn a_changed_label_alone_is_a_change_for_a_tap() {
    let before = frame(vec![window(1, "app", "x", node("root", "", vec![node("count", "1", vec![])]))]);
    let after = frame(vec![window(1, "app", "x", node("root", "", vec![node("count", "2", vec![])]))]);
    let f = |v: &Value| Snapshot::of(&ObserveFrame::from_value(v).expect("frame")).fingerprint();
    assert_eq!(judge(Some(f(&before)), Some(f(&after))), Judgment::Changed);
}

#[test]
fn the_lead_pause_comes_before_the_first_read() {
    let rig = Rig::new();
    let out = rig.wait(Options { lead_ms: 200, ..opts() }, vec![screen(&["a"], "")], 5);
    assert!(out.settled);
    assert_eq!(*rig.sleeps.borrow(), [200, 150]);
    assert_eq!(out.waited_ms, 200 + 5 + 150 + 5);
}

#[test]
fn a_lead_longer_than_the_timeout_is_cut_to_it_and_one_read_is_still_taken() {
    let rig = Rig::new();
    let out = rig.wait(Options { lead_ms: 5000, timeout_ms: 400, ..opts() }, vec![screen(&["a"], "")], 5);
    assert_eq!(*rig.sleeps.borrow(), [400]);
    assert_eq!(out.polls, 1);
    assert!(!out.settled);
}
