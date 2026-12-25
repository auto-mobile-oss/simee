use serde_json::json;

use super::*;
use crate::perf::baseline::MetricBaseline;

/// One sample a second from 0, as the frame monitor records them.
fn raw(values: &[f64]) -> Vec<Agg> {
    values.iter().enumerate().map(|(i, v)| Agg::sample(i as i64 * 1000, *v)).collect()
}

/// A minute of a smooth app (60 fps, no long frames, 12 ms p95 intervals, 20% CPU, a flat 200 MB),
/// or, with the toggle on, one that adds main-thread work: 40 to 46 fps, a long frame a second
/// in a sixth of them, 30 ms intervals, 85% CPU, memory growing 2x.
fn fixture(toggle: bool) -> Series {
    let n = 60;
    let wave = |i: usize, lo: f64, hi: f64| lo + (hi - lo) * ((i % 7) as f64 / 6.0);
    let mut s = Series::new();
    let fps: Vec<f64> = (0..n).map(|i| if toggle { wave(i, 40.0, 46.0) } else { wave(i, 59.0, 60.0) }).collect();
    let long: Vec<f64> = (0..n).map(|i| if toggle && i % 6 == 0 { 1.0 } else { 0.0 }).collect();
    let p95: Vec<f64> = (0..n).map(|i| if toggle { wave(i, 28.0, 32.0) } else { wave(i, 11.0, 13.0) }).collect();
    let cpu: Vec<f64> = (0..n).map(|i| if toggle { wave(i, 80.0, 90.0) } else { wave(i, 18.0, 22.0) }).collect();
    let mem: Vec<f64> = (0..n).map(|i| 200e6 * if toggle { 1.0 + i as f64 / (n - 1) as f64 } else { 1.0 }).collect();
    for (m, v) in [("frames.fps", fps), ("frames.long", long), ("frames.interval_p95_ms", p95), ("cpu.pct", cpu), ("mem.footprint", mem)] {
        s.insert(m.into(), (raw(&v), true));
    }
    s
}

/// The issue's example budget, as a check of an Android device at `now` 0 with no baseline.
const ISSUE_BUDGET: &str = r#"
app = "com.example.app"
rules = [
  "frames.fps p50 >= 55 error",
  "frames.long per_min <= 3 warning",
  "frames.interval_p95_ms <= 18",
  "mem.footprint growth <= 1.5x",
  "cpu.pct mean <= 80",
  "startup.cold p50 <= 800 ms",
]
"#;

fn android() -> Against<'static> {
    Against::new(Platform::Android, 0)
}

#[test]
fn every_rule_in_the_issue_parses() {
    let doc = Document::parse(ISSUE_BUDGET).expect("parse");
    assert_eq!(doc.budgets.len(), 1);
    assert_eq!(doc.budgets[0].app.as_deref(), Some("com.example.app"));
    let r = &doc.budgets[0].rules;
    assert_eq!(
        (r[0].metric.as_str(), r[0].stat, r[0].op, r[0].limit, r[0].severity),
        ("frames.fps", Stat::P50, Op::Ge, Limit::Value(55.0), Severity::Error)
    );
    assert_eq!((r[1].stat, r[1].limit, r[1].severity), (Stat::PerMin, Limit::Value(3.0), Severity::Warning));
    assert_eq!((r[2].stat, r[2].severity), (Stat::P50, Severity::Error), "the defaults: p50, error");
    assert_eq!((r[3].stat, r[3].limit), (Stat::Growth, Limit::Value(1.5)));
    assert_eq!((r[4].stat, r[4].op, r[4].limit), (Stat::Mean, Op::Le, Limit::Value(80.0)));
    assert_eq!(r[5].limit, Limit::Value(800.0));
    assert_eq!(r[0].text, "frames.fps p50 >= 55 error");
}

#[test]
fn limits_convert_to_the_metric_unit() {
    let limit = |line: &str| parse_rule(line).map(|r| r.limit);
    assert_eq!(limit("startup.cold p50 <= 0.8 s"), Ok(Limit::Value(800.0)));
    assert_eq!(limit("startup.cold p50 <= 800ms"), Ok(Limit::Value(800.0)));
    assert_eq!(limit("frames.idle_s mean <= 500 ms"), Ok(Limit::Value(0.5)));
    assert_eq!(limit("mem.footprint max <= 512 MiB"), Ok(Limit::Value(512.0 * 1024.0 * 1024.0)));
    assert_eq!(limit("mem.footprint max <= 1.5GB warning"), Ok(Limit::Value(1.5e9)));
    assert_eq!(limit("cpu.pct p95 < 90 %"), Ok(Limit::Value(90.0)));
    assert_eq!(limit("cpu.pct p50 <= 1.2x baseline"), Ok(Limit::Baseline(1.2)));
    assert_eq!(limit("frames.fps median > 0.9X BASELINE warning"), Ok(Limit::Baseline(0.9)));
    // The same rule as a table.
    let t = json!({"metric": "startup.cold", "op": "<=", "limit": "800 ms", "severity": "warning"});
    let r = rule_of_table(t.as_object().expect("table")).expect("table rule");
    assert_eq!((r.stat, r.limit, r.severity), (Stat::P50, Limit::Value(800.0), Severity::Warning));
    let t = json!({"metric": "cpu.pct", "stat": "p50", "op": "<=", "limit": 1.2, "unit": "x", "baseline": true});
    assert_eq!(rule_of_table(t.as_object().expect("table")).expect("baseline table").limit, Limit::Baseline(1.2));
}

#[test]
fn a_signpost_interval_is_a_time_in_ms_and_lower_is_better() {
    let m = "signpost.com_apple_uikit.updatecycle.updatesequence.ms";
    assert_eq!(metric_unit(m), Some("ms"));
    assert_eq!(lower_is_better(m), Some(true));
    assert_eq!(parse_rule(&format!("{m} p95 <= 0.5 s")).map(|r| r.limit), Ok(Limit::Value(500.0)));
    assert_eq!(parse_rule(&format!("{m} p95 <= 40ms")).map(|r| r.limit), Ok(Limit::Value(40.0)));
    // A neighbor that merely contains "ms" stays unknown.
    assert_eq!(metric_unit("native.ios.alarms"), None);
}

#[test]
fn a_bad_rule_says_what_is_wrong() {
    for (line, want) in [
        ("", "empty"),
        ("CPU mean <= 80", "isn't a metric name"),
        ("cpu.pct p42 <= 80", "isn't a statistic"),
        ("cpu.pct mean == 80", "isn't a comparison"),
        ("cpu.pct mean", "no comparison"),
        ("cpu.pct mean <=", "no limit"),
        ("cpu.pct mean <= lots", "isn't a number"),
        ("cpu.pct mean <= 80 fatal", "isn't a unit"),
        ("cpu.pct mean <= 80 error now", "after the severity"),
        ("cpu.pct mean <= 1.5x", "is a ratio"),
        ("cpu.pct mean <= 3 ms", "isn't recorded in ms or s"),
        ("frames.fps p50 >= 10 MB", "isn't recorded in bytes"),
        ("frames.fps p50 >= 50 %", "isn't one"),
        ("cpu.pct mean <= 80 baseline", "is a factor"),
        ("cpu.pct mean <= 0x baseline", "above 0"),
        ("mem.footprint growth <= 2 MB", "has no unit"),
    ] {
        let e = parse_rule(line).expect_err(line);
        assert!(e.contains(want), "{line}: {e}");
    }
    let t = json!({"metric": "cpu.pct", "op": "<=", "limit": 80, "level": "error"});
    assert!(rule_of_table(t.as_object().expect("t")).expect_err("unknown key").contains("unknown key `level`"));
    let t = json!({"metric": "cpu.pct", "limit": 80});
    assert!(rule_of_table(t.as_object().expect("t")).expect_err("no op").contains("needs `op`"));
}

#[test]
fn documents_in_toml_and_json_pick_budgets_by_app_and_form_factor() {
    let toml = r#"
description = "release gates"

[[budget]]
rules = ["cpu.pct mean <= 80"]

[[budget]]
app = "com.example.app"
form_factor = "phone"
rules = [
  "frames.fps p50 >= 55",
  { metric = "frames.long", stat = "per_min", op = "<=", limit = 3, severity = "warning" },
]

[[budget]]
app = "com.example.app"
form_factor = "watch"
[[budget.rules]]
metric = "frames.fps"
op = ">="
limit = 30
"#;
    let doc = Document::parse(toml).expect("toml");
    assert_eq!(doc.budgets.len(), 3);
    let names = |rules: Vec<Rule>| rules.into_iter().map(|r| r.text).collect::<Vec<_>>();
    assert_eq!(
        names(doc.rules_for(Some("com.example.app"), Some(FormFactor::Phone)).expect("phone")),
        ["cpu.pct mean <= 80", "frames.fps p50 >= 55", "frames.long per_min <= 3 warning"]
    );
    assert_eq!(
        names(doc.rules_for(Some("com.example.app"), Some(FormFactor::Watch)).expect("watch")),
        ["cpu.pct mean <= 80", "frames.fps >= 30"]
    );
    assert_eq!(names(doc.rules_for(None, None).expect("any app")), ["cpu.pct mean <= 80"]);

    let json = r#"{"budgets": [{"app": "com.x", "rules": ["frames.fps p50 >= 55"]}]}"#;
    let doc = Document::parse(json).expect("json");
    let e = doc.rules_for(Some("com.y"), None).expect_err("nothing applies");
    assert!(e.contains("no budget applies to app com.y") && e.contains("budgets for app com.x") && e.contains("pass the `app`"), "{e}");
    // A bare list of rules, and one budget table.
    assert_eq!(Document::parse(r#"["cpu.pct mean <= 80", "frames.fps >= 55"]"#).expect("list").budgets[0].rules.len(), 2);
    let one = Document::from_value(&json!({"form_factor": "car", "rules": "cpu.pct mean <= 80"})).expect("one");
    assert_eq!(one.budgets[0].form_factor, Some(FormFactor::Auto));
}

#[test]
fn a_bad_document_says_what_is_wrong() {
    for (text, want) in [
        ("rules = [", "isn't valid TOML"),
        ("{\"rules\": [", "isn't valid JSON"),
        ("app = \"x\"", "needs `rules`"),
        ("rules = []", "no rules"),
        ("rules = [\"cpu.pct mean <= 80\"]\nthreshold = 3", "unknown key `threshold`"),
        ("form_factor = \"toaster\"\nrules = [\"cpu.pct mean <= 80\"]", "isn't a form factor"),
        ("rules = [3]", "a line or a table"),
        ("app = \"x\"\n[[budget]]\nrules = [\"cpu.pct mean <= 80\"]", "inside a budget"),
        ("[budget]\napp = 3\nrules = [\"cpu.pct mean <= 80\"]", "app id"),
    ] {
        let e = Document::parse(text).expect_err(text);
        assert!(e.contains(want), "{text}: {e}");
    }
}

#[test]
fn the_toggle_passes_off_and_fails_on() {
    let rules = Document::parse(ISSUE_BUDGET).expect("parse").rules_for(Some("com.example.app"), None).expect("rules");
    let off = check(&rules, &fixture(false), android(), FailOn::Error);
    let verdicts = |r: &Report| r.results.iter().map(|o| (o.metric.clone(), o.verdict)).collect::<Vec<_>>();
    assert_eq!(off.verdict, Verdict::Pass, "{:#?}", off.results);
    assert!(off.passed);
    assert_eq!(off.counts["pass"], 5);
    assert_eq!(off.counts["not_evaluated"], 1, "startup.cold was never recorded");
    let startup = &off.results[5];
    assert_eq!((startup.value, startup.verdict), (None, Verdict::NotEvaluated));
    assert!(startup.reason.as_deref().is_some_and(|r| r.contains("no `startup.cold` samples")), "{startup:?}");

    let on = check(&rules, &fixture(true), android(), FailOn::Error);
    assert_eq!(on.verdict, Verdict::Fail);
    assert!(!on.passed);
    assert_eq!(
        verdicts(&on),
        [
            ("frames.fps".into(), Verdict::Fail),
            ("frames.long".into(), Verdict::Warn),
            ("frames.interval_p95_ms".into(), Verdict::Fail),
            ("mem.footprint".into(), Verdict::Fail),
            ("cpu.pct".into(), Verdict::Fail),
            ("startup.cold".into(), Verdict::NotEvaluated),
        ]
    );
    let fps = &on.results[0];
    assert_eq!((fps.limit, fps.unit.as_deref(), fps.samples, fps.exact), (Some(55.0), Some("frames/s"), 60, true));
    assert!(fps.value.is_some_and(|v| v < 47.0));
    assert_eq!(on.results[1].value, Some(10.0), "10 long frames in a minute");
    assert!(on.results[3].value.is_some_and(|g| g > 1.8), "{:?}", on.results[3].value);
}

#[test]
fn fail_on_picks_which_breaches_fail() {
    // Only the warning breaches: 10 long frames a minute against 3.
    let rules = [parse_rule("frames.long per_min <= 3 warning").expect("rule"), parse_rule("frames.fps p50 >= 30").expect("rule")];
    let on = fixture(true);
    assert_eq!(check(&rules, &on, android(), FailOn::Error).verdict, Verdict::Pass);
    assert_eq!(check(&rules, &on, android(), FailOn::Warning).verdict, Verdict::Fail);
    let never = check(&rules, &on, android(), FailOn::Never);
    assert_eq!((never.verdict, never.counts["warn"]), (Verdict::Pass, 1), "reported, not failed");
    // Nothing evaluated isn't a pass.
    let none = check(&rules, &Series::new(), android(), FailOn::Error);
    assert_eq!((none.verdict, none.passed), (Verdict::NotEvaluated, false));
}

#[test]
fn a_metric_the_platform_cannot_record_is_not_evaluated_with_why() {
    let rules =
        [parse_rule("native.android.jank_pct p50 <= 5").expect("rule"), parse_rule("native.ios.hitch_ms_per_s p50 <= 5").expect("rule")];
    let ios = Against::new(Platform::Ios, 0);
    let r = check(&rules, &Series::new(), ios, FailOn::Error);
    assert!(r.results[0].reason.as_deref().is_some_and(|w| w.contains("Android-only")), "{:?}", r.results[0]);
    assert!(r.results[1].reason.as_deref().is_some_and(|w| w.contains("no `native.ios.hitch_ms_per_s` samples")));
    let r = check(&rules, &Series::new(), android(), FailOn::Error);
    assert!(r.results[1].reason.as_deref().is_some_and(|w| w.contains("iOS-only")));
}

#[test]
fn an_empty_sampler_metric_names_the_variable_that_starts_the_sampler() {
    let rules = [parse_rule("frames.fps p50 >= 55").expect("rule"), parse_rule("signpost.app.net.load.ms p95 <= 40").expect("rule")];
    let r = check(&rules, &Series::new(), android(), FailOn::Error);
    assert!(r.results[0].reason.as_deref().is_some_and(|w| w.contains("SIMEE_PERF_SAMPLE=on")), "{:?}", r.results[0]);
    // A signpost's intervals come from `signposts`, not the sampler.
    assert!(r.results[1].reason.as_deref().is_some_and(|w| !w.contains("SIMEE_PERF_SAMPLE")), "{:?}", r.results[1]);
}

/// A baseline recorded from the smooth fixture, plus `extra` spread on the fps p50.
fn baseline_of(series: &Series, expires: i64) -> Baseline {
    let mut b = Baseline::new("main", "pixel", None, (0, 60_000), 0, 30);
    b.expires = expires;
    for (m, (pts, raw)) in series {
        b.metrics.insert(m.clone(), MetricBaseline::of(&Window::new(pts, *raw), metric_unit(m)).expect("samples"));
    }
    b
}

#[test]
fn a_baseline_comparison_needs_the_tolerance_and_the_noise_both() {
    let off = fixture(false);
    let base = baseline_of(&off, i64::MAX);
    let at = Against { baseline: Some(&base), ..Against::new(Platform::Android, 1) };
    let fps = parse_rule("frames.fps p50 >= 0.9x baseline").expect("rule");
    // The same window again: no change.
    let same = evaluate(&fps, &off, at);
    assert_eq!((same.verdict, same.delta), (Verdict::Pass, Some(0.0)));
    // The toggle: 43 fps against ~59.5, far past 0.9x and far outside the noise.
    let on = evaluate(&fps, &fixture(true), at);
    assert_eq!(on.verdict, Verdict::Fail, "{on:?}");
    assert!(on.limit.is_some_and(|l| (l - 0.9 * on.baseline.expect("baseline")).abs() < 1e-9));
    assert!(on.delta_pct.is_some_and(|p| p < -20.0));
    assert!(on.score.is_some_and(|s| s >= NOISE_SCORE));

    // Past the factor, but the baseline's runs have varied that much: within the noise, a pass.
    let mut noisy = base.clone();
    noisy.metrics.get_mut("frames.fps").expect("fps").spread.insert("p50".into(), 10.0);
    let at = Against { baseline: Some(&noisy), ..at };
    let within = evaluate(&fps, &fixture(true), at);
    assert_eq!(within.verdict, Verdict::Pass, "{within:?}");
    assert!(within.reason.as_deref().is_some_and(|r| r.contains("within the noise")), "{within:?}");
    assert!(within.score.is_some_and(|s| s < NOISE_SCORE));

    // An absolute rule reports the baseline's delta but has no noise gate.
    let abs = evaluate(&parse_rule("frames.fps p50 >= 55").expect("rule"), &fixture(true), at);
    assert_eq!((abs.verdict, abs.noise), (Verdict::Fail, None));
    assert!(abs.delta.is_some_and(|d| d < -10.0));
}

#[test]
fn a_missing_stale_or_partial_baseline_is_not_evaluated() {
    let off = fixture(false);
    let rule = parse_rule("cpu.pct p50 <= 1.2x baseline").expect("rule");
    let none = evaluate(&rule, &off, android());
    assert!(none.reason.as_deref().is_some_and(|r| r.contains("pass `baseline`")), "{none:?}");
    let stale = baseline_of(&off, 100);
    let at = Against { baseline: Some(&stale), ..Against::new(Platform::Android, 100) };
    let expired = evaluate(&rule, &off, at);
    assert_eq!(expired.verdict, Verdict::NotEvaluated);
    assert!(expired.reason.as_deref().is_some_and(|r| r.contains("expired")), "{expired:?}");
    let mut partial = baseline_of(&off, i64::MAX);
    partial.metrics.remove("cpu.pct");
    let at = Against { baseline: Some(&partial), ..at };
    let missing = evaluate(&rule, &off, at);
    assert!(missing.reason.as_deref().is_some_and(|r| r.contains("has no `cpu.pct p50`")), "{missing:?}");
}

#[test]
fn a_baseline_alone_makes_regression_rules() {
    let off = fixture(false);
    let mut base = baseline_of(&off, i64::MAX);
    base.metrics.insert("frames.idle_s".into(), base.metrics["cpu.pct"].clone());
    let rules = regression_rules(&base, DEFAULT_TOLERANCE);
    let text: Vec<&str> = rules.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(
        text,
        [
            "cpu.pct p50 <= 1.1x baseline error",
            "frames.fps p50 >= 0.9x baseline error",
            "frames.interval_p95_ms p50 <= 1.1x baseline error",
            "frames.long per_min <= 1.1x baseline error",
            "mem.footprint p50 <= 1.1x baseline error",
        ],
        "frames.idle_s has no better direction"
    );
    for r in &rules {
        assert_eq!(parse_rule(&r.text).as_ref(), Ok(r), "a made rule reads back as written");
    }
    let at = Against { baseline: Some(&base), ..Against::new(Platform::Android, 1) };
    assert_eq!(check(&rules, &off, at, FailOn::Error).verdict, Verdict::Pass);
    let on = check(&rules, &fixture(true), at, FailOn::Error);
    assert_eq!(on.verdict, Verdict::Fail);
    assert_eq!(on.counts["fail"], 5, "{:#?}", on.results);
}

#[test]
fn the_report_serializes_as_the_api_returns_it() {
    let rules = [parse_rule("frames.fps p50 >= 55 warning").expect("rule")];
    let v = serde_json::to_value(check(&rules, &fixture(true), android(), FailOn::Warning)).expect("json");
    assert_eq!(v["verdict"], "fail");
    assert_eq!(v["fail_on"], "warning");
    assert_eq!(v["results"][0]["verdict"], "warn");
    assert_eq!(v["results"][0]["op"], ">=");
    assert_eq!(v["results"][0]["severity"], "warning");
    assert_eq!(v["counts"]["warn"], 1);
    let none = serde_json::to_value(check(&rules, &Series::new(), android(), FailOn::Error)).expect("json");
    assert_eq!(none["verdict"], "not_evaluated");
}

#[test]
fn too_few_samples_are_not_evaluated_and_record_nothing() {
    // The sampler started 3 s before `to`, during a launch at 40 fps.
    let mut s = Series::new();
    s.insert("frames.fps".into(), (raw(&[40.0, 41.0, 39.0]), true));
    let rules = [parse_rule("frames.fps p50 >= 55").expect("rule")];
    let r = check(&rules, &s, android(), FailOn::Error);
    assert_eq!(r.verdict, Verdict::NotEvaluated, "{:#?}", r.results);
    assert!(
        r.results[0].reason.as_deref().is_some_and(|w| w.contains("too few samples: 3") && w.contains("under 10")),
        "{:?}",
        r.results[0]
    );
    // A caller who means it lowers the floor.
    let at = Against { min_samples: 3, ..android() };
    assert_eq!(check(&rules, &s, at, FailOn::Error).verdict, Verdict::Fail);
}

#[test]
fn unknown_noise_is_not_evaluated_not_zero() {
    let off = fixture(false);
    let base = baseline_of(&off, i64::MAX);
    let fps = parse_rule("frames.fps p50 >= 0.9x baseline").expect("rule");
    // Five samples (the floor lowered to let them through): too few points to measure noise.
    let mut short = Series::new();
    short.insert("frames.fps".into(), (raw(&[40.0; 5]), true));
    let at = Against { baseline: Some(&base), min_samples: 5, ..Against::new(Platform::Android, 1) };
    let o = evaluate(&fps, &short, at);
    assert_eq!(o.verdict, Verdict::NotEvaluated, "{o:?}");
    assert!(o.reason.as_deref().is_some_and(|w| w.contains("noise") && w.contains("isn't known")), "{o:?}");
    // A baseline without a noise estimate for the statistic is the same.
    let mut blind = base.clone();
    blind.metrics.get_mut("frames.fps").expect("fps").spread.clear();
    let at = Against { baseline: Some(&blind), ..Against::new(Platform::Android, 1) };
    assert_eq!(evaluate(&fps, &fixture(true), at).verdict, Verdict::NotEvaluated);
}

#[test]
fn a_baseline_compares_only_like_with_like() {
    let off = fixture(false);
    let fps = parse_rule("frames.fps p50 >= 0.9x baseline").expect("rule");
    let mut base = baseline_of(&off, i64::MAX);
    base.app = Some("com.a".into());
    let on = fixture(true);
    // Another app's baseline.
    let at = Against { baseline: Some(&base), app: Some("com.b"), ..Against::new(Platform::Android, 1) };
    let o = evaluate(&fps, &on, at);
    assert_eq!(o.verdict, Verdict::NotEvaluated);
    assert!(o.reason.as_deref().is_some_and(|w| w.contains("recorded for app com.a") && w.contains("com.b")), "{o:?}");
    let at = Against { app: Some("com.a"), ..at };
    assert_eq!(evaluate(&fps, &on, at).verdict, Verdict::Fail, "its own baseline");

    // A baseline read from raw samples against a window of rollups (allowed to be inexact).
    let rolled: Vec<Agg> = (0..12).map(|i| Agg { t: i * 10_000, min: 40.0, max: 46.0, mean: 43.0, p95: 46.0, count: 10 }).collect();
    let mut s = Series::new();
    s.insert("frames.fps".into(), (rolled, false));
    let at = Against { allow_inexact: true, ..at };
    let o = evaluate(&fps, &s, at);
    assert!(o.reason.as_deref().is_some_and(|w| w.contains("from raw samples") && w.contains("rollups")), "{o:?}");
    assert_eq!(o.verdict, Verdict::NotEvaluated);
    // The mean is exact either way, so it compares.
    let mean = parse_rule("frames.fps mean >= 0.9x baseline").expect("rule");
    assert_eq!(evaluate(&mean, &s, at).verdict, Verdict::Fail);
}

#[test]
fn a_percentile_of_rollups_decides_nothing_unless_allowed() {
    // A window older than raw retention: 10 s means, whose p95 understates the tail.
    let rolled: Vec<Agg> = (0..12).map(|i| Agg { t: i * 10_000, min: 10.0, max: 40.0, mean: 15.0, p95: 38.0, count: 10 }).collect();
    let mut s = Series::new();
    s.insert("frames.interval_p95_ms".into(), (rolled, false));
    let p95 = parse_rule("frames.interval_p95_ms p95 <= 18").expect("rule");
    let o = evaluate(&p95, &s, android());
    assert_eq!((o.verdict, o.exact), (Verdict::NotEvaluated, false));
    assert!(o.reason.as_deref().is_some_and(|w| w.contains("allow_inexact")), "{o:?}");
    let at = Against { allow_inexact: true, ..android() };
    assert_eq!(evaluate(&p95, &s, at).verdict, Verdict::Pass, "judged on the means when asked");
    // An exact statistic over rollups needs no permission.
    let max = parse_rule("frames.interval_p95_ms max <= 18").expect("rule");
    assert_eq!(evaluate(&max, &s, android()).verdict, Verdict::Fail);
}

#[test]
fn a_loaded_host_is_said_and_regressions_are_not_judged() {
    let off = fixture(false);
    let base = baseline_of(&off, i64::MAX);
    let fps = parse_rule("frames.fps p50 >= 0.9x baseline").expect("rule");
    let at = Against { baseline: Some(&base), host_load: Some(2.5), ..Against::new(Platform::Android, 1) };
    let o = evaluate(&fps, &fixture(true), at);
    assert_eq!(o.verdict, Verdict::NotEvaluated);
    assert!(o.reason.as_deref().is_some_and(|w| w.contains("loaded (2.50") && w.contains("this check ran")), "{o:?}");
    // An absolute limit is still the app's limit, but its breach says the host was loaded.
    let abs = evaluate(&parse_rule("frames.fps p50 >= 55").expect("rule"), &fixture(true), at);
    assert_eq!(abs.verdict, Verdict::Fail);
    assert!(abs.reason.as_deref().is_some_and(|w| w.contains("may be the host's")), "{abs:?}");
    // A baseline recorded on a loaded host.
    let mut busy = base.clone();
    busy.host_load = Some(1.5);
    let at = Against { baseline: Some(&busy), host_load: Some(0.2), ..at };
    let o = evaluate(&fps, &fixture(true), at);
    assert!(o.reason.as_deref().is_some_and(|w| w.contains("the baseline was recorded")), "{o:?}");
    // A quiet host judges.
    let at = Against { baseline: Some(&base), ..at };
    assert_eq!(evaluate(&fps, &fixture(true), at).verdict, Verdict::Fail);
    assert!(!loaded(Some(1.0), LOADED_HOST) && loaded(Some(1.01), LOADED_HOST) && !loaded(None, LOADED_HOST));
}

#[test]
fn max_host_load_moves_the_threshold_and_the_window_peak_is_its_highest_point() {
    let off = fixture(false);
    let base = baseline_of(&off, i64::MAX);
    let fps = parse_rule("frames.fps p50 >= 0.9x baseline").expect("rule");
    let at = Against { baseline: Some(&base), host_load: Some(2.5), ..Against::new(Platform::Android, 1) };
    assert_eq!(evaluate(&fps, &fixture(true), at).verdict, Verdict::NotEvaluated, "over the default 1.0");
    // A dense farm that runs above 1.0 raises the limit, and the check judges.
    let farm = Against { max_host_load: 3.0, ..at };
    assert_eq!(evaluate(&fps, &fixture(true), farm).verdict, Verdict::Fail);
    assert!(loaded(Some(3.1), 3.0) && !loaded(Some(3.0), 3.0));
    assert_eq!(peak_load(&raw(&[0.2, 3.4, 0.9])), Some(3.4));
    assert_eq!(peak_load(&[]), None);
}

#[test]
fn a_baseline_of_unknown_exactness_is_still_judged() {
    // Recorded before baselines kept `exact` (it loads as `None`): the auto-made rules still run.
    let off = fixture(false);
    let mut old = baseline_of(&off, i64::MAX);
    for m in old.metrics.values_mut() {
        m.exact = None;
    }
    let at = Against { baseline: Some(&old), ..Against::new(Platform::Android, 1) };
    let rules = regression_rules(&old, DEFAULT_TOLERANCE);
    assert_eq!(check(&rules, &off, at, FailOn::Error).verdict, Verdict::Pass);
    let on = check(&rules, &fixture(true), at, FailOn::Error);
    assert_eq!((on.verdict, on.counts["not_evaluated"]), (Verdict::Fail, 0), "{:#?}", on.results);
    // A loaded baseline's reason says how to start it over.
    let mut busy = baseline_of(&off, i64::MAX);
    busy.host_load = Some(1.5);
    let at = Against { baseline: Some(&busy), ..Against::new(Platform::Android, 1) };
    let o = evaluate(&rules[0], &fixture(true), at);
    assert!(o.reason.as_deref().is_some_and(|w| w.contains("`replace: true`")), "{o:?}");
}

/// #5024: seconds nothing moved in aren't a frame rate. They are left out, and with too few others
/// the rule is not judged; a janky animation still fails.
#[test]
fn a_still_screen_is_not_judged_on_its_frame_rate() {
    let rules = [parse_rule("frames.fps p50 >= 55 error").expect("rule")];
    let run = |fps: &dyn Fn(i64) -> (f64, bool)| {
        let at = |f: &dyn Fn(i64) -> f64| ((0..60).map(|s| Agg::sample(s * 1000, f(s))).collect::<Vec<_>>(), true);
        let series =
            Series::from([("frames.fps".to_owned(), at(&|s| fps(s).0)), (STILL_METRIC.to_owned(), at(&|s| f64::from(u8::from(fps(s).1))))]);
        evaluate(&rules[0], &series, android())
    };
    let still = run(&|_| (0.0, true));
    assert_eq!((still.verdict, still.samples), (Verdict::NotEvaluated, 0));
    assert!(still.reason.as_deref().is_some_and(|r| r.starts_with(STILL_REASON) && r.contains("60 of 60")), "{still:?}");
    let tick = run(&|s| (10.0, s >= 3));
    assert_eq!((tick.verdict, tick.samples), (Verdict::NotEvaluated, 3), "a few moving seconds are too few: {tick:?}");
    let janky = run(&|s| if s < 40 { (0.0, true) } else { (30.0, false) });
    assert_eq!((janky.verdict, janky.value, janky.samples), (Verdict::Fail, Some(30.0), 20));
    let smooth = run(&|s| if s < 40 { (0.0, true) } else { (60.0, false) });
    assert_eq!((smooth.verdict, smooth.value), (Verdict::Pass, Some(60.0)));
    // A rolled-up point is left out only when the whole of it was still.
    let half = Agg { min: 0.0, ..Agg::sample(0, 1.0) };
    let series = Series::from([("frames.fps".into(), (vec![Agg::sample(0, 30.0)], false)), (STILL_METRIC.into(), (vec![half], false))]);
    assert_eq!(judged(&series, "frames.fps").1, 0);
}
