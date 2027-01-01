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

/// SystemUI's status bar as the Android reader reports it: a `system` window (it has no
/// `status_bar` kind) along the top edge.
fn bar_window(id: i64, root: Value) -> Value {
    let mut w = window(id, "system", "com.android.systemui", root);
    w["bounds"] = json!({"x": 0, "y": 0, "width": 720, "height": 48});
    w
}

/// An app screen of one list whose rows are `rows` and whose clock reads `clock`.
fn screen(rows: &[&str], clock: &str) -> Value {
    let kids: Vec<Value> = rows.iter().map(|r| node(r, r, vec![])).collect();
    frame(vec![window(1, "app", "com.example", node("root", "", kids)), bar_window(2, node("bar", clock, vec![]))])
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
fn a_ticking_text_is_masked_from_its_third_change() {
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
    // Reads: 1 (base), 2 (change 1: loud), 3 (change 2: marks it volatile, still loud), 4 (change 3:
    // masked, run 2 of the same screen).
    assert_eq!(out.polls, 4);
}

fn label_frame(label: &str) -> Value {
    frame(vec![window(1, "app", "com.example", node("root", "", vec![node("a", "a", vec![]), node("title", label, vec![])]))])
}

/// AutoMobile's #17692: a transition that rewrites one node's text twice and then stops is a
/// transition, not a tick. The change that marks a node volatile still counts, so two quick changes
/// don't read as settled one poll early.
#[test]
fn two_quick_label_changes_are_not_taken_for_a_tick() {
    let rig = Rig::new();
    let out = rig.wait(opts(), vec![label_frame("A"), label_frame("B"), label_frame("C"), label_frame("C")], 1);
    assert!(out.settled);
    assert_eq!(out.polls, 4, "A, B, C are three reads that differ; the fourth repeats C");
    assert_eq!(out.volatile_nodes, 1, "it is marked on the second change");
    assert_eq!(out.frame.as_ref().expect("frame")["windows"][0]["root"]["children"][1]["label"], "C");
}

#[test]
fn a_node_marked_volatile_masks_only_the_changes_after_the_mark() {
    // Changes at reads 2 and 3 mark the node; read 4's change is the first one masked.
    let rig = Rig::new();
    let out = rig.wait(opts(), vec![label_frame("A"), label_frame("B"), label_frame("C"), label_frame("D")], 1);
    assert!(out.settled);
    assert_eq!(out.polls, 4);
    // One quiet read between two changes still counts as "two of the last three".
    let rig = Rig::new();
    let frames = ["A", "B", "B", "C", "D", "D"].map(label_frame).to_vec();
    let out = rig.wait(Options { stable_reads: 3, ..opts() }, frames, 1);
    assert!(out.settled, "{out:?}");
    assert_eq!((out.polls, out.volatile_nodes), (6, 1));
}

#[test]
fn a_ticking_screen_gets_the_tick_extension_and_another_change_withdraws_it() {
    let ticking: Vec<Value> = (0..30).map(|i| label_frame(&format!("t{i}"))).collect();
    // Reads cost 5 ms and polls 10: without an extension the wait ends after 3 reads, before the third change.
    let tight = Options { timeout_ms: 30, poll_ms: 10, ..opts() };
    let out = Rig::new().wait(tight, ticking.clone(), 5);
    assert!(!out.settled, "{out:?}");
    let out = Rig::new().wait(Options { tick_extension_ms: 60, ..tight }, ticking, 5);
    assert!(out.settled, "{out:?}");
    // A change that isn't a tick withdraws it: a list that keeps growing runs out of time all the same.
    let growing: Vec<Value> = (0..30)
        .map(|i| {
            frame(vec![window(1, "app", "com.example", node("root", "", (0..=i).map(|r| node(&format!("r{r}"), "row", vec![])).collect()))])
        })
        .collect();
    let out = Rig::new().wait(Options { tick_extension_ms: 60, ..tight }, growing, 5);
    assert!(!out.settled, "{out:?}");
}

#[test]
fn a_plan_steps_wait_is_the_embedded_gate_and_raises_only_to_three_seconds() {
    let gate = Options::embedded_settings(None).expect("default").expect("a wait");
    assert_eq!((gate["timeout_ms"].as_u64(), gate["tick_extension_ms"].as_u64()), (Some(1000), Some(500)));
    assert_eq!(Options::embedded_settings(Some(&json!(true))), Ok(Some(gate.clone())));
    assert_eq!(Options::embedded_settings(Some(&json!(false))), Ok(None));
    assert_eq!(Options::embedded_settings(Some(&json!({"timeout_ms": 0}))), Ok(None), "0 skips it");
    let raised = Options::embedded_settings(Some(&json!({"timeout_ms": 3000}))).expect("raised").expect("a wait");
    assert_eq!((raised["timeout_ms"].as_u64(), raised["tick_extension_ms"].as_u64()), (Some(3000), Some(500)));
    let shorter = Options::embedded_settings(Some(&json!({"timeout_ms": 400}))).expect("shorter").expect("a wait");
    assert_eq!(shorter["tick_extension_ms"], 200, "at most half the budget");
    assert!(Options::embedded_settings(Some(&json!({"timeout_ms": 3001}))).is_err());
    // The extension can't be named: with it a step could wait 3 s + 5 s; as it is, 3.5 s at the most.
    let e = Options::embedded_settings(Some(&json!({"timeout_ms": 3000, "tick_extension_ms": 5000}))).expect_err("not a plan setting");
    assert!(e.contains("tick extension follows its budget"), "{e}");
    let most = Options::parse(Options::embedded_settings(Some(&json!({"timeout_ms": 3000}))).expect("ok").as_ref(), false)
        .expect("parse")
        .expect("wait");
    assert_eq!(most.timeout_ms + most.tick_extension_ms, 3500);
    assert!(Options::embedded_settings(Some(&json!("soon"))).is_err());
    // What a step carries parses back as the same wait.
    let back = Options::parse(Some(&gate), false).expect("parse").expect("a wait");
    assert_eq!(back, Options::embedded());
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

/// A screen of one button whose node is `button` (its `native` rewritten by the caller).
fn button_screen(edit: impl Fn(&mut Value)) -> Value {
    let mut button = node("button", "Dead", vec![]);
    button["native"] = json!({"flags": ["clickable", "enabled", "visible_to_user"], "class": "android.widget.Button", "drawing-order": 3});
    edit(&mut button);
    frame(vec![window(1, "app", "com.example", node("root", "", vec![button]))])
}

#[test]
fn frames_that_differ_only_in_drawing_order_are_unchanged() {
    // A pressed Material button is drawn later (3 then 6) with nothing else different (#4660).
    let (a, b) = (button_screen(|_| {}), button_screen(|n| n["native"]["drawing-order"] = json!(6)));
    assert_eq!(judge(Some(fingerprint_of(&a)), Some(fingerprint_of(&b))), Judgment::Unchanged);
    let gone = button_screen(|n| {
        n["native"].as_object_mut().expect("native").remove("drawing-order");
    });
    assert_eq!(fingerprint_of(&a), fingerprint_of(&gone));
    // `wait_settled` reads the same fingerprint: the flipping order alone doesn't keep it waiting.
    let rig = Rig::new();
    let flip = |n: i64| button_screen(move |b| b["native"]["drawing-order"] = json!(n));
    let out = rig.wait(opts(), vec![flip(3), flip(6), flip(3), flip(6)], 5);
    assert!(out.settled && out.polls == 2, "{out:?}");
}

#[test]
fn the_ordered_fingerprint_sees_a_drawing_order_swap_the_judged_one_does_not() {
    let ordered = |v: &Value| Snapshot::of(&ObserveFrame::from_value(v).expect("frame")).fingerprint_ordered();
    let (a, b) = (button_screen(|_| {}), button_screen(|n| n["native"]["drawing-order"] = json!(6)));
    assert_ne!(ordered(&a), ordered(&b));
    assert_eq!(ordered(&a), ordered(&button_screen(|_| {})));
    assert_eq!(judge(Some(fingerprint_of(&a)), Some(fingerprint_of(&b))), Judgment::Unchanged);
    // Everything else still counts in it too.
    assert_ne!(ordered(&a), ordered(&button_screen(|n| n["label"] = json!("Other"))));
}

#[test]
fn what_the_screen_shows_still_changes_the_fingerprint_beside_a_drawing_order() {
    let base = fingerprint_of(&button_screen(|_| {}));
    let changed = |edit: &dyn Fn(&mut Value)| {
        let f = fingerprint_of(&button_screen(|n| {
            n["native"]["drawing-order"] = json!(6);
            edit(n);
        }));
        assert_ne!(base, f);
    };
    changed(&|n| n["label"] = json!("Other"));
    changed(&|n| n["native"]["text"] = json!("Other"));
    changed(&|n| n["bounds"]["x"] = json!(5));
    changed(&|n| n["bounds"]["height"] = json!(40));
    changed(&|n| n["checked"] = json!(true));
    changed(&|n| n["selected"] = json!(true));
    changed(&|n| n["enabled"] = json!(false));
    changed(&|n| n["native"]["flags"] = json!(["clickable", "enabled", "visible_to_user", "checked"]));
    changed(&|n| n["native"]["state_description"] = json!("On"));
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

// ---- The status bar on a recorded tree ---------------------------------------------------------

/// AutoMobile's API 36 capture (`test/fixtures/android-wrapper-pruning/a36-off.json`, 1080x2400):
/// window 0 is the app, window 1 SystemUI's status bar (128 px tall) with its clock, notification
/// icons, cell signal and battery.
const CAPTURE: &str = include_str!("../../sim-a11y/testdata/automobile-wrapper-pruning/a36-off.json");

/// One captured node as the Android reader frames it: the label is the text or the description,
/// the resource id its identifier, and `edit` rewrites the text of the nodes it names.
fn captured(n: &Value, key: &str, edit: &dyn Fn(&str) -> Option<String>) -> Value {
    let id = n["resource-id"].as_str();
    let (mut text, mut desc) = (n["text"].as_str().map(str::to_owned), n["content-desc"].as_str().map(str::to_owned));
    if let Some(new) = id.and_then(edit) {
        text = text.map(|_| new.clone());
        desc = desc.map(|_| new);
    }
    let b = &n["bounds"];
    let kids: Vec<Value> = match &n["node"] {
        Value::Array(a) => a.iter().collect(),
        Value::Null => Vec::new(),
        one => vec![one],
    }
    .into_iter()
    .enumerate()
    .map(|(i, k)| captured(k, &format!("{key}.{i}"), edit))
    .collect();
    let actions: Vec<&str> = n["actions"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    json!({"key": key, "role": "group", "label": text.clone().or(desc.clone()), "identifier": id,
           "bounds": {"x": b["left"], "y": b["top"], "width": b["right"].as_i64().unwrap_or(0) - b["left"].as_i64().unwrap_or(0),
                      "height": b["bottom"].as_i64().unwrap_or(0) - b["top"].as_i64().unwrap_or(0)},
           "native": {"text": text, "desc": desc}, "actions": actions, "children": kids})
}

/// The capture as a frame whose status bar window is `bar_app`'s and `bar_kind`'s; `edit` rewrites labels.
fn capture_frame(bar_kind: &str, bar_app: &str, edit: &dyn Fn(&str) -> Option<String>) -> Value {
    let hierarchy: Value = serde_json::from_str(CAPTURE).expect("capture");
    let roots = hierarchy["hierarchy"]["node"].as_array().expect("two windows");
    let mut app = window(1, "app", "com.example", captured(&roots[0], "0", edit));
    app["bounds"] = json!({"x": 0, "y": 0, "width": 1080, "height": 2400});
    let mut bar = window(2, bar_kind, bar_app, captured(&roots[1], "1", edit));
    bar["bounds"] = json!({"x": 0, "y": 0, "width": 1080, "height": 128});
    let mut f = frame(vec![app, bar]);
    f["displays"] = json!([{"id": 0, "width": 1080, "height": 2400, "scale": 2.625, "rotation": 0}]);
    f
}

fn fingerprint_of(v: &Value) -> u64 {
    Snapshot::of(&ObserveFrame::from_value(v).expect("frame")).fingerprint()
}

/// The clock turning over, the signal and the battery changing: what the status bar does on its own.
fn status_bar_churn(id: &str) -> Option<String> {
    match id {
        "com.android.systemui:id/clock" => Some("3:50".into()),
        "com.android.systemui:id/mobile_combo" => Some("T-Mobile, three bars.".into()),
        "com.android.systemui:id/battery" => Some("Battery charging, 99 percent.".into()),
        _ => None,
    }
}

#[test]
fn the_recorded_status_bar_is_left_out_as_the_android_reader_frames_it() {
    // A `system` window of SystemUI along the top: the reader has no `status_bar` kind.
    let before = capture_frame("system", "com.android.systemui", &|_| None);
    let after = capture_frame("system", "com.android.systemui", &status_bar_churn);
    assert_ne!(before, after, "the capture's labels did change");
    assert_eq!(fingerprint_of(&before), fingerprint_of(&after));
    let rig = Rig::new();
    let out = rig.wait(opts(), vec![before, after], 1);
    assert!(out.settled);
    assert_eq!(out.polls, 2, "the second read matches the first: the clock is no instability");
}

#[test]
fn a_status_bar_subtree_is_left_out_wherever_its_ids_show() {
    // Not SystemUI's window as far as the frame says: its roots and chrome ids still are the status bar's.
    let before = capture_frame("system", "com.example.other", &|_| None);
    let after = capture_frame("system", "com.example.other", &status_bar_churn);
    assert_eq!(fingerprint_of(&before), fingerprint_of(&after));
}

#[test]
fn the_apps_own_text_still_counts_beside_the_status_bar() {
    let before = capture_frame("system", "com.android.systemui", &|_| None);
    let hierarchy: Value = serde_json::from_str(CAPTURE).expect("capture");
    let some_app_id = {
        fn first_id(n: &Value) -> Option<String> {
            if let Some(id) = n["resource-id"].as_str().filter(|i| i.starts_with("android:id/")) {
                return Some(id.to_owned());
            }
            match &n["node"] {
                Value::Array(a) => a.iter().find_map(first_id),
                Value::Null => None,
                one => first_id(one),
            }
        }
        first_id(&hierarchy["hierarchy"]["node"][0]).expect("an app node with an id")
    };
    // Give that node a label the capture lacks: add text through the node's identifier.
    let mut changed = capture_frame("system", "com.android.systemui", &|_| None);
    fn relabel(n: &mut Value, id: &str) {
        if n["identifier"] == id {
            n["label"] = json!("changed");
        }
        if let Some(kids) = n["children"].as_array_mut() {
            kids.iter_mut().for_each(|k| relabel(k, id));
        }
    }
    relabel(&mut changed["windows"][0]["root"], &some_app_id);
    assert_ne!(fingerprint_of(&before), fingerprint_of(&changed), "{some_app_id}");
}

#[test]
fn the_notification_shade_is_not_the_status_bar() {
    // SystemUI too, but the whole screen tall; its rows are not on the chrome allowlist.
    let shade = |text: &str| {
        let mut w = window(
            2,
            "system",
            "com.android.systemui",
            node(
                "shade",
                "",
                vec![{
                    let mut row = node("row", text, vec![]);
                    row["identifier"] = json!("com.android.systemui:id/notification_row_1");
                    row
                }],
            ),
        );
        w["bounds"] = json!({"x": 0, "y": 0, "width": 1080, "height": 2400});
        let mut f = frame(vec![window(1, "app", "com.example", node("root", "", vec![])), w]);
        f["displays"] = json!([{"id": 0, "width": 1080, "height": 2400, "scale": 2.625, "rotation": 0}]);
        f
    };
    assert_ne!(fingerprint_of(&shade("New message")), fingerprint_of(&shade("Another message")));
}

#[test]
fn a_dialogs_wifi_toggle_that_reuses_a_chrome_id_still_counts() {
    // `wifi_*` ids in a dialog: the row is checkable, so it is not chrome (#19155).
    let row = |checked: bool| {
        let mut r = node("toggle", "Wi-Fi", vec![]);
        r["identifier"] = json!("com.android.systemui:id/wifi_toggle");
        r["checked"] = json!(checked);
        r["actions"] = json!(["click"]);
        frame(vec![window(1, "app", "com.example", node("root", "", vec![r]))])
    };
    assert_ne!(fingerprint_of(&row(true)), fingerprint_of(&row(false)));
}

#[test]
fn a_read_without_the_apps_elements_is_not_a_still_screen() {
    // The app's window came back with no root and the status bar with its own (#5111).
    let mut blank = screen(&["a"], "10:00");
    blank["windows"][0]["root"] = Value::Null;
    assert_eq!(crate::act_retry::fingerprint_of(&blank), None, "nothing to compare a tap's effect with");
    let rig = Rig::new();
    let out = rig.wait(Options { timeout_ms: 1000, ..opts() }, vec![blank.clone()], 5);
    assert!(!out.settled && out.fingerprint.is_none());
    assert!(out.unsettled_by.iter().any(|why| why.contains("without its elements")), "{:?}", out.unsettled_by);
    // Two reads that show the app settle it; those before a blank one don't count.
    let rig = Rig::new();
    let out = rig.wait(opts(), vec![screen(&["a"], "10:00"), blank, screen(&["a"], "10:00")], 5);
    assert_eq!((out.settled, out.polls), (true, 4));
}
