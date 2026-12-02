use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

const NOW: i64 = 1_796_000_000_000;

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

fn check_ok() -> Result<Value, String> {
    Ok(json!({"results": [outcome("frames.fps p50 >= 55 error", "pass", 60.0, 55.0)]}))
}

#[test]
fn a_breach_is_marked_on_its_metrics_chart_where_it_happened() {
    // 45 s at 40 fps ending a minute before now.
    let series = fixture(NOW, 45, 60);
    let snap = Snapshot::build("pixel", "Default budget".into(), &rules(), Platform::Android, &check_ok(), &Ok(series), NOW);
    let metrics: Vec<&str> = snap.charts.iter().map(|c| c.metric.as_str()).collect();
    assert_eq!(metrics, ["frames.fps", "frames.long", "cpu.pct"], "a chart per metric the budget names, in its order");
    let fps = &snap.charts[0];
    assert_eq!(fps.points.len() as i64, SPAN_S + 1, "a point a second over five minutes");
    assert_eq!(fps.bands.len(), 1, "{:?}", fps.bands);
    let b = &fps.bands[0];
    assert_eq!((b.rule.as_str(), b.severity), ("frames.fps p50 >= 55 error", Severity::Error));
    // The window's median turns at 30 slow seconds and back 30 s after they end (a minute window,
    // 1 s steps), so the band runs from about 75 s to 30 s before now on a 300 s axis.
    let (x0, x1) = (b.x0 * SPAN_S as f32, b.x1 * SPAN_S as f32);
    assert!((x0 - 225.0).abs() <= 2.0 && (x1 - 270.0).abs() <= 2.0, "band at {x0}..{x1} s");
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
    let snap = Snapshot::build("pixel", "Default budget".into(), &rules(), Platform::Android, &check_ok(), &Ok(series), NOW);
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
    let snap = Snapshot::build("pixel", "Default budget".into(), &rules(), Platform::Android, &check_ok(), &Ok(fixture(NOW, 0, 0)), NOW);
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
    let snap = Snapshot::build("pixel", "Default budget".into(), &rules(), Platform::Android, &check_ok(), &Ok(series), NOW);
    let fps = &snap.charts[0];
    assert_eq!(fps.records.len(), 1, "only the breach record");
    assert!((fps.records[0].x - 0.8).abs() < 1e-4, "at its end, a minute before now: {}", fps.records[0].x);
    assert!(fps.records[0].help.contains("budget_breach-1") && fps.records[0].help.contains("frames.fps p50 >= 55"));
    assert!(snap.charts[1].records.is_empty() && snap.charts[2].records.is_empty());
}

#[test]
fn a_series_that_cant_be_read_says_why_and_keeps_the_line() {
    let snap = Snapshot::build("pixel", "Default budget".into(), &rules(), Platform::Ios, &check_ok(), &Err("store locked".into()), NOW);
    assert_eq!(snap.series_error.as_deref(), Some("store locked"));
    assert_eq!(snap.line.verdict, Verdict::Pass);
    assert!(snap.charts.iter().all(|c| c.points.is_empty() && c.last.is_none() && c.bands.is_empty()));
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
    Job { device: device.into(), platform: Platform::Android, form_factor: Some(FormFactor::Phone), budget }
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
                assert_eq!(p["metrics"], json!(["frames.fps", "frames.long", "cpu.pct"]));
                assert_eq!(
                    (p["last_s"].as_i64(), p["step_s"].as_i64()),
                    (Some(SPAN_S + WINDOW_S), Some(1)),
                    "the chart's span and the window before it, a second apart"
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

// ----- the window -------------------------------------------------------------------------------

mod window {
    use super::super::*;
    use rune::{Env, Runtime};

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
