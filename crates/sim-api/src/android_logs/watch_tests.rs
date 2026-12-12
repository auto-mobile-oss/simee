//! `logs_watch` (#3574) on a fake guest: its cursor across polls, a wait that times out, filters.

use std::cell::RefCell;
use std::time::Duration;

use serde_json::{Value, json};

use super::*;

const POLL: Duration = Duration::from_millis(5);

/// A guest whose clock says `date`, whose `logcat` prints the next of `outs` (the last again once
/// they run out) and which records each command.
struct Guest {
    date: &'static str,
    api: u32,
    outs: RefCell<Vec<String>>,
    ran: RefCell<Vec<String>>,
}

impl Guest {
    fn new(date: &'static str, outs: &[&[&str]]) -> Guest {
        let outs = outs.iter().map(|o| o.join("\n")).collect();
        Guest { date, api: 34, outs: RefCell::new(outs), ran: RefCell::new(Vec::new()) }
    }

    fn logcats(&self) -> Vec<String> {
        self.ran.borrow().iter().filter(|c| c.starts_with("sh ")).cloned().collect()
    }
}

impl Shell for Guest {
    fn run(&self, program: &str, args: &[String]) -> Result<String, String> {
        self.ran.borrow_mut().push(format!("{program} {}", args.join(" ")));
        if program == "date" {
            return Ok(format!("{}\n", self.date));
        }
        let mut outs = self.outs.borrow_mut();
        Ok(if outs.len() > 1 { outs.remove(0) } else { outs.first().cloned().unwrap_or_default() })
    }
    fn api_level(&self) -> Result<u32, String> {
        Ok(self.api)
    }
    fn app_uid(&self, _: &str) -> Result<u32, String> {
        Ok(10_050)
    }
    fn app_pids(&self, _: &str) -> Result<Vec<i32>, String> {
        Ok(vec![10])
    }
    fn uid_name(&self, _: u32) -> Option<String> {
        None
    }
}

fn line(stamp: &str, tag: &str, msg: &str) -> String {
    format!("{stamp}  1000  1000 I {tag}: {msg}")
}

fn lines_of(v: &Value) -> Vec<String> {
    v["lines"].as_array().expect("lines").iter().map(|l| l.as_str().expect("line").to_owned()).collect()
}

#[test]
fn logs_watch_starts_at_where_the_log_stands() {
    let (a, b) = (line("12-09 09:00:00.100", "T", "a"), line("12-09 09:00:01.000", "T", "b"));
    let g = Guest::new("2026 12-09 09:00:05", &[&["--------- beginning of main", &a, &b]]);
    let got = watch(&g, &json!({"wait_ms": 5_000}), POLL).expect("start");
    assert_eq!(got["lines"], json!([]), "the first call says where the log stands");
    let cursor = sim_core::log_feed::Cursor::parse(got["cursor"].as_str().expect("cursor")).expect("cursor");
    assert_eq!((cursor.time.as_str(), cursor.seen), ("12-09 09:00:01.000", 1));
    assert!(g.logcats()[0].contains("-t \"$@\" ") || g.logcats()[0].contains("exec logcat -d -v threadtime -t"), "{:?}", g.logcats());
}

#[test]
fn logs_watch_an_empty_log_starts_at_the_guests_clock() {
    let g = Guest::new("2026 12-09 09:00:05", &[&[]]);
    let got = watch(&g, &json!({}), POLL).expect("start");
    let cursor = sim_core::log_feed::Cursor::parse(got["cursor"].as_str().expect("cursor")).expect("cursor");
    assert_eq!((cursor.time.as_str(), cursor.seen), ("12-09 09:00:05.000", 0));
}

#[test]
fn logs_watch_delivers_a_same_timestamp_burst_once() {
    let t = "12-09 09:00:01.000";
    let (a, b, c) = (line(t, "T", "a"), line(t, "T", "b"), line(t, "T", "c"));
    let later = line("12-09 09:00:02.000", "T", "d");
    // logcat -T repeats the lines at the cursor's time: the second read has a, b again, then c and d.
    let g = Guest::new("2026 12-09 09:00:05", &[&[&a, &b], &[&a, &b, &c, &later]]);
    let start = sim_core::log_feed::Cursor { time: "12-09 09:00:00.000".into(), seen: 0 };
    let first = watch(&g, &json!({"cursor": start.encode()}), POLL).expect("first");
    assert_eq!(lines_of(&first), [a.clone(), b.clone()]);
    let second = watch(&g, &json!({"cursor": first["cursor"]}), POLL).expect("second");
    assert_eq!(lines_of(&second), [c, later], "a and b are not delivered twice");
    assert!(g.logcats()[1].ends_with("2026-12-09 09:00:01.000 *:I"), "{:?}", g.logcats());
}

#[test]
fn logs_watch_goes_on_across_the_year_rollover() {
    let (old, same, new) =
        (line("12-31 23:59:59.999", "T", "old"), line("12-31 23:59:59.999", "T", "same"), line("01-01 00:00:00.001", "T", "new"));
    let g = Guest::new("2027 01-01 00:00:03", &[&[&old, &same, &new]]);
    let cursor = sim_core::log_feed::Cursor { time: "12-31 23:59:59.999".into(), seen: 1 };
    let got = watch(&g, &json!({"cursor": cursor.encode()}), POLL).expect("watch");
    assert_eq!(lines_of(&got), [same, new]);
    assert!(g.logcats()[0].contains("2026-12-31 23:59:59.999"), "-T names last year in January: {:?}", g.logcats());
}

#[test]
fn logs_watch_a_wait_that_times_out_answers_empty_with_the_same_cursor() {
    let seen = line("12-09 09:00:01.000", "T", "a");
    let g = Guest::new("2026 12-09 09:00:05", &[&[&seen]]);
    let cursor = sim_core::log_feed::Cursor { time: "12-09 09:00:01.000".into(), seen: 1 };
    let started = std::time::Instant::now();
    let got = watch(&g, &json!({"cursor": cursor.encode(), "wait_ms": 40}), POLL).expect("watch");
    assert!(started.elapsed() >= Duration::from_millis(40));
    assert_eq!(got["lines"], json!([]));
    assert_eq!(got["cursor"], json!(cursor.encode()));
    assert!(g.logcats().len() > 1, "it polled while it waited");
}

#[test]
fn logs_watch_a_wait_ends_when_a_line_comes() {
    let (a, b) = (line("12-09 09:00:01.000", "T", "a"), line("12-09 09:00:02.000", "T", "b"));
    let g = Guest::new("2026 12-09 09:00:05", &[&[&a], &[&a], &[&a, &b]]);
    let cursor = sim_core::log_feed::Cursor { time: "12-09 09:00:01.000".into(), seen: 1 };
    let got = watch(&g, &json!({"cursor": cursor.encode(), "wait_ms": 10_000}), POLL).expect("watch");
    assert_eq!(lines_of(&got), [b]);
}

#[test]
fn logs_watch_filters_by_tag_level_and_app() {
    let cursor = sim_core::log_feed::Cursor { time: "12-09 09:00:00.000".into(), seen: 0 };
    let (keep_line, other) = (line("12-09 09:00:01.000", "Mine", "x").replace(" I ", " W "), line("12-09 09:00:01.500", "Other", "y"));
    let low = line("12-09 09:00:01.700", "Mine", "z");
    let g = Guest::new("2026 12-09 09:00:05", &[&[&keep_line, &other, &low]]);
    let p = json!({"cursor": cursor.encode(), "tag": "Mine", "min_level": "warn", "bundle_id": "com.example.app"});
    let got = watch(&g, &p, POLL).expect("watch");
    // The guest filters by its arguments; the fake ignores them, so the host's own tag and level filter shows.
    assert_eq!(lines_of(&got), [keep_line]);
    let ran = &g.logcats()[0];
    assert!(ran.contains("--uid=10050") && ran.ends_with("Mine:W *:S"), "{ran}");
}

#[test]
fn logs_watch_on_api_30_filters_the_app_by_the_uid_column() {
    let mut g = Guest::new(
        "2026 12-09 09:00:05",
        &[&["12-09 09:00:01.000 u0_a50  1000  1000 I Mine: mine", "12-09 09:00:01.100 u0_a51  1000  1000 I Mine: not mine"]],
    );
    g.api = 30;
    let cursor = sim_core::log_feed::Cursor { time: "12-09 09:00:00.000".into(), seen: 0 };
    let got = watch(&g, &json!({"cursor": cursor.encode(), "bundle_id": "com.example.app"}), POLL).expect("watch");
    assert_eq!(lines_of(&got), ["12-09 09:00:01.000  1000  1000 I Mine: mine"]);
    let ran = &g.logcats()[0];
    assert!(ran.contains("-v uid") && !ran.contains("--uid"), "{ran}");
}

#[test]
fn logs_watch_rejects_a_foreign_cursor_and_a_bad_wait() {
    let g = Guest::new("2026 12-09 09:00:05", &[&[]]);
    assert!(watch(&g, &json!({"cursor": "f2|x|"}), POLL).expect_err("cursor").contains("logs_watch"));
    assert!(watch(&g, &json!({"wait_ms": "soon"}), POLL).expect_err("wait").contains("wait_ms"));
    assert!(g.ran.borrow().is_empty(), "nothing ran");
}
