//! `startup_time` (#166): the parameters both platforms read and the answer both give. The
//! parsing and the statistics are `sim_core::startup`; the Android starts are `sim-android`'s and
//! the iOS ones `ios.rs`'s.

use serde_json::{Value, json};
use sim_core::startup::{Compile, Extras, Kind, Summary, summarize};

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

/// What only Android's starts take: `compile`, `drop_caches` (cold starts only) and `fully_drawn`.
pub(crate) fn extras(p: &Value, kind: Kind) -> Result<Extras, String> {
    let compile = str_param(p, "compile").map(Compile::parse).transpose()?;
    let drop_caches = opt_bool(p, "drop_caches")?.unwrap_or(false);
    if drop_caches && kind != Kind::Cold {
        return Err(format!("`drop_caches` is for cold starts, not {}: the others start an app whose process is in memory", kind.name()));
    }
    Ok(Extras { compile, drop_caches, fully_drawn: opt_bool(p, "fully_drawn")?.unwrap_or(false) })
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
    fn extras_are_off_unless_asked_for_and_a_cache_drop_is_for_cold_starts() {
        assert_eq!(extras(&json!({}), Kind::Hot), Ok(Extras::default()));
        let p = json!({"compile": "speed-profile", "drop_caches": true, "fully_drawn": true});
        let all = Extras { compile: Some(Compile::SpeedProfile), drop_caches: true, fully_drawn: true };
        assert_eq!(extras(&p, Kind::Cold), Ok(all));
        assert!(extras(&p, Kind::Warm).expect_err("warm").contains("cold starts, not warm"));
        assert!(extras(&json!({"compile": "fast"}), Kind::Cold).expect_err("mode").contains("speed-profile"));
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
    fn the_report_carries_the_summary_and_the_samples() {
        let r = report(Kind::Warm, "am start -W TotalTime", &[300.0, 100.0, 200.0]).expect("report");
        assert_eq!(r["kind"], "warm");
        assert_eq!((r["median_ms"].as_f64(), r["p90_ms"].as_f64(), r["runs"].as_u64()), (Some(200.0), Some(300.0), Some(3)));
        assert_eq!(r["samples_ms"], json!([300.0, 100.0, 200.0]), "in the order they ran");
        assert!(report(Kind::Cold, "x", &[]).is_err());
    }
}
