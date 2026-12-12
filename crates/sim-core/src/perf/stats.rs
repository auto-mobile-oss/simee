//! Statistics of a window of a series (#670): what a budget's rule ([`super::budget`]) or a baseline
//! ([`super::baseline`]) reads from the points [`super::store::Store::query`] returns.
//!
//! Points are raw samples (count 1) or rollups (`{min, max, mean, p95, count}`). Every statistic is
//! exact over raw samples. Over rollups `min`, `max`, `mean`, `sum` and `count` stay exact; the
//! percentiles, `stddev` and `growth` are read from each point's mean, weighted by its count, so
//! they are approximations ([`Window::exact`] says which a value is). Percentiles are nearest-rank,
//! like the store's own p95.

use std::fmt;

use super::tier::Agg;

/// The seconds a sample stands for when the window can't say (rollups, a single sample): the
/// samplers record about once a second (docs/api.md, "Performance store").
pub const SAMPLE_S: f64 = 1.0;

/// How many equal chunks a window is cut into to estimate its noise ([`Window::spread`]).
pub const CHUNKS: usize = 5;

/// A statistic a rule or a baseline reads from a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stat {
    Mean,
    Min,
    Max,
    P50,
    P90,
    P95,
    P99,
    /// The last sample's (or point's) value.
    Last,
    /// Every sample added up (`frames.long`: the long frames in the window).
    Sum,
    /// [`Stat::Sum`] per second of samples.
    PerS,
    /// [`Stat::Sum`] per minute of samples.
    PerMin,
    /// The window's end over its start: the mean of its last tenth of points over its first tenth's
    /// (`mem.footprint growth <= 1.5x`).
    Growth,
    /// How many samples the window holds.
    Count,
    /// The samples' standard deviation (population).
    Stddev,
}

impl Stat {
    pub const ALL: [Stat; 14] = [
        Stat::Mean,
        Stat::Min,
        Stat::Max,
        Stat::P50,
        Stat::P90,
        Stat::P95,
        Stat::P99,
        Stat::Last,
        Stat::Sum,
        Stat::PerS,
        Stat::PerMin,
        Stat::Growth,
        Stat::Count,
        Stat::Stddev,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Stat::Mean => "mean",
            Stat::Min => "min",
            Stat::Max => "max",
            Stat::P50 => "p50",
            Stat::P90 => "p90",
            Stat::P95 => "p95",
            Stat::P99 => "p99",
            Stat::Last => "last",
            Stat::Sum => "sum",
            Stat::PerS => "per_s",
            Stat::PerMin => "per_min",
            Stat::Growth => "growth",
            Stat::Count => "count",
            Stat::Stddev => "stddev",
        }
    }

    /// Parses a statistic's name; `median` is `p50`, `avg` is `mean`.
    pub fn parse(s: &str) -> Option<Stat> {
        match s.to_ascii_lowercase().as_str() {
            "median" => Some(Stat::P50),
            "avg" | "average" => Some(Stat::Mean),
            s => Stat::ALL.into_iter().find(|t| t.as_str() == s),
        }
    }

    /// Whether the statistic is a level that doesn't grow with the window's length, so one taken
    /// over a fifth of a window estimates the whole window's: what its noise can be measured from.
    pub fn intensive(self) -> bool {
        !matches!(self, Stat::Sum | Stat::Count | Stat::Growth | Stat::Min | Stat::Max)
    }

    /// The unit of the statistic of a metric in `unit`: `growth` is a ratio, `count` samples,
    /// rates are the metric's per second or minute.
    pub fn unit(self, unit: Option<&str>) -> Option<String> {
        match self {
            Stat::Growth => Some("x".into()),
            Stat::Count => Some("samples".into()),
            Stat::PerS => Some(format!("{}/s", unit.unwrap_or("1"))),
            Stat::PerMin => Some(format!("{}/min", unit.unwrap_or("1"))),
            _ => unit.map(str::to_owned),
        }
    }
}

impl fmt::Display for Stat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether `stat` is exact over a window of raw samples (`raw`) or of rollups: min, max, mean, sum,
/// count and the last value are exact over either; percentiles, `stddev`, rates and `growth` only
/// over raw samples.
pub fn exact_over(raw: bool, stat: Stat) -> bool {
    raw || matches!(stat, Stat::Mean | Stat::Min | Stat::Max | Stat::Sum | Stat::Count | Stat::Last)
}

/// A window of one metric's points, oldest first, NaN points left out.
#[derive(Clone, Debug)]
pub struct Window<'a> {
    points: Vec<&'a Agg>,
    raw: bool,
}

impl<'a> Window<'a> {
    /// The window over `points` (time-ordered); `raw` when each is one sample.
    pub fn new(points: &'a [Agg], raw: bool) -> Window<'a> {
        Window { points: points.iter().filter(|p| p.count > 0 && !p.mean.is_nan()).collect(), raw }
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// How many samples it holds.
    pub fn samples(&self) -> u64 {
        self.points.iter().map(|p| u64::from(p.count)).sum()
    }

    /// Whether `stat` is exact over this window, or read from rollups' means.
    pub fn exact(&self, stat: Stat) -> bool {
        exact_over(self.raw, stat)
    }

    /// Whether the window holds raw samples (not rollups).
    pub fn raw(&self) -> bool {
        self.raw
    }

    /// The seconds a sample stands for: the median gap between raw samples, else [`SAMPLE_S`].
    fn sample_s(&self) -> f64 {
        if !self.raw || self.points.len() < 2 {
            return SAMPLE_S;
        }
        let mut gaps: Vec<i64> = self.points.windows(2).map(|w| w[1].t - w[0].t).filter(|g| *g > 0).collect();
        if gaps.is_empty() {
            return SAMPLE_S;
        }
        gaps.sort_unstable();
        gaps[(gaps.len() - 1) / 2] as f64 / 1000.0
    }

    /// `stat` over the window, or `None` when it has no samples (or, for `growth`, starts at 0).
    pub fn stat(&self, stat: Stat) -> Option<f64> {
        if self.points.is_empty() {
            return None;
        }
        let n = self.samples() as f64;
        let sum = || self.points.iter().map(|p| p.mean * f64::from(p.count)).sum::<f64>();
        Some(match stat {
            Stat::Mean => sum() / n,
            Stat::Min => self.points.iter().map(|p| p.min).fold(f64::INFINITY, f64::min),
            Stat::Max => self.points.iter().map(|p| p.max).fold(f64::NEG_INFINITY, f64::max),
            Stat::P50 => self.percentile(0.50),
            Stat::P90 => self.percentile(0.90),
            Stat::P95 => self.percentile(0.95),
            Stat::P99 => self.percentile(0.99),
            Stat::Last => self.points[self.points.len() - 1].mean,
            Stat::Sum => sum(),
            Stat::PerS => sum() / (n * self.sample_s()),
            Stat::PerMin => sum() / (n * self.sample_s()) * 60.0,
            Stat::Count => n,
            Stat::Stddev => {
                let mean = sum() / n;
                (self.points.iter().map(|p| (p.mean - mean).powi(2) * f64::from(p.count)).sum::<f64>() / n).sqrt()
            }
            Stat::Growth => {
                let k = (self.points.len() / 10).max(1);
                let level = |ps: &[&Agg]| {
                    let c: f64 = ps.iter().map(|p| f64::from(p.count)).sum();
                    ps.iter().map(|p| p.mean * f64::from(p.count)).sum::<f64>() / c
                };
                let (start, end) = (level(&self.points[..k]), level(&self.points[self.points.len() - k..]));
                if start <= 0.0 {
                    return None;
                }
                end / start
            }
        })
    }

    /// The nearest-rank `q` quantile of the samples (of each point's mean, weighted by its count).
    fn percentile(&self, q: f64) -> f64 {
        let mut vs: Vec<(f64, u32)> = self.points.iter().map(|p| (p.mean, p.count)).collect();
        vs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let rank = ((q * self.samples() as f64).ceil() as u64).max(1);
        let mut seen = 0u64;
        for (v, c) in &vs {
            seen += u64::from(*c);
            if seen >= rank {
                return *v;
            }
        }
        vs[vs.len() - 1].0
    }

    /// The noise of `stat` over this window: the standard error of its value, estimated from the
    /// spread of the same statistic over [`CHUNKS`] equal parts of the window (their standard
    /// deviation over the square root of their number). `None` for a statistic that isn't a level
    /// ([`Stat::intensive`]) or a window under two points a chunk.
    pub fn spread(&self, stat: Stat) -> Option<f64> {
        if !stat.intensive() || self.points.len() < 2 * CHUNKS {
            return None;
        }
        let size = self.points.len() / CHUNKS;
        let values: Vec<f64> = (0..CHUNKS)
            .filter_map(|i| {
                let end = if i == CHUNKS - 1 { self.points.len() } else { (i + 1) * size };
                Window { points: self.points[i * size..end].to_vec(), raw: self.raw }.stat(stat)
            })
            .collect();
        if values.len() < 2 {
            return None;
        }
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        let var = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (values.len() - 1) as f64;
        Some((var / values.len() as f64).sqrt())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One sample a second from `t0` (ms).
    fn raw(t0: i64, values: &[f64]) -> Vec<Agg> {
        values.iter().enumerate().map(|(i, v)| Agg::sample(t0 + i as i64 * 1000, *v)).collect()
    }

    fn close(a: Option<f64>, b: f64) -> bool {
        a.is_some_and(|a| (a - b).abs() < 1e-9)
    }

    #[test]
    fn names_round_trip() {
        for s in Stat::ALL {
            assert_eq!(Stat::parse(s.as_str()), Some(s));
        }
        assert_eq!(Stat::parse("median"), Some(Stat::P50));
        assert_eq!(Stat::parse("AVG"), Some(Stat::Mean));
        assert_eq!(Stat::parse("p42"), None);
        assert_eq!(Stat::Growth.unit(Some("bytes")).as_deref(), Some("x"));
        assert_eq!(Stat::PerMin.unit(Some("frames")).as_deref(), Some("frames/min"));
        assert_eq!(Stat::P95.unit(Some("ms")).as_deref(), Some("ms"));
    }

    #[test]
    fn each_statistic_over_raw_samples() {
        // 1..=100: the textbook nearest-rank percentiles.
        let values: Vec<f64> = (1..=100).map(f64::from).collect();
        let pts = raw(0, &values);
        let w = Window::new(&pts, true);
        for (stat, want) in [
            (Stat::Mean, 50.5),
            (Stat::Min, 1.0),
            (Stat::Max, 100.0),
            (Stat::P50, 50.0),
            (Stat::P90, 90.0),
            (Stat::P95, 95.0),
            (Stat::P99, 99.0),
            (Stat::Last, 100.0),
            (Stat::Sum, 5050.0),
            (Stat::PerS, 50.5),
            (Stat::PerMin, 3030.0),
            (Stat::Count, 100.0),
        ] {
            assert!(close(w.stat(stat), want), "{stat}: {:?}", w.stat(stat));
            assert!(w.exact(stat), "{stat}");
        }
        assert!(close(w.stat(Stat::Stddev), (9999.0f64 / 12.0).sqrt()));
        // The last tenth (91..=100, mean 95.5) over the first (1..=10, mean 5.5).
        assert!(close(w.stat(Stat::Growth), 95.5 / 5.5));
    }

    #[test]
    fn rates_follow_the_sampling_interval() {
        // A long frame every other sample, sampled every 2 s: 0.25 long frames a second.
        let pts: Vec<Agg> = (0..20).map(|i| Agg::sample(i * 2000, (i % 2) as f64)).collect();
        let w = Window::new(&pts, true);
        assert!(close(w.stat(Stat::PerS), 0.25));
        assert!(close(w.stat(Stat::PerMin), 15.0));
        // A lone sample stands for a second.
        let one = raw(0, &[3.0]);
        assert!(close(Window::new(&one, true).stat(Stat::PerMin), 180.0));
    }

    #[test]
    fn rollups_weight_each_point_by_its_count() {
        let pts = [
            Agg { t: 0, min: 50.0, max: 60.0, mean: 55.0, p95: 60.0, count: 9 },
            Agg { t: 10_000, min: 10.0, max: 20.0, mean: 15.0, p95: 20.0, count: 1 },
        ];
        let w = Window::new(&pts, false);
        assert!(close(w.stat(Stat::Mean), 51.0));
        assert!(close(w.stat(Stat::Min), 10.0));
        assert!(close(w.stat(Stat::Max), 60.0));
        assert!(close(w.stat(Stat::P50), 55.0), "nine of ten samples sit at 55");
        assert!(close(w.stat(Stat::P95), 55.0));
        assert!(close(w.stat(Stat::Sum), 510.0));
        assert!(close(w.stat(Stat::Count), 10.0));
        assert!(w.exact(Stat::Mean) && !w.exact(Stat::P95) && !w.exact(Stat::Growth));
    }

    #[test]
    fn nothing_to_read_is_none() {
        let w = Window::new(&[], true);
        assert!(w.is_empty());
        for s in Stat::ALL {
            assert_eq!(w.stat(s), None, "{s}");
        }
        // NaN points (a metric with no reading) are left out.
        let pts = [Agg::sample(0, f64::NAN)];
        assert!(Window::new(&pts, true).is_empty());
        // Growth from nothing has no ratio.
        let zeros = raw(0, &[0.0, 0.0, 5.0]);
        assert_eq!(Window::new(&zeros, true).stat(Stat::Growth), None);
    }

    #[test]
    fn spread_is_the_standard_error_of_the_chunks() {
        // A steady 60 has no noise.
        let flat = raw(0, &[60.0; 50]);
        assert!(close(Window::new(&flat, true).spread(Stat::Mean), 0.0));
        // Five chunks at 50, 55, 60, 65, 70: their sd is sqrt(62.5), over sqrt(5).
        let mut values = Vec::new();
        for level in [50.0, 55.0, 60.0, 65.0, 70.0] {
            values.extend([level; 10]);
        }
        let pts = raw(0, &values);
        let w = Window::new(&pts, true);
        assert!(close(w.spread(Stat::P50), (62.5f64 / 5.0).sqrt()));
        // Not a level, or too few points.
        assert_eq!(w.spread(Stat::Sum), None);
        assert_eq!(w.spread(Stat::Growth), None);
        let short = raw(0, &[1.0; 9]);
        assert_eq!(Window::new(&short, true).spread(Stat::Mean), None);
    }
}
