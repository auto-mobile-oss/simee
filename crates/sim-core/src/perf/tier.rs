//! The series' three tiers, what they keep, the rollups between them and which one answers a query.

use serde::{Deserialize, Serialize};

/// How fine a series is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    /// Every sample, about 1 s apart.
    Raw,
    /// 10 s rollups.
    Mid,
    /// 1 min rollups.
    Long,
}

impl Tier {
    pub const ALL: [Tier; 3] = [Tier::Raw, Tier::Mid, Tier::Long];

    /// The time one point covers, in ms (the raw tier's is its nominal sample interval).
    pub fn step_ms(self) -> i64 {
        match self {
            Tier::Raw => 1_000,
            Tier::Mid => 10_000,
            Tier::Long => 60_000,
        }
    }

    /// The span of one segment file, in ms. Segments start at multiples of it (from the epoch), so a
    /// segment's name is its start and a rollup bucket never straddles two.
    pub fn segment_ms(self) -> i64 {
        match self {
            Tier::Raw => 3_600_000,
            Tier::Mid => 86_400_000,
            Tier::Long => 7 * 86_400_000,
        }
    }

    /// The directory a device's segments of this tier live in.
    pub fn dir(self) -> &'static str {
        match self {
            Tier::Raw => "raw",
            Tier::Mid => "10s",
            Tier::Long => "1m",
        }
    }

    /// Values per point: one raw, five rolled up ([`Agg`]).
    pub fn columns(self) -> usize {
        if self == Tier::Raw { 1 } else { 5 }
    }

    /// The start of the segment `t` (Unix ms) falls in.
    pub fn segment_of(self, t: i64) -> i64 {
        t - t.rem_euclid(self.segment_ms())
    }
}

/// One rolled-up point: the samples in `[t, t + step)`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Agg {
    /// The bucket's start, Unix ms.
    pub t: i64,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub p95: f64,
    pub count: u32,
}

impl Agg {
    /// The point as a rolled-up tier stores it.
    pub fn columns(&self) -> [f64; 5] {
        [self.min, self.max, self.mean, self.p95, f64::from(self.count)]
    }

    /// The point a rolled-up tier's columns hold.
    pub fn from_columns(t: i64, c: &[f64]) -> Agg {
        let get = |i: usize| c.get(i).copied().unwrap_or(f64::NAN);
        Agg { t, min: get(0), max: get(1), mean: get(2), p95: get(3), count: get(4) as u32 }
    }

    /// One raw sample as a point of its own.
    pub fn sample(t: i64, v: f64) -> Agg {
        Agg { t, min: v, max: v, mean: v, p95: v, count: 1 }
    }
}

/// The nearest-rank 95th percentile of `sorted` (ascending, not empty).
fn p95(sorted: &[f64]) -> f64 {
    let rank = (0.95 * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// The start of the `step_ms` bucket `t` falls in.
pub fn bucket(t: i64, step_ms: i64) -> i64 {
    t - t.rem_euclid(step_ms)
}

/// Raw samples (time-ordered) rolled up into `step_ms` buckets, each with its exact p95. NaN
/// samples (a metric with no reading) are left out; a bucket of only NaNs has no point.
pub fn rollup(samples: &[(i64, f64)], step_ms: i64) -> Vec<Agg> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < samples.len() {
        let b = bucket(samples[at].0, step_ms);
        let end = samples[at..].iter().position(|(t, _)| bucket(*t, step_ms) != b).map_or(samples.len(), |n| at + n);
        let mut vs: Vec<f64> = samples[at..end].iter().map(|(_, v)| *v).filter(|v| !v.is_nan()).collect();
        at = end;
        if vs.is_empty() {
            continue;
        }
        vs.sort_by(f64::total_cmp);
        let sum: f64 = vs.iter().sum();
        out.push(Agg { t: b, min: vs[0], max: vs[vs.len() - 1], mean: sum / vs.len() as f64, p95: p95(&vs), count: vs.len() as u32 });
    }
    out
}

/// Rolled-up points (time-ordered) merged into coarser `step_ms` buckets. min, max, mean and count
/// are exact; the p95 of a merged bucket is the largest of its parts' p95s, an upper bound (the
/// samples behind them are gone).
pub fn merge(points: &[Agg], step_ms: i64) -> Vec<Agg> {
    let mut out: Vec<Agg> = Vec::new();
    for p in points {
        let b = bucket(p.t, step_ms);
        match out.last_mut() {
            Some(last) if last.t == b => {
                let n = f64::from(last.count) + f64::from(p.count);
                if n > 0.0 {
                    last.mean = (last.mean * f64::from(last.count) + p.mean * f64::from(p.count)) / n;
                }
                last.min = last.min.min(p.min);
                last.max = last.max.max(p.max);
                last.p95 = last.p95.max(p.p95);
                last.count += p.count;
            }
            _ => out.push(Agg { t: b, ..*p }),
        }
    }
    out
}

/// How long each tier and the records are kept.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Retention {
    /// The raw tier, in hours.
    pub raw_h: u32,
    /// The 10 s tier, in days.
    pub mid_d: u32,
    /// The 1 min tier, in days (records older than this go too).
    pub long_d: u32,
    /// All records together, in GB (10^9 bytes): the oldest go first past it.
    pub records_gb: f64,
}

impl Default for Retention {
    fn default() -> Self {
        Retention { raw_h: 24, mid_d: 7, long_d: 90, records_gb: 5.0 }
    }
}

impl Retention {
    /// How long `tier` is kept, in ms.
    pub fn keep_ms(&self, tier: Tier) -> i64 {
        match tier {
            Tier::Raw => i64::from(self.raw_h) * 3_600_000,
            Tier::Mid => i64::from(self.mid_d) * 86_400_000,
            Tier::Long => i64::from(self.long_d) * 86_400_000,
        }
    }

    /// The record budget in bytes.
    pub fn records_bytes(&self) -> u64 {
        (self.records_gb.max(0.0) * 1e9) as u64
    }
}

/// The tier that answers a query from `from` (Unix ms) at `step_ms` a point when it is `now`: the
/// coarsest whose points are no wider than the step, or a coarser one when that no longer keeps
/// `from` (the long tier, which keeps the most, when none does).
pub fn select(step_ms: i64, from: i64, now: i64, retention: &Retention) -> Tier {
    let keeps = |t: &&Tier| now - retention.keep_ms(**t) <= from;
    let start = Tier::ALL.iter().rposition(|t| t.step_ms() <= step_ms.max(Tier::Raw.step_ms())).unwrap_or(0);
    Tier::ALL[start..].iter().find(keeps).copied().unwrap_or(Tier::Long)
}

/// A step that gives about `points` points over `span_ms`, rounded up to a whole second.
pub fn default_step_ms(span_ms: i64, points: i64) -> i64 {
    let raw = (span_ms.max(1) + points - 1) / points.max(1);
    ((raw + 999) / 1000).max(1) * 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollup_has_min_max_mean_p95_and_count() {
        let t0 = 1_764_000_000_000;
        // 20 samples in the first 10 s bucket (two a second), 1 in the next, a NaN-only one skipped.
        let mut s: Vec<(i64, f64)> = (0..20).map(|i| (t0 + i * 500, (i + 1) as f64)).collect();
        s.push((t0 + 10_000, 7.0));
        s.push((t0 + 20_000, f64::NAN));
        let r = rollup(&s, 10_000);
        assert_eq!(r.len(), 2, "{r:?}");
        assert_eq!(r[0], Agg { t: t0, min: 1.0, max: 20.0, mean: 10.5, p95: 19.0, count: 20 });
        assert_eq!(r[1], Agg::sample(t0 + 10_000, 7.0));
        // Buckets align to the epoch, not the first sample.
        assert_eq!(rollup(&[(t0 + 3_000, 1.0)], 10_000)[0].t, t0);
    }

    #[test]
    fn merging_is_exact_but_for_p95() {
        let t0 = 1_764_000_000_000;
        let s: Vec<(i64, f64)> = (0..120).map(|i| (t0 + i * 1000, (i % 17) as f64)).collect();
        let fine = rollup(&s, 10_000);
        let merged = merge(&fine, 60_000);
        let direct = rollup(&s, 60_000);
        assert_eq!(merged.len(), direct.len());
        for (m, d) in merged.iter().zip(&direct) {
            assert_eq!((m.t, m.min, m.max, m.count), (d.t, d.min, d.max, d.count));
            assert!((m.mean - d.mean).abs() < 1e-9);
            assert!(m.p95 >= d.p95);
        }
    }

    #[test]
    fn the_step_and_the_window_pick_the_tier() {
        let now = 100 * 86_400_000;
        let r = Retention::default();
        let hour_ago = now - 3_600_000;
        assert_eq!(select(1_000, hour_ago, now, &r), Tier::Raw);
        assert_eq!(select(5_000, hour_ago, now, &r), Tier::Raw);
        assert_eq!(select(10_000, hour_ago, now, &r), Tier::Mid);
        assert_eq!(select(30_000, hour_ago, now, &r), Tier::Mid);
        assert_eq!(select(300_000, hour_ago, now, &r), Tier::Long);
        // Two days back the raw tier is gone: the 10 s tier answers even a 1 s step.
        assert_eq!(select(1_000, now - 2 * 86_400_000, now, &r), Tier::Mid);
        // A month back, only the long tier keeps it.
        assert_eq!(select(1_000, now - 30 * 86_400_000, now, &r), Tier::Long);
        assert_eq!(select(1_000, now - 300 * 86_400_000, now, &r), Tier::Long);
        assert_eq!(default_step_ms(86_400_000, 600), 144_000);
        assert_eq!(default_step_ms(60_000, 600), 1_000);
    }

    #[test]
    fn segments_start_on_their_span() {
        let t = 1_764_001_234_567;
        assert_eq!(Tier::Raw.segment_of(t) % 3_600_000, 0);
        assert!(Tier::Raw.segment_of(t) <= t && t < Tier::Raw.segment_of(t) + 3_600_000);
        assert_eq!(Tier::Long.segment_of(t) % (7 * 86_400_000), 0);
        assert_eq!(Agg::from_columns(5, &Agg::sample(5, 2.0).columns()), Agg::sample(5, 2.0));
    }
}
