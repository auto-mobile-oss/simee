//! `startup_time` (#166): the parameters both platforms read and the answer both give. The
//! parsing and the statistics are `sim_core::startup`; the Android starts are `sim-android`'s and
//! the iOS ones `ios.rs`'s.

use serde_json::{Value, json};
use sim_core::startup::{COMPILATIONS, Kind, Summary, summarize};

use crate::params::{need_str, opt_bool, opt_u64, str_param};

/// How many starts one call times at most: a cold start takes seconds.
pub(crate) const MAX_RUNS: u64 = 50;
const DEFAULT_RUNS: u64 = 5;

/// The app, the kind of start (default cold) and how many to time (default 5).
pub(crate) fn options(p: &Value) -> Result<(&str, Kind, usize), String> {
    let package = need_str(p, "bundle_id")?;
    let kind = Kind::parse(str_param(p, "kind").unwrap_or("cold"))?;
    let runs = opt_u64(p, "runs").unwrap_or(DEFAULT_RUNS);
    if !(1..=MAX_RUNS).contains(&runs) {
        return Err(format!("`runs` is 1 to {MAX_RUNS}, not {runs}"));
    }
    Ok((package, kind, runs as usize))
}

/// Longest wait for one start's `Fully drawn` line: AutoMobile's.
const FULLY_DRAWN_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How Android starts the app: `activity`, `compilation`, `drop_caches` and `fully_drawn`.
pub(crate) fn android_setup(p: &Value, kind: Kind) -> Result<sim_android::apps::StartupSetup<'_>, String> {
    let activity = str_param(p, "activity");
    if let Some(bad) = activity.filter(|a| a.is_empty() || !a.chars().all(|c| c.is_ascii_alphanumeric() || "._$/".contains(c))) {
        return Err(format!("`activity` is a class (`.Main`, `com.example.Main`) or `package/class`, not `{bad}`"));
    }
    let compilation = str_param(p, "compilation").filter(|c| *c != "as_is");
    if let Some(other) = compilation.filter(|c| !COMPILATIONS.contains(c)) {
        return Err(format!("`compilation` is as_is, {}, not `{other}`", COMPILATIONS.join(", ")));
    }
    let drop_caches = opt_bool(p, "drop_caches")?.unwrap_or(false);
    if drop_caches && kind != Kind::Cold {
        return Err(format!("`drop_caches` is for cold starts: a {} start's app is in memory", kind.name()));
    }
    let fully_drawn = opt_bool(p, "fully_drawn")?.unwrap_or(false).then_some(FULLY_DRAWN_WAIT);
    Ok(sim_android::apps::StartupSetup { activity, compilation, drop_caches, fully_drawn })
}

/// `fully_drawn`'s part of the answer: the times to `reportFullyDrawn()`, and how many starts had none.
pub(crate) fn fully_drawn(samples: &[Option<u64>]) -> Value {
    let times: Vec<f64> = samples.iter().flatten().map(|ms| *ms as f64).collect();
    let summary = summarize(&times);
    json!({
        "median_ms": summary.as_ref().map(|s| s.median_ms), "p90_ms": summary.as_ref().map(|s| s.p90_ms),
        "samples_ms": samples, "missing": samples.len() - times.len(),
    })
}

/// The answer: the summary of `samples_ms` under the `method` that measured them.
pub(crate) fn report(kind: Kind, method: &str, samples_ms: &[f64]) -> Result<Value, String> {
    let Summary { runs, median_ms, p90_ms, min_ms, max_ms } = summarize(samples_ms).ok_or("no start was timed")?;
    Ok(json!({
        "kind": kind.name(), "method": method, "runs": runs, "median_ms": median_ms, "p90_ms": p90_ms,
        "min_ms": min_ms, "max_ms": max_ms, "samples_ms": samples_ms,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_default_to_five_cold_runs() {
        let p = json!({"bundle_id": "com.example.app"});
        assert_eq!(options(&p), Ok(("com.example.app", Kind::Cold, 5)));
        let p = json!({"bundle_id": "a.b", "kind": "hot", "runs": 3});
        assert_eq!(options(&p), Ok(("a.b", Kind::Hot, 3)));
    }

    #[test]
    fn bad_options_say_what_is_allowed() {
        assert!(options(&json!({})).expect_err("no app").contains("bundle_id"));
        assert!(options(&json!({"bundle_id": "a.b", "kind": "tepid"})).expect_err("kind").contains("cold, warm or hot"));
        for runs in [0, 51] {
            assert!(options(&json!({"bundle_id": "a.b", "runs": runs})).expect_err("runs").contains("1 to 50"));
        }
    }

    #[test]
    fn androids_setup_is_checked_and_a_start_never_fully_drawn_is_counted() {
        let p = json!({"activity": ".Main", "compilation": "speed", "drop_caches": true, "fully_drawn": true});
        let s = android_setup(&p, Kind::Cold).expect("setup");
        assert_eq!((s.activity, s.compilation, s.drop_caches, s.fully_drawn), (Some(".Main"), Some("speed"), true, Some(FULLY_DRAWN_WAIT)));
        assert_eq!(android_setup(&json!({"compilation": "as_is"}), Kind::Hot), Ok(sim_android::apps::StartupSetup::default()));
        for (p, says) in [
            (json!({"drop_caches": true}), "for cold starts"),
            (json!({"compilation": "fast"}), "speed-profile, speed, verify"),
            (json!({"activity": "a;reboot"}), "`activity` is a class"),
        ] {
            assert!(android_setup(&p, Kind::Warm).expect_err(says).contains(says));
        }
        let f = fully_drawn(&[Some(900), None, Some(700)]);
        assert_eq!(
            (f["median_ms"].as_f64(), f["missing"].as_u64(), f["samples_ms"].clone()),
            (Some(800.0), Some(1), json!([900, null, 700]))
        );
        assert_eq!(fully_drawn(&[None])["median_ms"], Value::Null);
    }

    #[test]
    fn the_report_carries_the_summary_and_the_samples() {
        let r = report(Kind::Warm, "am start -W TotalTime", &[300.0, 100.0, 200.0]).expect("report");
        assert_eq!(r["kind"], "warm");
        assert_eq!((r["median_ms"].as_f64(), r["p90_ms"].as_f64(), r["runs"].as_u64()), (Some(200.0), Some(300.0), Some(3)));
        assert_eq!(r["samples_ms"], json!([300.0, 100.0, 200.0]), "in the order they ran");
        assert!(report(Kind::Cold, "x", &[]).is_err());
    }
}
