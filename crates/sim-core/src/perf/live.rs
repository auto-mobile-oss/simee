//! Live budget rules over a device's in-memory head (#670): what the desktop's Performance pane
//! runs while it shows a device, with no store read. The rules and verdicts are
//! [`evaluate`]'s, so a live breach and a `perf_check` of the same window agree.
//!
//! A [`Head`] holds the last few minutes of each metric's samples. [`Head::report`] holds the
//! newest `window_ms` to the rules (the pane's pass/fail line), and [`Head::breaches`] slides that
//! window along the head and returns the spans where a rule was breached (the chart's markers).
//! Only absolute rules are judged: a baseline-relative rule has no baseline here and is
//! `not_evaluated`, never a silent pass.

use std::collections::{BTreeMap, VecDeque};

use serde::Serialize;

use super::budget::{Against, FailOn, Report, Rule, Severity, Verdict, check, evaluate};
use super::tier::Agg;

/// The newest samples of each metric, oldest first, no older than `keep_ms` before the newest.
#[derive(Clone, Debug)]
pub struct Head {
    keep_ms: i64,
    series: BTreeMap<String, VecDeque<(i64, f64)>>,
}

/// A stretch of the head where one rule was breached.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Span {
    pub rule: String,
    pub metric: String,
    pub severity: Severity,
    /// Unix ms: the span starts after the sample before its first breached window ended.
    pub from: i64,
    pub to: i64,
}

impl Head {
    pub fn new(keep_ms: i64) -> Head {
        Head { keep_ms: keep_ms.max(1), series: BTreeMap::new() }
    }

    /// Adds a sample. A non-finite value, or one older than the metric's newest, is dropped.
    pub fn push(&mut self, metric: &str, t: i64, v: f64) {
        if !v.is_finite() {
            return;
        }
        let q = self.series.entry(metric.to_owned()).or_default();
        if q.back().is_some_and(|&(last, _)| t < last) {
            return;
        }
        q.push_back((t, v));
        while q.front().is_some_and(|&(f, _)| f < t - self.keep_ms) {
            q.pop_front();
        }
    }

    /// The newest sample time of any metric.
    pub fn newest(&self) -> Option<i64> {
        self.series.values().filter_map(|q| q.back().map(|&(t, _)| t)).max()
    }

    /// The raw samples in `(to - window_ms, to]` of the metrics `rules` name, as a check's series.
    /// Each queue is time-ordered, so the window's ends are found by binary search.
    fn window(&self, rules: &[Rule], to: i64, window_ms: i64) -> super::budget::Series {
        let mut out = super::budget::Series::new();
        let mut names: Vec<String> = rules.iter().map(|r| r.metric.clone()).collect();
        names.sort();
        names.dedup();
        for name in super::budget::with_companions(names) {
            let Some(q) = self.series.get(&name) else { continue };
            let lo = q.partition_point(|&(t, _)| t <= to - window_ms);
            let hi = q.partition_point(|&(t, _)| t <= to);
            // A negative window is empty, not a reversed range.
            let lo = lo.min(hi);
            let pts: Vec<Agg> = q.range(lo..hi).map(|&(t, v)| Agg::sample(t, v)).collect();
            out.insert(name, (pts, true));
        }
        out
    }

    /// The rules held to the newest `window_ms` of the head.
    pub fn report(&self, rules: &[Rule], window_ms: i64, fail_on: FailOn, at: Against<'_>) -> Report {
        let to = self.newest().unwrap_or(at.now);
        check(rules, &self.window(rules, to, window_ms), at, fail_on)
    }

    /// The spans where a rule was breached: the window slid along the head in `step_ms` steps,
    /// each step whose window breaches a rule marking `(end - step_ms, end]`, adjacent marks of
    /// one rule merged. A window with fewer samples than `at.min_samples` judges nothing.
    pub fn breaches(&self, rules: &[Rule], window_ms: i64, step_ms: i64, at: Against<'_>) -> Vec<Span> {
        let step = step_ms.max(1);
        let Some(newest) = self.newest() else { return Vec::new() };
        let first = self.series.values().filter_map(|q| q.front().map(|&(t, _)| t)).min().unwrap_or(newest);
        let mut open: BTreeMap<usize, Span> = BTreeMap::new();
        let mut out = Vec::new();
        let mut end = first + window_ms;
        loop {
            let end_t = end.min(newest);
            let series = self.window(rules, end_t, window_ms);
            for (i, rule) in rules.iter().enumerate() {
                let o = evaluate(rule, &series, at);
                if matches!(o.verdict, Verdict::Warn | Verdict::Fail) {
                    match open.get_mut(&i) {
                        Some(s) => s.to = end_t,
                        None => {
                            let s = Span {
                                rule: rule.text.clone(),
                                metric: rule.metric.clone(),
                                severity: rule.severity,
                                from: end_t - step,
                                to: end_t,
                            };
                            open.insert(i, s);
                        }
                    }
                } else if let Some(s) = open.remove(&i) {
                    out.push(s);
                }
            }
            if end_t >= newest {
                break;
            }
            end += step;
        }
        out.extend(open.into_values());
        out.sort_by_key(|s| (s.from, s.to));
        out
    }
}

/// A report as the pane's one line: the verdict and the rules that decided it.
pub fn summary(r: &Report) -> String {
    let n = |k: &str| r.counts.get(k).copied().unwrap_or(0);
    match r.verdict {
        Verdict::NotEvaluated => format!("not evaluated ({} rules)", r.results.len()),
        Verdict::Pass => format!("pass · {} of {} rules", n("pass") + n("warn"), r.results.len()),
        _ => {
            let bad: Vec<String> = r
                .results
                .iter()
                .filter(|o| matches!(o.verdict, Verdict::Warn | Verdict::Fail))
                .map(|o| match (o.value, o.limit) {
                    (Some(v), Some(l)) => format!("{} ({} vs {})", o.rule, fmt_num(v), fmt_num(l)),
                    _ => o.rule.clone(),
                })
                .collect();
            format!("fail · {}", bad.join(", "))
        }
    }
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 { format!("{v:.0}") } else { format!("{v:.1}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perf::budget::parse_rule;
    use crate::platform::Platform;

    fn at() -> Against<'static> {
        Against::new(Platform::Android, 0)
    }

    /// 1 Hz fps: 60 for 20 s, 40 for 20 s, 60 for 20 s.
    fn head() -> Head {
        let mut h = Head::new(600_000);
        for s in 0..60 {
            let v = if (20..40).contains(&s) { 40.0 } else { 60.0 };
            h.push("frames.fps", s * 1000, v);
        }
        h
    }

    #[test]
    fn the_newest_window_passes_or_fails_the_rules() {
        let rules = [parse_rule("frames.fps p50 >= 55 error").expect("rule")];
        let h = head();
        let r = h.report(&rules, 15_000, FailOn::Error, at());
        assert!(r.passed, "{r:?}");
        assert_eq!(summary(&r), "pass · 1 of 1 rules");
        let mut bad = Head::new(600_000);
        for s in 0..20 {
            bad.push("frames.fps", s * 1000, 43.0);
        }
        let r = bad.report(&rules, 15_000, FailOn::Error, at());
        assert_eq!(r.verdict, Verdict::Fail);
        assert_eq!(summary(&r), "fail · frames.fps p50 >= 55 error (43 vs 55)");
    }

    #[test]
    fn a_still_head_has_no_breach() {
        let rules = [parse_rule("frames.fps p50 >= 55 error").expect("rule")];
        let mut h = Head::new(600_000);
        for s in 0..60 {
            h.push("frames.fps", s * 1000, 0.0);
            h.push("frames.still", s * 1000, 1.0);
        }
        assert!(h.breaches(&rules, 15_000, 1000, at()).is_empty());
        assert_eq!(h.report(&rules, 15_000, FailOn::Error, at()).verdict, Verdict::NotEvaluated);
    }

    #[test]
    fn a_live_verdict_is_the_checks_for_the_same_window() {
        let rules = [parse_rule("frames.fps p50 >= 55").expect("rule")];
        let h = head();
        let live = h.report(&rules, 30_000, FailOn::Error, at());
        // Built by hand, not through the head: the 30 s ending at 59 s hold seconds 30..=59,
        // ten samples of 40 and twenty of 60.
        let by_hand: Vec<Agg> = (30..60).map(|s| Agg::sample(s * 1000, if s < 40 { 40.0 } else { 60.0 })).collect();
        let series = super::super::budget::Series::from([("frames.fps".to_owned(), (by_hand, true))]);
        assert_eq!(live, check(&rules, &series, at(), FailOn::Error));
        assert_eq!(live.results[0].value, Some(60.0));
        assert!(live.passed);
        // The 15 s ending at 44 s hold seconds 30..=44: ten of 40, five of 60.
        let mut mid = h.clone();
        mid.series.get_mut("frames.fps").expect("fps").retain(|&(t, _)| t <= 44_000);
        let r = mid.report(&rules, 15_000, FailOn::Error, at());
        assert_eq!(r.results[0].value, Some(40.0));
        assert_eq!(r.verdict, Verdict::Fail);
    }

    #[test]
    fn a_window_holds_only_the_rules_metrics_and_the_half_open_range() {
        let rules = [parse_rule("frames.fps p50 >= 55").expect("rule")];
        let mut h = head();
        for s in 0..60 {
            h.push("cpu.total", s * 1000, 1.0);
        }
        let w = h.window(&rules, 59_000, 10_000);
        assert_eq!(w.keys().collect::<Vec<_>>(), ["frames.fps"]);
        let ts: Vec<i64> = w["frames.fps"].0.iter().map(|a| a.t).collect();
        assert_eq!(ts.first(), Some(&50_000));
        assert_eq!(ts.last(), Some(&59_000));
        assert_eq!(ts.len(), 10);
    }

    #[test]
    fn breaches_are_the_spans_where_the_window_failed_merged_per_rule() {
        let rules = [parse_rule("frames.fps p50 >= 55").expect("rule")];
        let spans = head().breaches(&rules, 10_000, 1000, at());
        assert_eq!(spans.len(), 1, "{spans:?}");
        // The window's median drops below 55 once 6 of its 10 samples are slow, and recovers once
        // 5 are fast again: inside the slow stretch plus the tail of the window after it.
        let s = &spans[0];
        assert!(s.from >= 20_000 && s.to <= 50_000 && s.to - s.from >= 10_000, "{s:?}");
        assert_eq!(s.rule, "frames.fps p50 >= 55");
    }

    #[test]
    fn a_negative_window_is_empty_not_a_panic() {
        let rules = [parse_rule("frames.fps p50 >= 55").expect("rule")];
        assert!(head().breaches(&rules, -5000, 1000, at()).is_empty());
        let _ = head().report(&rules, -5000, FailOn::Error, at());
    }

    #[test]
    fn a_clean_head_has_no_breaches_and_a_short_one_judges_nothing() {
        let rules = [parse_rule("frames.fps p50 >= 55").expect("rule")];
        let mut h = Head::new(60_000);
        for s in 0..30 {
            h.push("frames.fps", s * 1000, 60.0);
        }
        assert!(h.breaches(&rules, 10_000, 1000, at()).is_empty());
        let mut short = Head::new(60_000);
        for s in 0..4 {
            short.push("frames.fps", s * 1000, 10.0);
        }
        assert!(short.breaches(&rules, 10_000, 1000, at()).is_empty());
        let r = short.report(&rules, 10_000, FailOn::Error, at());
        assert_eq!(r.verdict, Verdict::NotEvaluated);
        assert_eq!(summary(&r), "not evaluated (1 rules)");
    }

    #[test]
    fn a_baseline_rule_is_not_evaluated_live_and_old_or_bad_samples_are_dropped() {
        let rules = [parse_rule("frames.fps p50 <= 1.2x baseline").expect("rule")];
        let h = head();
        assert_eq!(h.report(&rules, 15_000, FailOn::Error, at()).verdict, Verdict::NotEvaluated);
        let mut h = Head::new(5_000);
        h.push("m.x", 10_000, 1.0);
        h.push("m.x", 9_000, 2.0);
        h.push("m.x", 11_000, f64::NAN);
        h.push("m.x", 20_000, 3.0);
        assert_eq!(h.series["m.x"].len(), 1);
    }
}
