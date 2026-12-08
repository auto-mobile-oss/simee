#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use serde_json::Value;

use super::*;
use sim_core::clock::Snapshot;

const MS: i64 = 1_000_000;
/// 2026-11-30T12:00:00Z.
const ORIGIN_UNIX_NS: u64 = 1_796_040_000_000_000_000;

fn clock() -> Clock {
    Clock::start("CLOCK_MONOTONIC", 5_000_000_000, ORIGIN_UNIX_NS)
}

fn flow(t_ms: i64, end_ms: i64, url: &str) -> Flow {
    Flow {
        t: t_ms * MS,
        end: end_ms * MS,
        method: "GET".into(),
        url: url.into(),
        status: Some(200),
        bytes_in: 120,
        bytes_out: 30,
        ttfb_ms: Some(10.0),
        http_version: None,
        headers: BTreeMap::from([("accept".into(), "*/*".into())]),
    }
}

fn build_all(flows: &[Flow], opts: Options) -> (Value, Report) {
    build(flows, &clock(), "emulator-5554", "1.2.3", &opts)
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_else(|| panic!("`{key}` is a string in {v}"))
}

fn num_of(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or_else(|| panic!("`{key}` is a number in {v}"))
}

/// The fields HAR 1.2 requires of a log, an entry, a request, a response, content and timings.
fn check_har_12(har: &Value) {
    let log = &har["log"];
    assert_eq!(log["version"], "1.2");
    assert!(!str_of(&log["creator"], "name").is_empty());
    assert!(log["creator"]["version"].is_string());
    for e in log["entries"].as_array().unwrap() {
        let started = str_of(e, "startedDateTime");
        // ISO 8601 with milliseconds and a Z.
        let b = started.as_bytes();
        assert!(started.len() == 24 && b[4] == b'-' && b[10] == b'T' && b[19] == b'.' && b[23] == b'Z', "{started}");
        assert!(num_of(e, "time") >= 0.0);
        let req = &e["request"];
        for k in ["method", "url", "httpVersion"] {
            assert!(!str_of(req, k).is_empty(), "request.{k}");
        }
        for k in ["cookies", "headers", "queryString"] {
            assert!(req[k].is_array(), "request.{k}");
        }
        for k in ["headersSize", "bodySize"] {
            assert!(num_of(req, k) >= -1.0, "request.{k}");
        }
        let resp = &e["response"];
        assert!(resp["status"].is_u64());
        assert!(resp["statusText"].is_string() && resp["httpVersion"].is_string() && resp["redirectURL"].is_string());
        for k in ["cookies", "headers"] {
            assert!(resp[k].is_array(), "response.{k}");
        }
        assert!(num_of(&resp["content"], "size") >= -1.0);
        assert!(resp["content"]["mimeType"].is_string());
        for k in ["headersSize", "bodySize"] {
            assert!(num_of(resp, k) >= -1.0, "response.{k}");
        }
        assert!(e["cache"].is_object());
        let t = &e["timings"];
        for k in ["send", "wait", "receive"] {
            assert!(num_of(t, k) >= 0.0, "timings.{k}");
        }
        // `time` is the sum of the timings that are not -1.
        let sum: f64 = t.as_object().unwrap().values().filter_map(Value::as_f64).filter(|v| *v >= 0.0).sum();
        assert!((sum - num_of(e, "time")).abs() < 1e-6, "{sum} vs {}", e["time"]);
    }
}

#[test]
fn a_recordings_flows_make_a_har_1_2_file() {
    let mut failed = flow(2_000, 2_050, "https://api.example.com/v1/x?a=1&b=2");
    failed.status = None;
    let (har, report) = build_all(&[flow(1_000, 1_100, "https://example.com/"), failed], Options::default());
    check_har_12(&har);
    assert_eq!(report, Report { entries: 2, clipped: 0, skipped: 0 });
    let e = &har["log"]["entries"][0];
    assert_eq!(e["request"]["bodySize"], 30);
    assert_eq!(e["response"]["bodySize"], 120);
    assert_eq!(e["response"]["statusText"], "OK");
    assert_eq!(e["timings"]["wait"], 10.0);
    assert_eq!(e["time"], 100.0);
    let q = &har["log"]["entries"][1]["request"]["queryString"];
    assert_eq!(q[1]["name"], "b");
    assert_eq!(q[1]["value"], "2");
    assert_eq!(har["log"]["entries"][1]["response"]["status"], 0);
    assert!(har["log"]["_simee"]["bodies"] == false);
    // Round-trips as JSON text.
    let text = serde_json::to_string(&har).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), har);
}

#[test]
fn started_date_time_is_the_origins_wall_time_plus_t() {
    let (har, _) = build_all(&[flow(1_500, 1_600, "https://e.test/")], Options::default());
    // 12:00:00 + 1.5 s.
    assert_eq!(har["log"]["entries"][0]["startedDateTime"], "2026-11-30T12:00:01.500Z");
}

#[test]
fn started_date_time_goes_through_the_clock_snapshots() {
    // The host's wall clock stepped forward 10 s after the 2 s mark: a flow at 3 s is dated by the
    // later snapshot, not by origin + t.
    let mut clock = clock();
    clock.snapshots.push(Snapshot { mono_ns: 5_000_000_000 + 2_000_000_000, unix_ns: ORIGIN_UNIX_NS + 12_000_000_000 });
    let (har, _) = build(&[flow(3_000, 3_010, "https://e.test/")], &clock, "d", "v", &Options::default());
    assert_eq!(har["log"]["entries"][0]["startedDateTime"], "2026-11-30T12:00:13.000Z");
    let (early, _) = build(&[flow(1_000, 1_010, "https://e.test/")], &clock, "d", "v", &Options::default());
    assert_eq!(early["log"]["entries"][0]["startedDateTime"], "2026-11-30T12:00:01.000Z");
}

#[test]
fn entries_are_in_start_order_though_flows_are_written_at_completion() {
    let (har, _) = build_all(&[flow(900, 3_000, "https://e.test/slow"), flow(1_000, 1_100, "https://e.test/fast")], Options::default());
    let urls: Vec<&str> = har["log"]["entries"].as_array().unwrap().iter().map(|e| str_of(&e["request"], "url")).collect();
    assert_eq!(urls, ["https://e.test/slow", "https://e.test/fast"]);
    let (har, _) = build_all(&[flow(2_000, 2_100, "https://e.test/b"), flow(1_000, 1_100, "https://e.test/a")], Options::default());
    assert_eq!(har["log"]["entries"][0]["request"]["url"], "https://e.test/a");
}

#[test]
fn a_range_keeps_overlapping_flows_and_marks_the_clipped_ones() {
    let flows = [
        flow(0, 500, "https://e.test/before"),
        flow(900, 1_300, "https://e.test/starts-before"),
        flow(1_200, 1_400, "https://e.test/inside"),
        flow(1_900, 2_500, "https://e.test/ends-after"),
        flow(2_000, 2_100, "https://e.test/after"),
    ];
    let opts = Options { redacted: true, range: Some((1_000 * MS, 2_000 * MS)) };
    let (har, report) = build_all(&flows, opts);
    check_har_12(&har);
    assert_eq!(report, Report { entries: 3, clipped: 2, skipped: 2 });
    let entries = har["log"]["entries"].as_array().unwrap();
    let url = |i: usize| str_of(&entries[i]["request"], "url");
    assert_eq!((url(0), url(1), url(2)), ("https://e.test/starts-before", "https://e.test/inside", "https://e.test/ends-after"));
    let clipped = |i: usize| entries[i]["_simee"]["clipped"].as_bool().unwrap();
    assert_eq!((clipped(0), clipped(1), clipped(2)), (true, false, true));
    // Cut to the range: starts at 1 s, 300 ms long; and ends at 2 s, 100 ms long.
    assert_eq!(entries[0]["startedDateTime"], "2026-11-30T12:00:01.000Z");
    assert_eq!(entries[0]["time"], 300.0);
    assert_eq!(entries[2]["time"], 100.0);
    assert!(str_of(&har["log"], "comment").contains("2 flows cut"));
    assert_eq!(har["log"]["_simee"]["range"]["to_ns"], 2_000 * MS);
}

#[test]
fn a_flow_without_a_url_is_left_out_and_counted() {
    let (har, report) = build_all(&[flow(1, 2, ""), flow(1, 2, "https://e.test/")], Options::default());
    assert_eq!(har["log"]["entries"].as_array().unwrap().len(), 1);
    assert_eq!(report.skipped, 1);
}

#[test]
fn the_file_says_whether_it_was_redacted() {
    let (redacted, _) = build_all(&[], Options { redacted: true, range: None });
    assert_eq!(redacted["log"]["_simee"]["redacted"], true);
    assert!(str_of(&redacted["log"], "comment").contains("[redacted]"));
    let (raw, _) = build_all(&[], Options::default());
    assert_eq!(raw["log"]["_simee"]["redacted"], false);
    assert!(!str_of(&raw["log"], "comment").contains("[redacted]"));
}

#[test]
fn dates_are_right_across_leap_days_and_epochs() {
    assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso8601(951_782_400_123), "2000-02-29T00:00:00.123Z");
    assert_eq!(iso8601(1_796_040_000_000), "2026-11-30T12:00:00.000Z");
}

#[test]
fn a_flow_cut_at_its_front_keeps_only_the_first_byte_delay_left() {
    // Starts at 1.0 s, first byte 300 ms later, ends 1.5 s; the range starts at 1.2 s.
    let mut f = flow(1_000, 1_500, "https://e.test/");
    f.ttfb_ms = Some(300.0);
    let (har, _) = build_all(&[f], Options { redacted: true, range: Some((1_200 * MS, 2_000 * MS)) });
    let t = &har["log"]["entries"][0]["timings"];
    assert_eq!((t["wait"].as_f64(), t["receive"].as_f64()), (Some(100.0), Some(200.0)));
}
