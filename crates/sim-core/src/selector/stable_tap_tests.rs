//! The pre-tap stability loop over a scripted reader: a screen that changes read by read, on a
//! clock that only moves as the loop spends it.

use serde_json::{Value, json};
use sim_a11y::wire::ObserveFrame;

use super::super::covered_tests::{SETTINGS, hide, typed, with_dialog};
use super::super::tests::{android, node};
use super::*;

/// What one read shows of the Save button: its box and resource id, and what else is on screen.
#[derive(Clone)]
struct Shot {
    bounds: Option<[i32; 4]>,
    id: &'static str,
    loading: bool,
}

fn at(y: i32) -> Shot {
    Shot { bounds: Some([100, y, 200, 80]), id: "app:id/save", loading: false }
}

fn gone() -> Shot {
    Shot { bounds: None, ..at(0) }
}

fn frame_of(s: &Shot) -> ObserveFrame {
    let mut kids = vec![];
    if let Some(b) = s.bounds {
        let mut button = node(
            "android.widget.Button",
            json!({"text": "Save", "resource-id": s.id, "flags": ["enabled", "visible_to_user", "clickable"]}),
            b,
            vec![],
        );
        // The press point is found by key: the button's own.
        button["key"] = json!("save");
        kids.push(button);
    }
    if s.loading {
        kids.push(node("android.widget.ProgressBar", json!({"resource-id": "app:id/spinner"}), [0, 0, 50, 50], vec![]));
    }
    android(kids)
}

/// A reader that answers its script in order and then repeats the last answer; every read costs
/// `read_ms` of the fake clock.
struct Script {
    reads: Vec<Result<ObserveFrame, String>>,
    next: usize,
    now: u64,
    read_ms: u64,
    sleeps: Vec<u64>,
    /// Cancel once this many reads were made.
    cancel_after: Option<usize>,
}

impl Script {
    fn new(shots: &[Shot]) -> Script {
        Script { reads: shots.iter().map(|s| Ok(frame_of(s))).collect(), next: 0, now: 0, read_ms: 100, sleeps: vec![], cancel_after: None }
    }

    fn drifting(read_ms: u64) -> Script {
        // Every read finds the button 50 px lower than the one before.
        let mut s = Script::new(&[]);
        s.reads = (0..400).map(|i| Ok(frame_of(&at(100 + 50 * i)))).collect();
        s.read_ms = read_ms;
        s
    }
}

impl Reader for Script {
    fn observe(&mut self) -> Result<ObserveFrame, String> {
        self.now += self.read_ms;
        let at = self.next.min(self.reads.len() - 1);
        self.next += 1;
        self.reads[at].clone()
    }

    fn now_ms(&mut self) -> u64 {
        self.now
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.sleeps.push(ms);
        self.now += ms;
    }

    fn canceled(&mut self) -> bool {
        self.cancel_after.is_some_and(|n| self.next >= n)
    }
}

fn query() -> Query {
    Query::from_json(json!({"text": "Save"}).as_object().expect("object")).expect("query")
}

fn wait(reader: &mut Script, first: &Shot) -> Result<Stable, Failure> {
    wait_stable(reader, &query(), &frame_of(first))
}

#[test]
fn a_list_that_repopulates_moves_the_target_once_and_the_tap_goes_where_it_settled() {
    // The step's own look found it at y 100; the list then moved it to 400 and it stayed.
    let mut r = Script::new(&[at(400), at(400)]);
    let stable = wait(&mut r, &at(100)).expect("stable");
    // Two reads that agree: (100 + 200 / 2, 400 + 80 / 2), from the last frame and not the first.
    assert_eq!(stable, Stable { point: (200, 440), polls: 2 });
    assert_eq!(r.sleeps, vec![POLL_DELAY_MS], "a pause between the reads, none before the first");
}

#[test]
fn a_target_that_moves_on_the_first_two_reads_needs_two_more_that_agree() {
    let mut r = Script::new(&[at(300), at(400), at(400)]);
    assert_eq!(wait(&mut r, &at(100)).expect("stable").polls, 3);
}

#[test]
fn a_move_within_the_epsilon_still_agrees() {
    let mut r = Script::new(&[at(400), at(400 + BOUNDS_EPSILON_PX)]);
    assert_eq!(wait(&mut r, &at(100)).expect("stable").polls, 2);
    let mut r = Script::new(&[at(400), at(400 + BOUNDS_EPSILON_PX + 1), at(400 + BOUNDS_EPSILON_PX + 1)]);
    assert_eq!(wait(&mut r, &at(100)).expect("stable").polls, 3, "one pixel past it is a move");
}

#[test]
fn the_first_look_alone_is_not_a_read_that_agrees() {
    // A target that never moves still takes two reads: the step's observe isn't one of them.
    let mut r = Script::new(&[at(100)]);
    assert_eq!(wait(&mut r, &at(100)).expect("stable").polls, 2);
}

#[test]
fn a_target_that_never_holds_gives_up_after_the_budget_and_the_minimum_reads() {
    // 100 ms a read and 150 ms a pause: 2.5 s is spent after eleven reads, past the minimum of eight;
    // the last read had found the node, so a run of agreeing reads may still finish: two more.
    let mut r = Script::drifting(100);
    let Failure::Unstable { polls, last } = wait(&mut r, &at(0)).expect_err("never holds") else { panic!("not unstable") };
    assert_eq!((polls, last), (11 + REQUIRED, None));
    assert!(r.now >= BUDGET_MS, "{}", r.now);
}

#[test]
fn the_minimum_of_reads_holds_when_every_read_is_slow() {
    // 700 ms a read: the budget is spent after three reads, the floor of eight keeps going (and the
    // grace reads after it).
    let mut r = Script::drifting(700);
    let Failure::Unstable { polls, .. } = wait(&mut r, &at(0)).expect_err("never holds") else { panic!("not unstable") };
    assert_eq!(polls, MIN_POLLS + REQUIRED);
}

#[test]
fn a_run_that_agrees_at_the_deadline_is_finished() {
    // The eighth read, at the minimum and past the budget, starts a run (it moved); the ninth, a
    // grace read, agrees with it.
    let mut shots: Vec<Shot> = (0..7).map(|i| at(100 + 50 * i)).collect();
    shots.extend([at(900), at(900)]);
    let mut r = Script::new(&shots);
    r.read_ms = 700;
    assert_eq!(wait(&mut r, &at(0)).expect("finished").polls, 9);
}

#[test]
fn a_grace_run_is_bounded() {
    // Reads that keep disagreeing at the deadline get REQUIRED more, and no further; with the target
    // gone at the deadline there is no run to finish and no grace.
    let mut shots: Vec<Shot> = (0..7).map(|i| at(100 + 50 * i)).collect();
    shots.push(gone());
    let mut r = Script::new(&shots);
    r.read_ms = 700;
    let Failure::Unstable { polls, .. } = wait(&mut r, &at(0)).expect_err("gone") else { panic!("not unstable") };
    assert_eq!(polls, MIN_POLLS, "no run was under way, so no grace");
    let mut shots: Vec<Shot> = (0..7).map(|i| at(100 + 50 * i)).collect();
    shots.extend((0..50).map(|i| at(900 + 50 * (i % 2))));
    let mut r = Script::new(&shots);
    r.read_ms = 700;
    let Failure::Unstable { polls, .. } = wait(&mut r, &at(0)).expect_err("flickers") else { panic!("not unstable") };
    assert_eq!(polls, MIN_POLLS + REQUIRED);
}

#[test]
fn a_target_that_vanishes_is_not_tapped() {
    let mut r = Script::new(&[at(100), gone()]);
    let Failure::Unstable { polls, last } = wait(&mut r, &at(100)).expect_err("gone") else { panic!("not unstable") };
    assert_eq!((polls >= MIN_POLLS, last), (true, None));
    assert!(r.now >= BUDGET_MS);
}

#[test]
fn a_target_that_returns_starts_the_count_over() {
    // Seen, gone, seen twice at another place: the pair counts from the return.
    let mut r = Script::new(&[at(100), gone(), at(500), at(500)]);
    assert_eq!(wait(&mut r, &at(100)).expect("stable"), Stable { point: (200, 540), polls: 4 });
}

#[test]
fn a_target_missing_from_the_first_look_is_waited_for() {
    let mut r = Script::new(&[gone(), at(300), at(300)]);
    assert_eq!(wait(&mut r, &gone()).expect("stable").polls, 3);
}

#[test]
fn a_loading_indicator_extends_the_budget() {
    let ticking = |n: usize| -> Vec<Shot> { (0..n).map(|i| Shot { loading: true, ..at(100 + 50 * i as i32) }).collect() };
    // Without it, it ends at the plain budget.
    let mut plain = Script::drifting(100);
    wait(&mut plain, &at(0)).expect_err("never holds");
    assert!(plain.now < LOADING_BUDGET_MS, "{}", plain.now);
    // With a progress bar in the reads it keeps reading for ten seconds and thirty-two reads.
    let mut r = Script::new(&ticking(400));
    let Failure::Unstable { polls, .. } = wait(&mut r, &at(0)).expect_err("never holds") else { panic!("not unstable") };
    assert!(r.now >= LOADING_BUDGET_MS && polls >= LOADING_MIN_POLLS, "{} ms, {polls} reads", r.now);
    // The target settling late in that time is tapped.
    let mut shots = ticking(30);
    shots.extend([Shot { loading: false, ..at(900) }, at(900)]);
    let mut r = Script::new(&shots);
    r.read_ms = 200;
    assert_eq!(wait(&mut r, &at(0)).expect("stable").polls, 32);
}

#[test]
fn the_loading_hints_are_ids_and_classes() {
    let with = |class: &str, native: Value| android(vec![node(class, native, [0, 0, 10, 10], vec![])]);
    assert!(blocking_loading(&with("android.widget.FrameLayout", json!({"resource-id": "app:id/progress_bar"}))));
    assert!(blocking_loading(&with("com.facebook.shimmer.ShimmerFrameLayout", json!({}))));
    assert!(blocking_loading(&with("com.google.android.material.progressindicator.CircularProgressIndicator", json!({}))));
    assert!(!blocking_loading(&with("android.widget.ProgressBarContainer", json!({"resource-id": "app:id/title"}))));
    assert!(!blocking_loading(&frame_of(&at(0))));
}

#[test]
fn a_cancel_between_reads_stops_before_the_next_one() {
    let mut r = Script::drifting(100);
    r.cancel_after = Some(3);
    assert_eq!(wait(&mut r, &at(0)), Err(Failure::Canceled));
    assert_eq!(r.next, 3, "no read after the cancel");
    // A cancel before the first read reads nothing.
    let mut r = Script::drifting(100);
    r.cancel_after = Some(0);
    assert_eq!(wait(&mut r, &at(0)), Err(Failure::Canceled));
    assert_eq!(r.next, 0);
}

#[test]
fn a_read_a_cancel_cut_is_a_cancel_not_a_missing_frame() {
    let mut r = Script::drifting(100);
    r.reads[1] = Err("canceled".into());
    r.cancel_after = Some(2);
    assert_eq!(wait(&mut r, &at(0)), Err(Failure::Canceled));
}

#[test]
fn another_id_than_the_first_look_found_is_a_stale_target() {
    let other = Shot { id: "app:id/other", ..at(300) };
    let mut r = Script::new(&[at(300), other]);
    assert_eq!(wait(&mut r, &at(100)), Err(Failure::Stale { was: "app:id/save".into(), now: Some("app:id/other".into()) }));
    // With nothing found first there is nothing to compare with.
    let mut r = Script::new(&[at(300), Shot { id: "app:id/other", ..at(300) }, Shot { id: "app:id/other", ..at(300) }]);
    assert!(wait(&mut r, &gone()).is_ok());
}

#[test]
fn reads_that_give_no_frame_wait_longer_and_do_not_spend_the_budget() {
    let mut r = Script::new(&[at(300), at(300)]);
    r.reads.splice(0..0, std::iter::repeat_n(Err("service busy".to_owned()), 5));
    r.read_ms = 600;
    assert_eq!(wait(&mut r, &at(100)).expect("stable").polls, 2);
    assert_eq!(r.sleeps.iter().filter(|s| **s == NO_FRAME_DELAY_MS).count(), 5);
}

#[test]
fn twelve_reads_in_a_row_without_a_frame_end_it() {
    let mut r = Script::new(&[at(300)]);
    r.reads = vec![Err("service busy".into())];
    assert_eq!(wait(&mut r, &at(100)), Err(Failure::NoFrames { count: MAX_NO_FRAME, last: "service busy".into() }));
    assert_eq!(r.next, MAX_NO_FRAME as usize);
}

#[test]
fn a_selector_that_names_several_nodes_fails_at_once() {
    let two = android(vec![
        node("android.widget.Button", json!({"text": "Save"}), [0, 0, 100, 40], vec![]),
        node("android.widget.Button", json!({"text": "Save"}), [0, 100, 100, 40], vec![]),
    ]);
    let unique = Query::from_json(json!({"text": "Save", "selectionStrategy": "unique"}).as_object().expect("object")).expect("query");
    let mut r = Script::new(&[at(100)]);
    r.reads = vec![Ok(two.clone())];
    assert!(matches!(wait_stable(&mut r, &unique, &two), Err(Failure::Selector(Error::Ambiguous { count: 2, .. }))));
    assert_eq!(r.next, 1);
}

#[test]
fn a_node_a_window_covers_is_never_stable_and_the_failure_names_the_window() {
    let name = json!({"text": "Network & internet"});
    let q = Query::from_json(name.as_object().expect("object")).expect("query");
    let first = typed(&serde_json::from_str(SETTINGS).expect("settings"));
    let mut raw = with_dialog();
    hide(&mut raw, 1, "Network & internet");
    let mut r = Script::new(&[]);
    r.reads = vec![Ok(typed(&raw))];
    let Failure::Unstable { last, .. } = wait_stable(&mut r, &q, &first).expect_err("covered") else { panic!("not unstable") };
    assert!(last.is_some_and(|l| l.contains("covered") && l.contains("Allow Camera")));
    // The same frame marked visible: the node is found, and the press refuses it all the same.
    let mut r = Script::new(&[]);
    r.reads = vec![Ok(typed(&with_dialog()))];
    let Failure::Unstable { last, .. } = wait_stable(&mut r, &q, &first).expect_err("covered") else { panic!("not unstable") };
    assert!(last.is_some_and(|l| l.contains("alert window 11")));
}

#[test]
fn the_tap_point_is_the_press_point_the_resolver_gives_on_the_frame_that_held() {
    let first = typed(&serde_json::from_str(SETTINGS).expect("settings"));
    let q = Query::from_json(json!({"text": "Network & internet"}).as_object().expect("object")).expect("query");
    let mut r = Script::new(&[]);
    r.reads = vec![Ok(first.clone())];
    let plain = wait_stable(&mut r, &q, &first).expect("stable");
    let found = resolve(&first, &q, Intent::Tap).expect("found");
    assert_eq!(plain.point, found.tap_point(&first).expect("point"));
}
