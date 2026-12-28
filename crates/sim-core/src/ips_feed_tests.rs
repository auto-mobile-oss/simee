//! The iOS crash feed's cursor, and a simulator's report read into a failure.

use super::*;

/// The header and the fields read of the report `crash_app` left for Settings on iOS 27.2.
const SETTINGS: &str = include_str!("../testdata/ips-settings-abort-ios27.ips");

fn file(name: &str, written_ms: u64) -> File {
    File { path: format!("/reports/{name}"), written_ms }
}

fn names(p: &Page) -> Vec<&str> {
    p.new.iter().map(File::name).collect()
}

#[test]
fn a_first_call_only_says_where_the_feed_stands() {
    let first = page(vec![file("b", 20_000), file("a", 5_000), file("c", 20_000)], None);
    assert_eq!((names(&first), first.gap), (vec![], false));
    assert_eq!(first.cursor, Cursor { at_ms: 20_000, seen: vec!["b".into(), "c".into()] });
    assert_eq!(page(Vec::new(), None).cursor, Cursor::default());
}

#[test]
fn a_cursor_gets_what_came_after_it_oldest_first_and_once() {
    let start = page(vec![file("a", 100_000)], None).cursor;
    let now = vec![file("c", 300_000), file("a", 100_000), file("b", 200_000)];
    let got = page(now.clone(), Some(&start));
    assert_eq!((names(&got), got.gap), (vec!["b", "c"], false));
    assert_eq!(names(&page(now, Some(&got.cursor))), [""; 0]);
}

#[test]
fn a_report_of_the_same_time_or_filed_late_is_delivered_once() {
    let start = page(vec![file("b", 100_000)], None).cursor;
    let now = vec![file("b", 100_000), file("a", 100_000), file("late", 97_000), file("old", 50_000)];
    let got = page(now.clone(), Some(&start));
    assert_eq!(names(&got), ["late", "a"], "one from long before the cursor is the past");
    assert_eq!(names(&page(now, Some(&got.cursor))), [""; 0]);
}

#[test]
fn a_feed_started_with_no_reports_gets_the_first_one() {
    let start = page(Vec::new(), None).cursor;
    let got = page(vec![file("a", 100_000)], Some(&start));
    assert_eq!((names(&got), got.gap), (vec!["a"], false), "nothing was there to lose");
}

#[test]
fn reports_pruned_past_the_cursor_are_a_gap() {
    let start = page(vec![file("a", 100_000)], None).cursor;
    assert!(page(vec![file("c", 300_000)], Some(&start)).gap);
    let none = page(Vec::new(), Some(&start));
    assert_eq!((none.gap, none.cursor.at_ms), (false, 100_000), "the cursor stays where it was");
}

#[test]
fn a_cursor_round_trips_and_a_foreign_one_is_refused() {
    let c = Cursor { at_ms: 7, seen: vec!["My App|2-2026-12-25-071211.ips".into()] };
    assert_eq!(Cursor::parse(&c.encode()), Ok(c));
    for bad in ["", "7", "i1|7", "i1|x|[]", "f2|2026-11-29 10:00:00|data_app_crash:1"] {
        assert!(Cursor::parse(bad).expect_err(bad).contains("failures_watch"), "{bad}");
    }
}

#[test]
fn a_simulators_report_reads_as_a_failure() {
    let f = failure("/r/Preferences.ips", SETTINGS);
    let want = json!({
        "at": "2026-12-25 07:11:52", "kind": "crash", "tag": "309", "process": "Preferences", "pid": 71368,
        "package": "com.apple.Preferences", "summary": "EXC_CRASH (SIGABRT): Abort trap: 6", "report": SETTINGS, "path": "/r/Preferences.ips",
    });
    assert_eq!(f, want);
}

#[test]
fn a_watchdog_kill_and_what_an_app_said_as_it_died_are_told() {
    let killed = r#"{"bug_type":"309","bundleID":"a.b"}
{"pid":5,"exception":{"type":"EXC_CRASH","signal":"SIGKILL"},"termination":{"namespace":"FRONTBOARD","code":2343432205,"reasons":["scene-create watchdog transgression"]}}"#;
    let f = failure("x", killed);
    assert_eq!(
        (f["kind"].as_str(), f["summary"].as_str()),
        (Some("watchdog"), Some("EXC_CRASH (SIGKILL): scene-create watchdog transgression"))
    );
    let said = r#"{"bug_type":"309"}
{"exception":{"type":"EXC_BREAKPOINT","signal":"SIGTRAP"},"termination":{"code":5,"indicator":"Trace/BPT trap: 5"},"asi":{"libswiftCore.dylib":["A/B.swift:3: Fatal error: nope"]}}"#;
    assert_eq!(failure("x", said)["summary"], "EXC_BREAKPOINT (SIGTRAP): Trace/BPT trap: 5: A/B.swift:3: Fatal error: nope");
    let other = failure("x", "Process: Tiny [4]\nException Type: EXC_CRASH\n");
    assert_eq!(
        (other["kind"].as_str(), other["summary"].as_str(), &other["pid"]),
        (Some("crash"), Some("Process: Tiny [4]"), &Value::Null)
    );
}
