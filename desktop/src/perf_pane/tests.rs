use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

const NOW: i64 = 1_796_000_000_000;

/// What the charts span unless the range is changed.
const SPAN_S: i64 = Range::DEFAULT.secs();

fn rules() -> Vec<Rule> {
    Document::parse(DEFAULT_BUDGET).and_then(|d| d.rules_for(None, None)).expect("the default budget parses")
}

fn outcome(rule: &str, verdict: &str, value: f64, limit: f64) -> Value {
    json!({"rule": rule, "verdict": verdict, "value": value, "limit": limit, "reason": null})
}

// ----- the line ---------------------------------------------------------------------------------

#[test]
fn the_line_judges_a_never_check_as_fail_on_error_would() {
    let pass = json!({"results": [
        outcome("frames.fps p50 >= 55 error", "pass", 60.0, 55.0),
        outcome("frames.long per_min <= 3 warning", "pass", 0.0, 3.0),
    ]});
    let l = line(&Ok(pass));
    assert_eq!((l.verdict, l.text.as_str()), (Verdict::Pass, "Pass · 2 of 2 rules"));
    assert!(l.help.contains("last 60 s") && l.help.contains("2 passed"), "{}", l.help);

    // A breached warning passes, as `fail_on: error` would, and says so.
    let warn = json!({"results": [
        outcome("frames.fps p50 >= 55 error", "pass", 58.0, 55.0),
        outcome("frames.long per_min <= 3 warning", "warn", 10.0, 3.0),
    ]});
    let l = line(&Ok(warn));
    assert_eq!(l.verdict, Verdict::Warn);
    assert_eq!(l.text, "Pass with 1 warning · frames.long per_min <= 3 warning (10 vs 3)");

    // The `never` answer's own verdict says pass; a failed error rule fails the line all the same.
    let fail = json!({"verdict": "pass", "passed": true, "results": [
        outcome("frames.fps p50 >= 55 error", "fail", 41.5, 55.0),
        outcome("frames.long per_min <= 3 warning", "warn", 10.0, 3.0),
        {"rule": "cpu.pct mean <= 80 warning", "verdict": "not_evaluated", "reason": "no samples of cpu.pct in the window"},
    ]});
    let l = line(&Ok(fail));
    assert_eq!(l.verdict, Verdict::Fail);
    assert_eq!(l.text, "Fail · frames.fps p50 >= 55 error (41.5 vs 55) · 1 not evaluated");
    assert!(l.help.contains("cpu.pct mean <= 80 warning: no samples of cpu.pct"), "the reason is in the tooltip: {}", l.help);
}

/// #5024: a screen where nothing moves isn't a failed frame rate, and the line says why.
#[test]
fn a_still_screen_is_said_not_failed() {
    let rest = json!({"rule": "frames.fps p50 >= 55 error", "metric": "frames.fps", "verdict": "not_evaluated",
        "reason": format!("{STILL_REASON} in 60 of 60 `frames.fps` samples: too little moved to judge a frame rate")});
    let v = Ok(json!({"results": [rest, outcome("frames.long per_min <= 3 warning", "pass", 0.0, 3.0),
        {"rule": "cpu.pct mean <= 80 warning", "verdict": "not_evaluated", "reason": "nothing recorded it"}]}));
    let l = line(&v);
    assert_eq!(l.verdict, Verdict::Pass);
    assert_eq!(l.text, "Pass · 1 of 3 rules · still screen, frame rate not judged · 1 not evaluated");
    assert_eq!(unreadable(&v, "frames.fps", true), None, "its chart is not unreadable");
}

#[test]
fn a_still_minute_has_no_breach_bands_and_a_janky_one_does() {
    let bands = |still: f64| {
        let pts = |v: f64| {
            (0..=120)
                .map(|i| json!({"t": NOW - 120_000 + i * 1000, "min": v, "max": v, "mean": v, "p95": v, "count": 1}))
                .collect::<Vec<_>>()
        };
        let series = json!({"device": "fixture", "from": NOW - 120_000, "to": NOW, "records": [], "series": [
            {"metric": "frames.fps", "unit": "frames/s", "points": pts(10.0)},
            {"metric": "frames.still", "unit": "", "points": pts(still)},
        ]});
        let snap = build(Platform::Ios, Range::DEFAULT, &Answers::new(check_ok(), Ok(series)));
        assert_eq!(snap.charts.len(), 3, "the still series is not a chart");
        snap.charts[0].bands.len()
    };
    assert_eq!((bands(1.0), bands(0.0)), (0, 1));
}

#[test]
fn a_rule_the_platform_cant_judge_is_never_a_silent_pass() {
    let none = json!({"results": [
        {"rule": "frames.long per_min <= 3 warning", "verdict": "not_evaluated", "reason": "iOS per-app jank comes with #676"},
    ], "notes": ["the host was loaded"]});
    let l = line(&Ok(none));
    assert_eq!(l.verdict, Verdict::NotEvaluated);
    assert_eq!(l.text, "Not evaluated · iOS per-app jank comes with #676");
    assert!(l.help.contains("the host was loaded"), "notes go in the tooltip: {}", l.help);
    let empty = line(&Ok(json!({"results": []})));
    assert_eq!((empty.verdict, empty.text.as_str()), (Verdict::NotEvaluated, "Not evaluated · the budget has no rules"));
    let err = line(&Err("no performance store".into()));
    assert_eq!((err.verdict, err.text.as_str()), (Verdict::Error, "Can't check: no performance store"));
}

// ----- the snapshot -----------------------------------------------------------------------------

/// The default budget's snapshot of a `platform` device over `range` at [`NOW`].
fn build(platform: Platform, range: Range, answers: &Answers) -> Snapshot {
    Snapshot::build("pixel", "Default budget".into(), &rules(), platform, range, answers, NOW)
}

fn check_ok() -> Result<Value, String> {
    Ok(json!({"results": [outcome("frames.fps p50 >= 55 error", "pass", 60.0, 55.0)]}))
}

#[test]
fn a_breach_is_marked_on_its_metrics_chart_where_it_happened() {
    // 45 s at 40 fps ending a minute before now.
    let series = fixture(NOW, 45, 60);
    let snap = build(Platform::Android, Range::DEFAULT, &Answers::new(check_ok(), Ok(series)));
    let metrics: Vec<&str> = snap.charts.iter().map(|c| c.metric.as_str()).collect();
    assert_eq!(metrics, ["frames.fps", "frames.long", "cpu.pct"], "a chart per metric the budget names, in its order");
    let fps = &snap.charts[0];
    assert_eq!(fps.points.len() as i64, SPAN_S + 1, "a point a second over the span");
    assert_eq!(fps.bands.len(), 1, "{:?}", fps.bands);
    let b = &fps.bands[0];
    assert_eq!((b.rule.as_str(), b.severity), ("frames.fps p50 >= 55 error", Severity::Error));
    // The window's median turns at 30 slow seconds and back 30 s after they end (a minute window,
    // 1 s steps), so the band runs from about 75 s to 30 s before now.
    let (x0, x1) = (b.x0 * SPAN_S as f32, b.x1 * SPAN_S as f32);
    let (left, right) = ((SPAN_S - 75) as f32, (SPAN_S - 30) as f32);
    assert!((x0 - left).abs() <= 2.0 && (x1 - right).abs() <= 2.0, "band at {x0}..{x1} s");
    assert!(b.when.ends_with("ago") && b.when.contains("1m 1"), "{}", b.when);
    // The long frames breach the warning rule; CPU never breaches.
    assert_eq!(snap.charts[1].bands.iter().map(|b| b.severity).collect::<Vec<_>>(), [Severity::Warning]);
    assert!(snap.charts[2].bands.is_empty(), "{:?}", snap.charts[2].bands);
    // Limits in the metric's unit are drawn; a per-minute limit isn't.
    assert_eq!(fps.limits.len(), 1);
    assert!((fps.limits[0].0 as f64 - (55.0 - fps.lo) / (fps.hi - fps.lo)).abs() < 1e-4);
    assert!(snap.charts[1].limits.is_empty(), "frames.long per_min isn't in frames");
    assert_eq!(snap.charts[2].limits.len(), 1, "cpu.pct mean is in %");
    assert_eq!(fps.last, Some(60.0));
    assert!(fps.points.iter().all(|&[x, y]| (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)));
}

#[test]
fn a_breach_only_in_the_minute_before_the_left_edge_is_judged_on_a_full_window() {
    // 10 slow seconds with long frames, ending exactly at the chart's left edge; everything after
    // is smooth. The window before the edge is fetched, so the first step sees all of them.
    let from = NOW - SPAN_S * 1000;
    let (mut fps, mut long, mut cpu) = (Vec::new(), Vec::new(), Vec::new());
    let mut t = from - WINDOW_S * 1000;
    while t <= NOW {
        let janky = t > from - 10_000 && t <= from;
        let p = |v: f64| json!({"t": t, "min": v, "max": v, "mean": v, "p95": v, "count": 1});
        fps.push(p(if janky { 40.0 } else { 60.0 }));
        long.push(p(if janky { 1.0 } else { 0.0 }));
        cpu.push(p(35.0));
        t += 1000;
    }
    let series = json!({"device": "fixture", "from": from - WINDOW_S * 1000, "to": NOW, "records": [], "series": [
        {"metric": "frames.fps", "unit": "frames/s", "points": fps},
        {"metric": "frames.long", "unit": "frames", "points": long},
        {"metric": "cpu.pct", "unit": "%", "points": cpu},
    ]});
    let snap = build(Platform::Android, Range::DEFAULT, &Answers::new(check_ok(), Ok(series)));
    // 10 slow seconds of a 60 s window leave the median at 60: no fps breach at the edge.
    assert!(snap.charts[0].bands.is_empty(), "{:?}", snap.charts[0].bands);
    // 10 long frames in the window breach the per-minute warning from the edge itself.
    let long = &snap.charts[1];
    assert_eq!(long.bands.len(), 1, "{:?}", long.bands);
    assert_eq!(long.bands[0].x0, 0.0, "the band opens at the left edge");
    assert!(long.bands[0].x1 > 0.05, "{}", long.bands[0].x1);
}

#[test]
fn a_smooth_window_has_no_markers() {
    let snap = build(Platform::Android, Range::DEFAULT, &Answers::new(check_ok(), Ok(fixture(NOW, 0, 0))));
    assert!(snap.charts.iter().all(|c| c.bands.is_empty() && c.records.is_empty()), "{:?}", snap.charts);
    assert_eq!(snap.line.verdict, Verdict::Pass);
}

#[test]
fn a_breach_record_is_a_tick_on_the_charts_of_the_rules_it_breached() {
    let mut series = fixture(NOW, 0, 0);
    series["records"] = json!([
        {"id": "budget_breach-1", "kind": "budget_breach", "t0": NOW - 120_000, "t1": NOW - 60_000,
         "summary": {"breached": ["frames.fps p50 >= 55 error"]}},
        {"id": "trace-1", "kind": "trace", "t0": NOW - 100_000, "t1": NOW - 90_000, "summary": {}},
    ]);
    let snap = build(Platform::Android, Range::DEFAULT, &Answers::new(check_ok(), Ok(series)));
    let fps = &snap.charts[0];
    assert_eq!(fps.records.len(), 1, "only the breach record");
    assert!((fps.records[0].x - (1.0 - 60.0 / SPAN_S as f32)).abs() < 1e-4, "at its end, a minute before now: {}", fps.records[0].x);
    assert!(fps.records[0].help.contains("budget_breach-1") && fps.records[0].help.contains("frames.fps p50 >= 55"));
    assert!(snap.charts[1].records.is_empty() && snap.charts[2].records.is_empty());
}

#[test]
fn a_series_that_cant_be_read_says_why_and_keeps_the_line() {
    let snap = build(Platform::Ios, Range::DEFAULT, &Answers::new(check_ok(), Err("store locked".into())));
    assert_eq!(snap.series_error.as_deref(), Some("store locked"));
    assert_eq!(snap.line.verdict, Verdict::Pass);
    assert!(snap.charts.iter().all(|c| c.points.is_empty() && c.last.is_none() && c.bands.is_empty()));
}

#[test]
fn every_record_is_a_marker_at_its_span_whatever_its_kind() {
    let mut series = fixture(NOW, 0, 0);
    series["records"] = records_fixture(NOW, SPAN_S);
    let snap = build(Platform::Android, Range::DEFAULT, &Answers::new(check_ok(), Ok(series)));
    let kinds: Vec<&str> = snap.markers.iter().map(|m| m.kind.as_str()).collect();
    assert_eq!(kinds, sim_core::perf::record::KINDS, "a marker per record, every kind the store keeps, in time order");
    for m in &snap.markers {
        assert!(0.0 <= m.x0 && m.x0 <= m.x1 && m.x1 <= 1.0, "{m:?}");
        assert!(m.help.contains(&m.id) && m.label.ends_with("ago"), "{m:?}");
    }
    // A span is drawn where it was: a trace from 4 to 3 minutes before now.
    let mut series = fixture(NOW, 0, 0);
    series["records"] = json!([
        {"id": "trace-1", "kind": "trace", "app": "com.example", "t0": NOW - 240_000, "t1": NOW - 180_000, "open_with": "perfetto", "summary": {}},
        {"id": "hang-1", "kind": "hang", "t0": NOW - 30_000, "t1": NOW - 30_000, "summary": {}},
        {"id": "old-1", "kind": "audit", "t0": NOW - (SPAN_S + 100) * 1000, "t1": NOW - (SPAN_S + 50) * 1000, "summary": {}},
        {"id": "edge-1", "kind": "hprof", "t0": NOW - (SPAN_S + 10) * 1000, "t1": NOW - (SPAN_S - 10) * 1000, "summary": {}},
    ]);
    let snap = build(Platform::Android, Range::DEFAULT, &Answers::new(check_ok(), Ok(series)));
    let ids: Vec<&str> = snap.markers.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["edge-1", "trace-1", "hang-1"], "a record wholly before the span isn't drawn");
    let span = SPAN_S as f32;
    let trace = &snap.markers[1];
    assert!((trace.x0 - (1.0 - 240.0 / span)).abs() < 1e-4 && (trace.x1 - (1.0 - 180.0 / span)).abs() < 1e-4, "{trace:?}");
    assert!(trace.help.contains("com.example") && trace.help.contains("perfetto"), "{}", trace.help);
    assert_eq!(trace.label, "Trace, 4m 00s to 3m 00s ago");
    assert_eq!(snap.markers[2].x0, snap.markers[2].x1, "an instant is a point");
    assert_eq!(
        (snap.markers[0].x0, snap.markers[0].label.as_str()),
        (0.0, "Heap dump, 15m 10s to 14m 50s ago"),
        "clipped at the left edge"
    );
}

#[test]
fn a_range_past_fifteen_minutes_scans_breaches_on_the_raw_fifteen() {
    // The hour's chart is 10 s points; the breach scan reads the raw last 15 minutes beside it.
    let chart = json!({"device": "pixel", "from": NOW - 3_600_000, "to": NOW, "records": [], "series": [
        {"metric": "frames.fps", "unit": "frames/s", "points": (0..=360).map(|i| json!({"t": NOW - 3_600_000 + i * 10_000, "mean": 60.0})).collect::<Vec<_>>()},
    ]});
    let answers = Answers { check: check_ok(), series: Ok(chart), scan: Some(Ok(fixture(NOW, 45, 60))) };
    let snap = build(Platform::Android, Range::H1, &answers);
    let fps = &snap.charts[0];
    assert_eq!(fps.points.len(), 361, "the chart is the 10 s series");
    assert_eq!(fps.bands.len(), 1, "the breach comes from the raw scan: {:?}", fps.bands);
    let (x0, x1) = (fps.bands[0].x0 * 3600.0, fps.bands[0].x1 * 3600.0);
    assert!((x0 - 3525.0).abs() <= 2.0 && (x1 - 3570.0).abs() <= 2.0, "on the hour's axis: {x0}..{x1}");
    assert_eq!(snap.range, Range::H1);
}

#[test]
fn a_breach_scan_that_cant_be_read_says_why_and_keeps_the_charts() {
    let answers = Answers { check: check_ok(), series: Ok(fixture(NOW, 0, 0)), scan: Some(Err("store locked".into())) };
    let snap = build(Platform::Android, Range::H1, &answers);
    assert!(snap.charts[0].bands.is_empty() && !snap.charts[0].points.is_empty(), "the chart, no bands");
    let why = snap.series_error.as_deref().unwrap_or_default();
    assert!(why.contains("breaches") && why.contains("store locked"), "says the bands are missing and why: {why:?}");
}

#[test]
fn ranges_say_what_they_span_and_ask() {
    let all: Vec<(&str, i64, i64)> = Range::ALL.iter().map(|r| (r.label(), r.secs(), r.step_s())).collect();
    assert_eq!(all, [("1 m", 60, 1), ("15 m", 900, 1), ("1 h", 3600, 10), ("24 h", 86_400, 60)]);
    assert_eq!(Range::default(), Range::M15);
    assert_eq!(ago(3_725_000), "1h 02m", "an hour or more in hours and minutes");
}

// ----- the worker's calls -----------------------------------------------------------------------

static CALLS: Mutex<Vec<(String, Value, Option<String>)>> = Mutex::new(Vec::new());

/// Records each call with the thread it ran on, and answers like a store with a breaching minute.
fn fake(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let thread = std::thread::current().name().map(str::to_owned);
    if let Ok(mut c) = CALLS.lock() {
        c.push((method.to_owned(), p.clone(), thread));
    }
    match method {
        "perf_check" => Ok(json!({"verdict": "pass", "results": [outcome("frames.fps p50 >= 55 error", "fail", 40.0, 55.0)]})),
        "perf_series" => Ok(fixture(NOW, 45, 0)),
        m => Err(format!("unexpected {m}")),
    }
}

fn job(device: &str, budget: Option<PathBuf>) -> Job {
    Job { device: device.into(), platform: Platform::Android, form_factor: Some(FormFactor::Phone), budget, range: Range::DEFAULT }
}

#[test]
fn a_check_asks_never_to_record_and_reads_the_budgets_metrics() {
    fn answer(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        match method {
            "perf_check" => {
                assert_eq!(p["fail_on"], "never", "a pane left open writes no record a second");
                assert_eq!((p["last_s"].as_i64(), p["platform"].as_str()), (Some(WINDOW_S), Some("android")));
                assert_eq!((p["device"].as_str(), p["form_factor"].as_str()), (Some("check-pixel"), Some("phone")));
                assert_eq!(p["budget"], DEFAULT_BUDGET);
                Ok(json!({"results": []}))
            }
            "perf_series" => {
                assert_eq!(p["metrics"], json!(["frames.fps", "frames.long", "cpu.pct", "frames.still"]));
                assert_eq!(
                    (p["last_s"].as_i64(), p["step_s"].as_i64()),
                    (Some(SPAN_S + WINDOW_S), Some(1)),
                    "the default range and the window before it, a second apart"
                );
                Ok(fixture(NOW, 0, 0))
            }
            m => Err(format!("unexpected {m}")),
        }
    }
    let snap = run(answer, &mut Session::default(), &job("check-pixel", None), NOW);
    assert_eq!((snap.device.as_str(), snap.budget.as_str()), ("check-pixel", "Default budget"));
    assert_eq!(snap.charts.len(), 3);
}

#[test]
fn a_budget_file_is_read_and_its_errors_are_the_line() {
    let dir = std::env::temp_dir().join(format!("simee-perf-pane-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let file = dir.join("budget.toml");
    std::fs::write(&file, "rules = [\"mem.footprint max <= 900\"]\n").expect("write");
    fn answer(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        match method {
            "perf_check" => {
                assert!(p["budget"].as_str().is_some_and(|b| b.contains("mem.footprint")), "the file's text, inline");
                Ok(json!({"results": []}))
            }
            _ => Ok(json!({"series": [], "records": []})),
        }
    }
    let snap = run(answer, &mut Session::default(), &job("p", Some(file.clone())), NOW);
    assert_eq!(snap.charts.iter().map(|c| c.metric.as_str()).collect::<Vec<_>>(), ["mem.footprint"]);
    assert!(snap.budget.contains("budget.toml"));

    std::fs::write(&file, "rules = [\"not a rule\"]\n").expect("write");
    let bad = run(answer, &mut Session::default(), &job("p", Some(file.clone())), NOW);
    assert_eq!(bad.line.verdict, Verdict::Error);
    assert!(bad.line.text.starts_with("Can't check:") && bad.charts.is_empty(), "{}", bad.line.text);

    let missing = run(answer, &mut Session::default(), &job("p", Some(dir.join("gone.toml"))), NOW);
    assert!(missing.line.text.contains("can't read the budget"), "{}", missing.line.text);
    let _ = std::fs::remove_dir_all(&dir);
}

// ----- pacing -----------------------------------------------------------------------------------

#[test]
fn the_pacer_asks_at_most_once_a_second_and_one_at_a_time() {
    let mut p = Pacer::default();
    assert!(p.due(0.0));
    p.ask(0.0);
    assert!(!p.due(5.0), "one at a time");
    assert_eq!(p.wake_in(5.0), None, "the worker wakes the window when it lands");
    p.landed();
    p = Pacer { asked: Some(10.0), in_flight: false };
    assert!(!p.due(10.5));
    assert_eq!(p.wake_in(10.5), Some(0.5));
    assert!(p.due(11.0));
}

/// Polls `perf` until the worker's snapshot lands (or 5 s pass).
fn until_landed(perf: &mut Perf, at: f64, want: Want<'_>) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if perf.tick(at, Some(want)).0 {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn checks_run_on_the_worker_at_most_once_a_second_and_only_while_shown() {
    static WAKES: AtomicUsize = AtomicUsize::new(0);
    let mut perf = Perf::with_call(fake);
    let want = Want { device: "paced-pixel", platform: Platform::Android, form_factor: None, budget: None };
    // Hidden, and with no window to wake, nothing is asked for.
    assert_eq!(perf.tick(0.0, None), (false, None));
    assert_eq!(perf.tick(0.0, Some(want)).1, None, "no worker in a headless window");
    assert_eq!(perf.sent, 0);
    perf.connect(Arc::new(|| {
        WAKES.fetch_add(1, Ordering::SeqCst);
    }));
    perf.tick(0.0, Some(want));
    assert_eq!(perf.sent, 1, "the first check goes at once");
    assert!(until_landed(&mut perf, 0.2, want), "the snapshot lands");
    assert!(WAKES.load(Ordering::SeqCst) >= 1, "the worker woke the window");
    let snap = perf.snapshot.as_ref().expect("applied");
    assert_eq!((snap.device.as_str(), snap.line.verdict), ("paced-pixel", Verdict::Fail));
    assert_eq!(snap.charts[0].bands.len(), 1, "the breach is marked");
    assert_eq!(perf.generation, 1);
    // Within the second, no second check; hidden, none at all.
    for t in [0.3, 0.6, 0.9] {
        perf.tick(t, Some(want));
    }
    perf.tick(5.0, None);
    assert_eq!(perf.sent, 1);
    perf.tick(1.0, Some(want));
    assert_eq!(perf.sent, 2, "a second later, the next");
    let start = Instant::now();
    while perf.pacer.in_flight && start.elapsed() < Duration::from_secs(5) {
        perf.tick(1.1, Some(want));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!perf.pacer.in_flight, "the second check landed");
    assert_eq!(perf.generation, 1, "the same answer changes nothing on screen");
    let calls = CALLS.lock().expect("calls").clone();
    let mine: Vec<&(String, Value, Option<String>)> = calls.iter().filter(|(_, p, _)| p["device"] == "paced-pixel").collect();
    assert!(mine.len() >= 2 && mine.iter().all(|(_, _, thread)| thread.as_deref() == Some("simee-perf")), "{mine:?}");
}

#[test]
fn another_device_starts_empty_and_a_late_answer_for_the_old_one_is_dropped() {
    let mut perf = Perf::with_call(fake);
    perf.asked_for = Some("a".into());
    assert!(perf.apply(Snapshot::failed("a", "Default budget".into(), "x".into())));
    let want = Want { device: "b", platform: Platform::Ios, form_factor: None, budget: None };
    let (changed, _) = perf.tick(0.0, Some(want));
    assert!(changed && perf.snapshot.is_none(), "b's pane starts empty");
    assert!(!perf.apply(Snapshot::failed("a", "Default budget".into(), "late".into())), "a's answer isn't b's");
    assert!(perf.snapshot.is_none());
}

#[test]
fn the_range_changes_what_perf_series_is_asked() {
    thread_local! {
        static ASKED: std::cell::RefCell<Vec<(i64, i64)>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    fn answer(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        match method {
            "perf_check" => Ok(json!({"results": []})),
            "perf_series" => {
                assert_eq!(p["metrics"], json!(["frames.fps", "frames.long", "cpu.pct", "frames.still"]));
                ASKED.with(|a| a.borrow_mut().push((p["last_s"].as_i64().unwrap_or(-1), p["step_s"].as_i64().unwrap_or(-1))));
                Ok(fixture(NOW, 0, 0))
            }
            m => Err(format!("unexpected {m}")),
        }
    }
    let mut asked = Vec::new();
    for range in Range::ALL {
        let job = Job { range, ..job("ranged", None) };
        let snap = run(answer, &mut Session::default(), &job, NOW);
        assert_eq!(snap.range, range);
        asked.push(ASKED.with(|a| std::mem::take(&mut *a.borrow_mut())));
    }
    assert_eq!(
        asked,
        [
            vec![(60 + WINDOW_S, 1)],
            vec![(900 + WINDOW_S, 1)],
            vec![(3600, 10), (SCAN_S + WINDOW_S, 1)],
            vec![(86_400, 60), (SCAN_S + WINDOW_S, 1)],
        ],
        "a raw range is one call with the window before it; a longer one is its tier's points and the raw scan"
    );
}

#[test]
fn a_new_range_is_asked_for_at_once_and_the_old_ranges_answer_is_dropped() {
    let mut perf = Perf::with_call(fake);
    let want = Want { device: "ranged-pixel", platform: Platform::Android, form_factor: None, budget: None };
    perf.tick(0.0, Some(want));
    perf.pacer = Pacer { asked: Some(0.0), in_flight: false };
    let old = Snapshot { range: Range::DEFAULT, ..Snapshot::failed("ranged-pixel", "Default budget".into(), "x".into()) };
    assert!(perf.apply(old.clone()));
    assert!(perf.set_range(Range::H24), "a new range changes the pane");
    assert!(!perf.set_range(Range::H24), "the same one doesn't");
    assert_eq!(perf.range, Range::H24);
    assert!(perf.snapshot.is_none(), "the old range's charts go");
    assert!(perf.pacer.due(0.1), "the next poll asks at once");
    assert!(!perf.apply(old), "an answer for the old range is dropped");
}

// ----- the window -------------------------------------------------------------------------------

mod window {
    use super::super::*;
    use super::{NOW, SPAN_S};
    use rune::{Env, Runtime};
    use std::time::Instant;

    fn runtime(scene: fn(&mut State)) -> Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::view::view, (1340.0, 870.0), Env::new(true, 2.0));
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        rt
    }

    fn info(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
    }

    #[test]
    fn the_breach_scene_fails_and_marks_the_charts() {
        let rt = runtime(breach_scene);
        let host = info(&rt, "pane-host").expect("the sidebar").rect;
        let verdict = info(&rt, "perf-verdict").expect("the line");
        assert!(verdict.label.as_deref().is_some_and(|l| l.starts_with("Fail · frames.fps p50 >= 55 error")), "{:?}", verdict.label);
        assert!(verdict.rect[0] >= host[0] - 0.5, "in the sidebar");
        for key in
            ["perf-plot:frames.fps", "perf-plot:frames.long", "perf-plot:cpu.pct", "perf-breach:frames.fps:0", "perf-breach:frames.long:0"]
        {
            let e = info(&rt, key).unwrap_or_else(|| panic!("{key}"));
            assert!(e.rect[0] >= host[0] - 0.5 && e.rect[0] + e.rect[2] <= host[0] + host[2] + 0.5, "{key} fits the sidebar");
        }
        assert!(info(&rt, "perf-breach:cpu.pct:0").is_none(), "CPU held");
        let plot = info(&rt, "perf-plot:frames.fps").expect("plot");
        assert!(plot.help.as_deref().is_some_and(|h| h.contains("Breached")), "{:?}", plot.help);
    }

    #[test]
    fn the_pass_scene_passes_with_no_markers() {
        let rt = runtime(pass_scene);
        let verdict = info(&rt, "perf-verdict").expect("the line");
        assert_eq!(verdict.label.as_deref(), Some("Pass · 3 of 3 rules"));
        assert!(info(&rt, "perf-plot:frames.fps").is_some());
        assert!(rt.elements().iter().all(|e| !e.key.as_deref().is_some_and(|k| k.starts_with("perf-breach:"))));
    }

    static OPENED: Mutex<Vec<Value>> = Mutex::new(Vec::new());

    fn opener(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        if method == "perf_record_open" {
            OPENED.lock().expect("opened").push(p.clone());
            return Ok(json!({"opened": true}));
        }
        Err(format!("unexpected {method}"))
    }

    fn click(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
    }

    #[test]
    fn the_records_scene_draws_a_marker_per_kind_in_the_sidebar() {
        let rt = runtime(records_scene);
        let host = info(&rt, "pane-host").expect("the sidebar").rect;
        let lane = info(&rt, "perf-markers").expect("the records lane").rect;
        let markers: Vec<rune::ElementInfo> =
            rt.elements().into_iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("perf-marker:"))).collect();
        assert_eq!(markers.len(), sim_core::perf::record::KINDS.len(), "one per kind");
        for m in &markers {
            assert!(m.rect[0] >= lane[0] - 0.5 && m.rect[0] + m.rect[2] <= lane[0] + lane[2] + 0.5, "{:?} in the lane", m.key);
            assert!(m.rect[0] >= host[0] - 0.5 && m.rect[0] + m.rect[2] <= host[0] + host[2] + 0.5, "{:?} in the sidebar", m.key);
            assert!(m.help.as_deref().is_some_and(|h| h.contains("perf_record_open")), "{:?}", m.help);
        }
        let shown = |key: &str| info(&rt, key).and_then(|e| e.help).is_some_and(|h| h.starts_with("The charts show"));
        assert!(shown("perf-range:15m") && !shown("perf-range:1h"), "the default range is the one shown");
    }

    #[test]
    fn clicking_a_marker_opens_its_record() {
        let mut rt = runtime(records_scene);
        rt.state.api = opener;
        rt.poll = Some(crate::poll);
        let id = format!("hang-{}-a1b2c3", records_t0(NOW, SPAN_S, "hang"));
        click(&mut rt, &format!("perf-marker:{id}"));
        let start = Instant::now();
        while !OPENED.lock().expect("opened").iter().any(|p| p["id"] == id.as_str()) && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(OPENED.lock().expect("opened").contains(&json!({"id": id})), "perf_record_open {{id}} was sent");
        let start = Instant::now();
        while !rt.state.status.as_deref().is_some_and(|l| l.starts_with("Opened")) && start.elapsed() < Duration::from_secs(5) {
            rt.frame(1.0 / 60.0);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(rt.state.status.as_deref(), Some(format!("Opened perf record {id}").as_str()));
    }

    #[test]
    fn a_range_chip_changes_the_range() {
        let mut rt = runtime(records_scene);
        click(&mut rt, "perf-range:1h");
        assert_eq!(rt.state.perf.range, Range::H1);
        let help = info(&rt, "perf-range:1h").and_then(|e| e.help);
        assert_eq!(help.as_deref(), Some("The charts show the last hour"));
        assert!(info(&rt, "perf-waiting").is_some(), "the hour's charts are asked for");
    }

    #[test]
    fn the_pane_asks_only_while_it_is_on_screen() {
        let mut s = crate::init();
        crate::sidebar::scene(&mut s, PaneId::Performance, true, true);
        s.visible = true;
        assert!(want(&s).is_some_and(|w| w.device == s.selected.as_deref().unwrap_or_default()), "on screen: the selected device");
        s.visible = false;
        assert!(want(&s).is_none(), "a hidden window asks for nothing");
        s.visible = true;
        crate::sidebar::select(&mut s, PaneId::Logs, crate::panes::Cause::Key);
        assert!(want(&s).is_none(), "another pane asks for nothing");
    }
}

mod sampling {
    use super::*;
    use std::sync::Mutex;

    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// Logs `start x` now and `stop x` when the handle drops.
    struct Guard(String);

    impl Drop for Guard {
        fn drop(&mut self) {
            LOG.lock().expect("log").push(format!("stop {}", self.0));
        }
    }

    fn start(device: &str) -> Box<dyn std::any::Any + Send> {
        LOG.lock().expect("log").push(format!("start {device}"));
        Box::new(Guard(device.to_owned()))
    }

    fn mine(prefix: &str) -> Vec<String> {
        LOG.lock().expect("log").iter().filter(|l| l.ends_with(prefix)).cloned().collect()
    }

    fn live() -> Perf {
        let mut perf = Perf::with_call(fake).with_start(start);
        perf.connect(Arc::new(|| {}));
        perf
    }

    fn want(device: &str) -> Want<'_> {
        Want { device, platform: Platform::Android, form_factor: None, budget: None }
    }

    #[test]
    fn showing_the_pane_samples_one_device_once() {
        let mut perf = live();
        for t in [0.0, 1.0, 2.0] {
            perf.tick(t, Some(want("sa-one")));
        }
        assert_eq!(mine("sa-one"), ["start sa-one"]);
        assert_eq!((perf.sampling(), perf.sampled), (Some("sa-one"), 1));
    }

    #[test]
    fn hiding_the_pane_stops_it_after_the_linger_and_a_quick_return_keeps_it() {
        let mut perf = live();
        perf.tick(0.0, Some(want("sa-two")));
        let (_, wake) = perf.tick(1.0, None);
        assert_eq!(wake, Some(LINGER), "a wake for when it stops");
        perf.tick(1.0 + LINGER - 0.1, Some(want("sa-two")));
        perf.tick(2.0 + LINGER, None);
        assert_eq!(mine("sa-two"), ["start sa-two"], "back in time: not restarted, not stopped");
        perf.tick(2.0 + LINGER * 2.0, None);
        assert_eq!(mine("sa-two"), ["start sa-two", "stop sa-two"]);
        assert_eq!(perf.sampling(), None);
    }

    #[test]
    fn another_device_moves_the_sampler_and_stops_the_old_one_first() {
        let mut perf = live();
        perf.tick(0.0, Some(want("sa-three")));
        perf.tick(1.0, Some(want("sa-four")));
        assert_eq!(mine("sa-three"), ["start sa-three", "stop sa-three"]);
        assert_eq!(mine("sa-four"), ["start sa-four"]);
        assert_eq!(perf.sampling(), Some("sa-four"));
    }

    #[test]
    fn a_headless_window_never_samples() {
        let mut perf = Perf::with_call(fake).with_start(start);
        perf.tick(0.0, Some(want("sa-five")));
        assert!(mine("sa-five").is_empty() && perf.sampling().is_none());
    }

    #[test]
    fn nothing_sampled_yet_says_collecting() {
        let answers = Answers::new(
            Ok(json!({"results": [{"rule": "frames.fps", "verdict": "not_evaluated", "reason": "no samples"}]})),
            Ok(json!({"series": [], "to": 1_000_000})),
        );
        let snap = Snapshot::build("d", "b".into(), &rules(), Platform::Android, Range::DEFAULT, &answers, 1_000_000);
        assert_eq!((snap.line.verdict, snap.line.text.as_str()), (Verdict::NotEvaluated, "Collecting…"));
    }

    fn few(rule: &str, metric: &str, samples: u64) -> Value {
        json!({"rule": rule, "metric": metric, "verdict": "not_evaluated", "samples": samples,
            "reason": format!("too few samples: {samples} of `{metric}` in the window, under 10 (`min_samples`)")})
    }

    #[test]
    fn too_few_samples_say_collecting_with_the_count_not_not_evaluated() {
        let l = line(&Ok(
            json!({"results": [few("frames.fps p50 >= 55 error", "frames.fps", 4), few("cpu.pct mean <= 80 warning", "cpu.pct", 3)]}),
        ));
        assert_eq!(l.verdict, Verdict::NotEvaluated);
        assert_eq!(l.text, "Collecting… 4 of 10 samples before the budget is judged");
        // A rule that can't be judged for another reason still leads with it.
        let other = json!({"rule": "frames.fps p50 >= 55 error", "verdict": "not_evaluated", "reason": "an Android-only metric"});
        assert!(line(&Ok(json!({"results": [few("a", "cpu.pct", 4), other]}))).text.starts_with("Not evaluated"));
        // Enough samples judge it.
        let judged = line(&Ok(json!({"results": [outcome("frames.fps p50 >= 55 error", "pass", 60.0, 55.0)]})));
        assert_eq!(judged.verdict, Verdict::Pass);
    }

    fn series_with(metric: &str, n: i64) -> Value {
        let pts: Vec<Value> =
            (0..n).map(|i| json!({"t": NOW - i * 1000, "min": 1.0, "max": 1.0, "mean": 1.0, "p95": 1.0, "count": 1})).collect();
        json!({"to": NOW, "records": [], "series": [{"metric": metric, "unit": "%", "points": pts}]})
    }

    fn build(check: Value, series: Value) -> Snapshot {
        Snapshot::build("d", "b".into(), &rules(), Platform::Ios, Range::DEFAULT, &Answers::new(Ok(check), Ok(series)), NOW)
    }

    fn missing(metric: &str, reason: &str) -> Value {
        json!({"rule": format!("{metric} mean <= 1"), "metric": metric, "verdict": "not_evaluated", "reason": reason})
    }

    #[test]
    fn a_chart_with_no_readable_source_says_so_alone() {
        // Frames are sampled (long has points), but fps never shows up.
        let nothing = "no `frames.fps` samples in the window: nothing recorded it";
        let check = json!({"results": [missing("frames.fps", nothing), outcome("frames.long per_min <= 3 warning", "pass", 1.0, 3.0)]});
        let snap = build(check.clone(), series_with("frames.long", 20));
        let by = |m: &str| snap.charts.iter().find(|c| c.metric == m).expect("chart").unreadable.clone();
        assert_eq!(by("frames.fps").as_deref(), Some("this device reports no samples of it"));
        assert_eq!(by("frames.long"), None, "the chart with a series is drawn as ever");
        // Nothing sampled anywhere is only not recorded yet: no chart claims it can't be read.
        let yet = build(check, json!({"series": [], "to": NOW}));
        assert!(yet.charts.iter().all(|c| c.unreadable.is_none()), "{:?}", yet.charts);
    }

    /// The pane's sampler records frames only: once they arrive, CPU is unrecorded, not unreadable,
    /// and the line counts the frame samples instead of leading with CPU's reason.
    #[test]
    fn a_metric_the_pane_does_not_sample_is_not_unreadable_and_the_line_counts() {
        let cpu = "no `cpu.pct` samples in the window: nothing recorded it";
        let check = json!({"results": [few("frames.fps p50 >= 55 error", "frames.fps", 4), missing("cpu.pct", cpu)]});
        let mut series = series_with("frames.fps", 4);
        series["series"].as_array_mut().expect("series").push(json!({"metric": "cpu.pct", "points": []}));
        let snap = build(check, series);
        assert!(snap.charts.iter().all(|c| c.unreadable.is_none()), "{:?}", snap.charts);
        assert_eq!(snap.line.text, "Collecting… 4 of 10 samples before the budget is judged");
    }

    #[test]
    fn a_platform_gap_is_named_before_any_sample() {
        let why = "`frames.fps`: an Android-only metric: iOS devices don't record it";
        let snap = build(json!({"results": [missing("frames.fps", why)]}), json!({"series": [], "to": NOW}));
        let c = snap.charts.iter().find(|c| c.metric == "frames.fps").expect("chart");
        assert_eq!(c.unreadable.as_deref(), Some("an Android-only metric: iOS devices don't record it"));
    }
}
