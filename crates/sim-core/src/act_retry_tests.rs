use serde_json::{Value, json};

use super::*;

fn node(key: &str) -> Value {
    json!({"key": key, "role": "text", "label": key, "identifier": null, "bounds": {"x": 0, "y": 0, "width": 10, "height": 10},
           "native": {}, "actions": [], "children": []})
}

/// An app screen holding the rows `rows`.
fn screen(rows: &[&str]) -> Value {
    let kids: Vec<Value> = rows.iter().map(|r| node(r)).collect();
    let root = json!({"key": "root", "role": "group", "label": "", "identifier": null, "bounds": {"x": 0, "y": 0, "width": 10, "height": 10},
                      "native": {}, "actions": [], "children": kids});
    json!({"wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1, "device_uptime_ms": 1, "source": "uiautomation",
           "read_ms": 1, "displays": [], "windows": [{"id": 1, "kind": "app", "app": "com.example", "title": null,
           "bounds": {"x": 0, "y": 0, "width": 720, "height": 1280}, "display": 0, "layer": 0, "active": true, "focused": true, "pip": false,
           "hash": "h", "root": root}]})
}

/// A device on a clock that only counts. The screen shows `before` until `change_at` (ms since the
/// tap), `after` from then on; a tap sent again at `t` is in `sent`.
struct Fake {
    now: u64,
    change_at: Option<u64>,
    /// What a read costs, and the longest it may take: a read past its limit costs the limit and fails.
    read_cost: u64,
    cancel_at: Option<u64>,
    sent: Vec<u64>,
    limits: Vec<Option<u64>>,
    resend_fails: bool,
    /// What the first read costs when it differs from `read_cost` (a slow read, then a quick server).
    first_cost: Option<u64>,
}

impl Fake {
    fn new(change_at: Option<u64>) -> Fake {
        Fake { now: 0, change_at, read_cost: 0, cancel_at: None, sent: vec![0], limits: vec![], resend_fails: false, first_cost: None }
    }
}

impl Clock for Fake {
    fn now_ms(&mut self) -> u64 {
        self.now
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.now += ms;
    }
}

impl TapIo for Fake {
    fn read(&mut self, limit_ms: Option<u64>) -> Result<Value, String> {
        let cost = if self.limits.is_empty() { self.first_cost.unwrap_or(self.read_cost) } else { self.read_cost };
        self.limits.push(limit_ms);
        let ran = limit_ms.map_or(cost, |l| cost.min(l));
        self.now += ran;
        if limit_ms.is_some_and(|l| cost > l) {
            return Err(format!("the UI server didn't answer `observe` within {}ms", limit_ms.unwrap_or(0)));
        }
        Ok(if self.change_at.is_some_and(|c| self.now >= c) { screen(&["a", "b"]) } else { screen(&["a"]) })
    }

    fn canceled(&mut self) -> bool {
        self.cancel_at.is_some_and(|c| self.now >= c)
    }

    fn resend(&mut self) -> Result<(), String> {
        self.sent.push(self.now);
        if self.resend_fails { Err("the UI server refused `tap`".into()) } else { Ok(()) }
    }
}

fn before() -> Option<u64> {
    fingerprint_of(&screen(&["a"]))
}

fn embedded() -> Option<Options> {
    Some(Options::embedded())
}

/// Runs the retry on `fake` and returns what it did and the time it added.
fn run(fake: &mut Fake, settle: Option<Options>) -> (Retry, u64) {
    let r = after_tap(before(), settle, fake);
    let added = fake.now;
    (r, added)
}

#[test]
fn a_screen_that_changes_at_200_ms_is_judged_changed_and_not_retried() {
    for settle in [None, embedded()] {
        let mut f = Fake::new(Some(200));
        let (r, _) = run(&mut f, settle);
        assert_eq!((r.judged, r.retried), (Judgment::Changed, false));
        assert_eq!(f.sent, [0], "no second tap");
    }
}

#[test]
fn a_screen_that_changes_at_400_ms_is_judged_unchanged_as_autos_one_read_at_300_ms_is() {
    // Without the wait, and with it: the judgment is the read at 300 ms, not the tree the wait ends on.
    for settle in [None, embedded()] {
        let mut f = Fake::new(Some(400));
        let (r, _) = run(&mut f, settle);
        assert_eq!((r.judged, r.retried, r.error), (Judgment::Unchanged, true, None));
        assert_eq!(f.sent, [0, 400], "the second tap goes 100 ms after the judging read");
    }
}

#[test]
fn a_screen_that_never_changes_is_tapped_once_more_and_never_twice() {
    for settle in [None, embedded()] {
        let mut f = Fake::new(None);
        let (r, _) = run(&mut f, settle);
        assert_eq!((r.judged, r.retried), (Judgment::Unchanged, true));
        assert_eq!(f.sent.len(), 2);
    }
}

#[test]
fn the_judging_read_has_1500_ms_and_the_wait_after_it_has_the_readers_own_limit() {
    let mut f = Fake::new(Some(200));
    run(&mut f, embedded());
    assert_eq!(f.limits[0], Some(READ_LIMIT_MS));
    assert!(f.limits[1..].iter().all(Option::is_none), "{:?}", f.limits);
}

#[test]
fn a_judging_read_that_runs_out_is_no_retry_and_costs_the_limit_not_more() {
    // No wait asked for: the answer says the judging read didn't finish, and nothing else is read.
    let mut f = Fake::new(None);
    f.read_cost = 15_000;
    let (r, added) = run(&mut f, None);
    assert_eq!((r.judged, r.retried), (Judgment::Unavailable, false));
    assert!(r.error.as_deref().is_some_and(|e| e.contains("wasn't judged") && e.contains("1500ms")), "{:?}", r.error);
    assert_eq!(r.to_json()["judged"], "unavailable");
    assert_eq!(f.sent, [0], "it is unclear whether the screen changed: not tapped again");
    assert_eq!((added, f.limits.as_slice(), r.settled.is_none()), (RETRY_AFTER_MS + READ_LIMIT_MS, &[Some(READ_LIMIT_MS)][..], true));
}

/// A wait of `timeout_ms`, as a caller asks for one.
fn waiting(timeout_ms: u64) -> Option<Options> {
    Some(Options { timeout_ms, ..Options::embedded() })
}

#[test]
fn a_slow_judging_read_then_a_settled_screen_is_not_retried_and_the_wait_settles() {
    let mut f = Fake::new(None);
    f.first_cost = Some(15_000);
    let (r, added) = run(&mut f, waiting(3000));
    assert_eq!((r.judged, r.retried), (Judgment::Unavailable, false));
    assert_eq!(f.sent, [0]);
    // The cut read is still said, in the retry's own `error`.
    assert!(r.error.as_deref().is_some_and(|e| e.contains("wasn't judged")), "{:?}", r.error);
    let o = r.settled.expect("a wait was asked for");
    assert!(o.settled && o.error.is_none() && o.polls == 2, "{o:?}");
    // Its reads are cut at what is left of the 3 s, 1.5 s of which the judging read took.
    assert_eq!(f.limits[0], Some(READ_LIMIT_MS));
    assert_eq!(f.limits[1], Some(1500));
    assert!(added <= RETRY_AFTER_MS + 3000, "{added}");
}

#[test]
fn a_server_that_stays_hung_ends_the_wait_inside_its_own_timeout() {
    let mut f = Fake::new(None);
    f.read_cost = 15_000;
    let (r, added) = run(&mut f, waiting(3000));
    assert_eq!((r.judged, r.retried), (Judgment::Unavailable, false));
    let o = r.settled.expect("a wait was asked for");
    assert!(!o.settled && o.error.as_deref().is_some_and(|e| e.contains("didn't answer")), "{o:?}");
    assert_eq!(f.limits, [Some(READ_LIMIT_MS), Some(1500)], "the wait's one read has what is left of its timeout");
    assert_eq!(added, RETRY_AFTER_MS + 3000, "the tap, the pause and the caller's 3 s: not the reader's 15 s");
}

#[test]
fn a_judging_read_that_took_the_whole_wait_leaves_it_nothing_to_read_with() {
    // The embedded gate is 1 s: the 1.5 s read is more than it had.
    let mut f = Fake::new(None);
    f.read_cost = 15_000;
    let (r, added) = run(&mut f, embedded());
    let o = r.settled.expect("a wait was asked for");
    assert_eq!((o.settled, o.polls, o.waited_ms), (false, 0, 0));
    assert!(o.error.as_deref().is_some_and(|e| e.contains("1500ms")), "{o:?}");
    assert_eq!((f.limits.len(), added), (1, RETRY_AFTER_MS + READ_LIMIT_MS));
}

#[test]
fn a_target_that_is_gone_changed_the_tree_so_nothing_is_sent_to_where_it_was() {
    // The row the tap was aimed at is no longer there at 300 ms.
    struct Gone(Fake);
    impl Clock for Gone {
        fn now_ms(&mut self) -> u64 {
            self.0.now_ms()
        }
        fn sleep_ms(&mut self, ms: u64) {
            self.0.sleep_ms(ms);
        }
    }
    impl TapIo for Gone {
        fn read(&mut self, _: Option<u64>) -> Result<Value, String> {
            Ok(screen(&[]))
        }
        fn canceled(&mut self) -> bool {
            false
        }
        fn resend(&mut self) -> Result<(), String> {
            self.0.resend()
        }
    }
    for settle in [None, embedded()] {
        let mut g = Gone(Fake::new(None));
        let r = after_tap(before(), settle, &mut g);
        assert_eq!((r.judged, r.retried), (Judgment::Changed, false));
        assert_eq!(g.0.sent, [0]);
    }
}

#[test]
fn a_read_that_is_not_a_frame_cannot_be_judged_and_is_not_retried() {
    struct Junk(Fake);
    impl Clock for Junk {
        fn now_ms(&mut self) -> u64 {
            self.0.now_ms()
        }
        fn sleep_ms(&mut self, ms: u64) {
            self.0.sleep_ms(ms);
        }
    }
    impl TapIo for Junk {
        fn read(&mut self, _: Option<u64>) -> Result<Value, String> {
            Ok(json!({"not": "a frame"}))
        }
        fn canceled(&mut self) -> bool {
            false
        }
        fn resend(&mut self) -> Result<(), String> {
            self.0.resend()
        }
    }
    let mut j = Junk(Fake::new(None));
    let r = after_tap(before(), None, &mut j);
    assert_eq!((r.judged, r.retried), (Judgment::Unavailable, false));
    assert_eq!(j.0.sent, [0]);
    // And with no fingerprint before, whatever the read shows.
    let mut f = Fake::new(None);
    assert_eq!(after_tap(None, None, &mut f).judged, Judgment::Unavailable);
    assert_eq!(f.sent, [0]);
}

#[test]
fn a_cancel_between_the_tap_and_the_retry_sends_nothing_more_and_says_a_tap_was_sent() {
    // Before the judging read, after it, and during the pause before the second tap.
    for cancel_at in [0, 300, 301, 350, 399] {
        for settle in [None, embedded()] {
            let mut f = Fake::new(None);
            f.cancel_at = Some(cancel_at);
            let (r, _) = run(&mut f, settle);
            assert!(!r.retried, "cancel at {cancel_at}: {r:?}");
            assert_eq!(f.sent, [0], "cancel at {cancel_at}");
            assert!(r.error.as_deref().is_some_and(|e| e.contains("the tap was sent")), "{r:?}");
            assert!(r.settled.is_none(), "a canceled call doesn't go on reading");
        }
    }
    // A cancel after the second tap is the caller's to report: the retry happened.
    let mut f = Fake::new(None);
    f.cancel_at = Some(401);
    let (r, _) = run(&mut f, None);
    assert!(r.retried);
}

#[test]
fn a_second_tap_that_fails_is_a_field_of_the_result_not_a_failure() {
    let mut f = Fake::new(None);
    f.resend_fails = true;
    let (r, _) = run(&mut f, embedded());
    assert_eq!((r.retried, r.error.as_deref()), (true, Some("the UI server refused `tap`")));
    assert!(r.settled.is_some());
}

/// The time each case adds to a tap, on the fake clock: what the PR quotes.
#[test]
fn time_added_to_a_tap_by_case() {
    let cases = [("changes at 200 ms", Some(200)), ("changes at 400 ms", Some(400)), ("never changes", None)];
    let mut table = Vec::new();
    for (name, at) in cases {
        for settle in [None, embedded()] {
            let mut f = Fake::new(at);
            let (r, added) = run(&mut f, settle);
            table.push(format!(
                "{name}, {}: {added} ms (retried: {})",
                if settle.is_some() { "wait_settled" } else { "no wait" },
                r.retried
            ));
            assert_eq!(r.waited_ms, added);
        }
    }
    println!("{}", table.join("\n"));
    let added = |at, settle| {
        let mut f = Fake::new(at);
        run(&mut f, settle).1
    };
    // A tap that changed the screen: the 300 ms before judging, and with the wait one 150 ms poll more
    // (the judging read is the wait's first read, so it adds no read of its own).
    assert_eq!(added(Some(200), None), 300);
    assert_eq!(added(Some(200), embedded()), 450);
    // A retried tap: 300 + 100, and with the wait its own lead (200) and one poll (150) after the second tap.
    assert_eq!(added(None, None), 400);
    assert_eq!(added(None, embedded()), 400 + 200 + 150);
}

#[test]
fn the_double_tap_gap_is_counted_from_the_first_taps_end_and_is_never_negative() {
    // More than the 40 ms `GestureDetector` needs, well inside its 300 ms window.
    assert!((40..300).contains(&DOUBLE_TAP_GAP_MS));
    assert_eq!(double_tap_wait_ms(0), DOUBLE_TAP_GAP_MS);
    assert_eq!(double_tap_wait_ms(30), DOUBLE_TAP_GAP_MS - 30);
    assert_eq!(double_tap_wait_ms(DOUBLE_TAP_GAP_MS), 0);
    assert_eq!(double_tap_wait_ms(5000), 0);
}

/// A screen whose one text ticks at every read, so only the tick extension lets a short wait end.
#[test]
fn a_wait_after_a_failed_judging_read_keeps_its_tick_extension() {
    struct Ticking {
        now: u64,
        reads: u32,
        limits: Vec<u64>,
    }
    impl Clock for Ticking {
        fn now_ms(&mut self) -> u64 {
            self.now
        }
        fn sleep_ms(&mut self, ms: u64) {
            self.now += ms;
        }
    }
    impl TapIo for Ticking {
        fn read(&mut self, limit_ms: Option<u64>) -> Result<Value, String> {
            let limit = limit_ms.expect("every read here is bounded");
            self.limits.push(limit);
            self.reads += 1;
            self.now += 60.min(limit);
            match self.reads {
                1 => Err("the UI server went away".into()),
                _ if limit < 60 => Err(format!("cut at {limit}ms")),
                // One node, whose text alone changes.
                n => {
                    let mut frame = screen(&["clock"]);
                    frame["windows"][0]["root"]["children"][0]["label"] = json!(format!("tick {n}"));
                    Ok(frame)
                }
            }
        }
        fn canceled(&mut self) -> bool {
            false
        }
        fn resend(&mut self) -> Result<(), String> {
            panic!("a tap that wasn't judged isn't sent again")
        }
    }
    let mut io = Ticking { now: 0, reads: 0, limits: vec![] };
    let options = Options { timeout_ms: 500, tick_extension_ms: 500, ..Options::embedded() };
    let o = after_tap(Some(1), Some(options), &mut io).settled.expect("a wait was asked for");
    assert!(o.settled && o.error.is_none(), "{o:?} {:?}", io.limits);
    assert!(o.waited_ms > 440, "it ended in the extension: {o:?}");
    // The read that starts with 20 ms of the 440 left isn't cut there.
    assert!(io.limits.iter().all(|l| *l >= 150), "{:?}", io.limits);
}
