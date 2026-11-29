//! The measuring that needs no browser: stage timelines and their percentiles, freeze detection
//! over frame-counter samples, and colour comparison. Unit-tested on its own.

use serde_json::{Value, json};

/// The stages a stream passes, in order. The first three are `stream_status`'s own (`stages` in
/// `docs/api.md`); the last two are the viewer's.
pub const STAGES: [&str; 5] = ["requested", "first_encoded_frame", "whip_connected", "whep_connected", "first_decoded_frame"];

/// Milliseconds since the Unix epoch: the one clock the publisher (this process) and the page
/// (`performance.timeOrigin + performance.now()`) share, as both run on this host.
pub fn epoch_ms(at: std::time::SystemTime) -> f64 {
    at.duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1e3)
}

/// One run's stages, in milliseconds since the start request.
#[derive(Clone, Debug, PartialEq)]
pub struct Timeline {
    pub ms: [f64; 5],
}

impl Timeline {
    /// Builds a timeline from the epoch times of each stage ([`STAGES`] order); `None` when a
    /// stage is missing or the order is broken (a stage before the one it follows).
    pub fn from_epoch_ms(at: [Option<f64>; 5]) -> Result<Timeline, String> {
        let mut ms = [0.0; 5];
        let start = at[0].ok_or("no start time")?;
        for (i, stage) in STAGES.iter().enumerate() {
            let t = at[i].ok_or_else(|| format!("never reached {stage}"))?;
            ms[i] = t - start;
        }
        // Each stage follows the one before: the publisher connects on the encoder's first frame,
        // and the viewer starts once the WHIP resource exists. A millisecond of slack covers the
        // two clocks' rounding.
        for i in 1..5 {
            if ms[i] + 1.0 < ms[i - 1] {
                return Err(format!("{} ({:.1} ms) came before {} ({:.1} ms)", STAGES[i], ms[i], STAGES[i - 1], ms[i - 1]));
            }
        }
        Ok(Timeline { ms })
    }

    /// The time from the start request to the first decoded frame.
    pub fn total(&self) -> f64 {
        self.ms[4]
    }
}

/// The nearest-rank percentile (`p` in 0..=100) of `values`: the smallest value that at least
/// `p` percent of them are at or under. `NaN` for none.
pub fn percentile(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let rank = ((p / 100.0) * sorted.len() as f64).ceil().max(1.0) as usize;
    sorted[rank.min(sorted.len()) - 1]
}

/// p50, p95 and the worst of each stage over `runs`, as a table and as JSON.
pub fn summarize(runs: &[Timeline]) -> (String, Value) {
    let mut text = format!("{:<22} {:>9} {:>9} {:>9}   ({} runs, ms since the start request)\n", "stage", "p50", "p95", "max", runs.len());
    let mut stages = Vec::new();
    for (i, name) in STAGES.iter().enumerate() {
        let values: Vec<f64> = runs.iter().map(|r| r.ms[i]).collect();
        let (p50, p95, max) = (percentile(&values, 50.0), percentile(&values, 95.0), percentile(&values, 100.0));
        text.push_str(&format!("{name:<22} {p50:>9.1} {p95:>9.1} {max:>9.1}\n"));
        stages.push(json!({ "stage": name, "p50_ms": p50, "p95_ms": p95, "max_ms": max, "runs_ms": values }));
    }
    (text, json!({ "runs": runs.len(), "stages": stages }))
}

/// How long the frame counter has stood still: the time from the first of the samples at the
/// counter's latest value to the last sample. `samples` are `(epoch ms, frames)`, oldest first;
/// a counter that is still rising at the end is not frozen (zero).
pub fn frozen_for_ms(samples: &[(f64, u64)]) -> f64 {
    let Some(&(last_at, last)) = samples.last() else { return 0.0 };
    let since = samples.iter().rev().take_while(|(_, frames)| *frames == last).last().map_or(last_at, |(at, _)| *at);
    last_at - since
}

/// The rate in bits per second between two `(epoch ms, bytes)` readings; `None` when time did not
/// pass or the counter went back (a new session).
pub fn rate_bps(from: (f64, f64), to: (f64, f64)) -> Option<f64> {
    let (seconds, bytes) = ((to.0 - from.0) / 1e3, to.1 - from.1);
    (seconds > 0.0 && bytes >= 0.0).then(|| bytes * 8.0 / seconds)
}

/// The sum of the channels' differences between two colours.
pub fn colour_distance(a: [f64; 3], b: [u8; 3]) -> f64 {
    a.iter().zip(b).map(|(x, y)| (x - f64::from(y)).abs()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_are_nearest_rank() {
        let v = [50.0, 10.0, 30.0, 20.0, 40.0];
        assert_eq!(percentile(&v, 50.0), 30.0);
        assert_eq!(percentile(&v, 95.0), 50.0, "with 5 runs the p95 is the worst run");
        assert_eq!(percentile(&v, 0.0), 10.0);
        assert_eq!(percentile(&v, 100.0), 50.0);
        assert_eq!(percentile(&[7.0], 95.0), 7.0);
        assert!(percentile(&[], 50.0).is_nan());
        let hundred: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!((percentile(&hundred, 50.0), percentile(&hundred, 95.0)), (50.0, 95.0));
    }

    #[test]
    fn a_timeline_counts_from_the_start_and_keeps_the_stages_in_order() {
        let t = Timeline::from_epoch_ms([Some(1000.0), Some(1040.0), Some(1100.0), Some(1150.0), Some(1400.0)]).expect("ordered");
        assert_eq!(t.ms, [0.0, 40.0, 100.0, 150.0, 400.0]);
        assert_eq!(t.total(), 400.0);
        let missing = Timeline::from_epoch_ms([Some(1.0), Some(2.0), None, Some(4.0), Some(5.0)]).expect_err("whip_connected is missing");
        assert!(missing.contains("whip_connected"), "{missing}");
        let swapped =
            Timeline::from_epoch_ms([Some(1000.0), Some(1040.0), Some(1100.0), Some(1150.0), Some(1120.0)]).expect_err("out of order");
        assert!(swapped.contains("first_decoded_frame") && swapped.contains("whep_connected"), "{swapped}");
        // Clocks that disagree by under a millisecond are not an ordering failure.
        assert!(Timeline::from_epoch_ms([Some(0.0), Some(10.0), Some(20.0), Some(30.0), Some(29.5)]).is_ok());
    }

    #[test]
    fn the_summary_has_a_row_per_stage_and_the_runs_behind_it() {
        let runs: Vec<Timeline> =
            [100.0, 300.0, 200.0].iter().map(|&total| Timeline { ms: [0.0, total / 10.0, total / 5.0, total / 2.0, total] }).collect();
        let (text, json) = summarize(&runs);
        assert_eq!(text.lines().count(), 6, "{text}");
        assert!(text.contains("first_decoded_frame") && text.contains("3 runs"), "{text}");
        let last = &json["stages"][4];
        assert_eq!(
            (last["stage"].as_str(), last["p50_ms"].as_f64(), last["p95_ms"].as_f64()),
            (Some("first_decoded_frame"), Some(200.0), Some(300.0))
        );
        assert_eq!(last["runs_ms"], json!([100.0, 300.0, 200.0]));
    }

    #[test]
    fn a_counter_that_stopped_is_frozen_for_as_long_as_it_stood_still() {
        assert_eq!(frozen_for_ms(&[]), 0.0);
        assert_eq!(frozen_for_ms(&[(0.0, 5)]), 0.0, "one sample says nothing");
        assert_eq!(frozen_for_ms(&[(0.0, 1), (100.0, 2), (200.0, 3)]), 0.0, "still rising");
        assert_eq!(frozen_for_ms(&[(0.0, 1), (100.0, 2), (200.0, 2), (300.0, 2), (800.0, 2)]), 700.0, "since the sample that reached 2");
        assert_eq!(frozen_for_ms(&[(0.0, 4), (100.0, 4), (200.0, 5), (300.0, 5)]), 100.0, "an earlier stall does not count");
    }

    #[test]
    fn a_rate_needs_time_to_have_passed_and_the_counter_not_to_have_reset() {
        assert_eq!(rate_bps((0.0, 0.0), (500.0, 6250.0)), Some(100_000.0));
        assert_eq!(rate_bps((0.0, 100.0), (1000.0, 100.0)), Some(0.0));
        assert_eq!(rate_bps((10.0, 0.0), (10.0, 5.0)), None);
        assert_eq!(rate_bps((0.0, 900.0), (1000.0, 10.0)), None);
    }

    #[test]
    fn colour_distance_sums_the_channels() {
        assert_eq!(colour_distance([20.0, 40.0, 160.0], [20, 40, 160]), 0.0);
        assert_eq!(colour_distance([30.0, 35.0, 160.0], [20, 40, 160]), 15.0);
    }
}
