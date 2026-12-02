//! Baselines (#670): a named, saved window of a device's series statistics, what a check
//! ([`super::budget`]) compares a new window with. Each is a JSON file,
//! `baselines/<device>/<name>.json` under the store's root, private like the rest of the store.
//!
//! A baseline keeps, per metric, every [`Stat`] of its window and each level's noise (its
//! [`Window::spread`]: the standard error the window's own chunks show). Recording the same name
//! again replaces it, or, with a `weight`, folds the new window in: each statistic becomes the
//! weighted mean of the old and the new, and its noise grows by how far apart the runs were (the
//! variance of the two-run mixture), so run-to-run spread is learned as runs accumulate. A
//! baseline expires `ttl_d` days after it was last recorded: an app changes, and a stale baseline
//! is reported as such rather than trusted.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::stats::{Stat, Window};
use super::{private_dir, replace_file, valid_device};

/// Days a baseline is trusted after it was last recorded, unless the caller says.
pub const DEFAULT_TTL_D: u32 = 30;

const DAY_MS: i64 = 86_400_000;

/// Whether `name` can name a baseline: 1 to 64 letters, digits, `.`, `_` and `-`, starting with a
/// letter or digit.
pub fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// One metric's statistics in a baseline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetricBaseline {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Samples behind it (the last run's).
    pub samples: u64,
    /// Whether its window was raw samples (every statistic exact), not rollups' means: a check
    /// compares a percentile only with one read the same way. `None`: unknown, a baseline recorded
    /// before this was kept (simee 0.2's first `perf_baseline`); it is compared as if read the same
    /// way as the check's window, and a run folded in sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact: Option<bool>,
    /// Each statistic by name (`p50`, `per_min`...).
    pub stats: BTreeMap<String, f64>,
    /// Each level's noise by name: its standard error. A statistic without one has none measured.
    #[serde(default)]
    pub spread: BTreeMap<String, f64>,
}

impl MetricBaseline {
    /// The statistics of `w`, or `None` when it holds no samples.
    pub fn of(w: &Window<'_>, unit: Option<&str>) -> Option<MetricBaseline> {
        if w.is_empty() {
            return None;
        }
        let mut stats = BTreeMap::new();
        let mut spread = BTreeMap::new();
        for s in Stat::ALL {
            if let Some(v) = w.stat(s) {
                stats.insert(s.as_str().to_owned(), v);
            }
            if let Some(e) = w.spread(s) {
                spread.insert(s.as_str().to_owned(), e);
            }
        }
        Some(MetricBaseline { unit: unit.map(str::to_owned), samples: w.samples(), exact: Some(w.raw()), stats, spread })
    }

    pub fn stat(&self, s: Stat) -> Option<f64> {
        self.stats.get(s.as_str()).copied()
    }

    pub fn spread(&self, s: Stat) -> Option<f64> {
        self.spread.get(s.as_str()).copied()
    }

    /// `new` folded into this one at `weight` (in (0, 1]): each statistic the weighted mean, and
    /// its noise the standard deviation of the two-run mixture,
    /// `sqrt((1-w)·old² + w·new² + w(1-w)·(new-old)²)`, so two runs far apart widen it.
    pub fn merge(&self, new: &MetricBaseline, weight: f64) -> MetricBaseline {
        let w = weight.clamp(f64::MIN_POSITIVE, 1.0);
        let mut out = new.clone();
        // A mix of raw and rolled-up runs is exact only if both were; an unknown one takes the
        // new run's (a baseline recorded before exactness was kept is repaired by folding in).
        out.exact = match (self.exact, new.exact) {
            (Some(a), Some(b)) => Some(a && b),
            (a, b) => b.or(a),
        };
        for (name, n) in &new.stats {
            let Some(o) = self.stats.get(name) else { continue };
            out.stats.insert(name.clone(), (1.0 - w) * o + w * n);
            let (so, sn) = (self.spread.get(name), new.spread.get(name));
            if so.is_some() || sn.is_some() {
                let (so, sn) = (so.copied().unwrap_or(0.0), sn.copied().unwrap_or(0.0));
                let var = (1.0 - w) * so * so + w * sn * sn + w * (1.0 - w) * (n - o).powi(2);
                out.spread.insert(name.clone(), var.sqrt());
            }
        }
        out
    }
}

/// A named, saved window of a device's statistics.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Baseline {
    pub name: String,
    pub device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// The (last) window it was recorded over, Unix ms.
    pub from: i64,
    pub to: i64,
    /// When it was first recorded, and last.
    pub created: i64,
    pub updated: i64,
    /// When it stops being trusted, Unix ms.
    pub expires: i64,
    /// How many windows were folded into it.
    pub runs: u32,
    /// The weight the last run was folded in at (1 when it replaced the baseline).
    pub weight: f64,
    /// The host's 1-minute load over its CPUs when it was recorded: the highest of its runs. A
    /// baseline recorded on a loaded host isn't compared with.
    #[serde(default)]
    pub host_load: Option<f64>,
    pub metrics: BTreeMap<String, MetricBaseline>,
}

impl Baseline {
    /// A first run, recorded at `now`, trusted for `ttl_d` days.
    pub fn new(name: &str, device: &str, app: Option<&str>, (from, to): (i64, i64), now: i64, ttl_d: u32) -> Baseline {
        Baseline {
            name: name.to_owned(),
            device: device.to_owned(),
            app: app.map(str::to_owned),
            from,
            to,
            created: now,
            updated: now,
            expires: now.saturating_add(i64::from(ttl_d).saturating_mul(DAY_MS)),
            runs: 1,
            weight: 1.0,
            host_load: None,
            metrics: BTreeMap::new(),
        }
    }

    pub fn expired(&self, now: i64) -> bool {
        now >= self.expires
    }

    /// `run` (a first run, [`Baseline::new`]) folded into this baseline at `weight`: metrics in
    /// both merged ([`MetricBaseline::merge`]), the others kept from whichever has them. The window,
    /// `updated` and `expires` are the new run's.
    pub fn merge(&self, run: Baseline, weight: f64) -> Baseline {
        let mut metrics = self.metrics.clone();
        for (m, new) in run.metrics {
            let merged = match self.metrics.get(&m) {
                Some(old) => old.merge(&new, weight),
                None => new,
            };
            metrics.insert(m, merged);
        }
        let host_load = match (self.host_load, run.host_load) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        Baseline {
            created: self.created,
            runs: self.runs.saturating_add(1),
            weight,
            metrics,
            host_load,
            app: run.app.or(self.app.clone()),
            ..run
        }
    }
}

/// The saved baselines, under `<store>/baselines`.
#[derive(Clone, Debug)]
pub struct Baselines {
    root: PathBuf,
}

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

impl Baselines {
    pub fn new(root: impl Into<PathBuf>) -> Baselines {
        Baselines { root: root.into() }
    }

    fn path(&self, device: &str, name: &str) -> io::Result<PathBuf> {
        if !valid_device(device) {
            return Err(invalid(format!("`{device}` isn't a device id")));
        }
        if !valid_name(name) {
            return Err(invalid(format!("`{name}` isn't a baseline name: 1 to 64 letters, digits, `.`, `_` and `-`")));
        }
        Ok(self.root.join(device).join(format!("{name}.json")))
    }

    /// Saves `b` (replacing a baseline of its device and name), synced.
    pub fn save(&self, b: &Baseline) -> io::Result<()> {
        let path = self.path(&b.device, &b.name)?;
        private_dir(&self.root)?;
        private_dir(&self.root.join(&b.device))?;
        replace_file(&path, &serde_json::to_vec_pretty(b).map_err(io::Error::other)?)
    }

    /// `device`'s baseline `name`, if it has one.
    pub fn load(&self, device: &str, name: &str) -> io::Result<Option<Baseline>> {
        let path = self.path(device, name)?;
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Every saved baseline (or `device`'s), by device then name. A file that doesn't parse is
    /// left out.
    pub fn list(&self, device: Option<&str>) -> io::Result<Vec<Baseline>> {
        let devices = match device {
            Some(d) => {
                if !valid_device(d) {
                    return Err(invalid(format!("`{d}` isn't a device id")));
                }
                vec![d.to_owned()]
            }
            None => match fs::read_dir(&self.root) {
                Ok(rd) => rd.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|d| valid_device(d)).collect(),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(e) => return Err(e),
            },
        };
        let mut out = Vec::new();
        for d in devices {
            let rd = match fs::read_dir(self.root.join(&d)) {
                Ok(rd) => rd,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if let Some(stem) = name.strip_suffix(".json").filter(|s| valid_name(s))
                    && let Ok(Some(b)) = self.load(&d, stem)
                {
                    out.push(b);
                }
            }
        }
        out.sort_by(|a, b| (&a.device, &a.name).cmp(&(&b.device, &b.name)));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perf::tier::Agg;

    fn raw(values: &[f64]) -> Vec<Agg> {
        values.iter().enumerate().map(|(i, v)| Agg::sample(i as i64 * 1000, *v)).collect()
    }

    fn metric(values: &[f64]) -> MetricBaseline {
        let pts = raw(values);
        MetricBaseline::of(&Window::new(&pts, true), Some("frames/s")).expect("samples")
    }

    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("simee-baselines-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Temp(dir)
    }

    #[test]
    fn names() {
        for n in ["main", "release-1.2", "v2_cold", "2026-11-29"] {
            assert!(valid_name(n), "{n}");
        }
        for n in ["", ".x", "-x", "a/b", "a b", "..", &"a".repeat(65)] {
            assert!(!valid_name(n), "{n}");
        }
    }

    #[test]
    fn a_metric_keeps_every_statistic_and_the_noise_of_its_levels() {
        let m = metric(&[60.0; 30]);
        assert_eq!(m.samples, 30);
        assert_eq!(m.stat(Stat::P50), Some(60.0));
        assert_eq!(m.stat(Stat::Count), Some(30.0));
        assert_eq!(m.spread(Stat::Mean), Some(0.0));
        assert_eq!(m.spread(Stat::Sum), None, "a sum grows with the window: no chunk noise");
        assert!(MetricBaseline::of(&Window::new(&[], true), None).is_none());
    }

    #[test]
    fn merging_weights_the_runs_and_learns_their_spread() {
        let old = metric(&[60.0; 20]);
        let new = metric(&[50.0; 20]);
        let m = old.merge(&new, 0.25);
        assert_eq!(m.stat(Stat::Mean), Some(57.5));
        // Neither run had noise of its own: the spread is the runs' distance, sqrt(w(1-w))·10.
        let want = (0.25f64 * 0.75).sqrt() * 10.0;
        assert!((m.spread(Stat::Mean).expect("spread") - want).abs() < 1e-9);
        // Weight 1 is the new run alone.
        assert_eq!(old.merge(&new, 1.0).stat(Stat::P50), Some(50.0));
        assert_eq!(old.merge(&new, 1.0).spread(Stat::P50), Some(0.0));
    }

    #[test]
    fn a_baseline_expires_and_merges_its_metrics() {
        let day = DAY_MS;
        let mut first = Baseline::new("main", "pixel", Some("com.example"), (0, 60_000), day, 2);
        first.metrics.insert("frames.fps".into(), metric(&[60.0; 20]));
        first.metrics.insert("cpu.pct".into(), metric(&[10.0; 20]));
        assert!(!first.expired(2 * day) && first.expired(3 * day));
        let mut run = Baseline::new("main", "pixel", None, (100_000, 160_000), 2 * day, 30);
        run.metrics.insert("frames.fps".into(), metric(&[50.0; 20]));
        let b = first.merge(run, 0.5);
        assert_eq!((b.runs, b.created, b.updated, b.from), (2, day, 2 * day, 100_000));
        assert_eq!(b.expires, 32 * day, "the new run's TTL, from when it was recorded");
        assert_eq!(b.app.as_deref(), Some("com.example"), "kept when the run names none");
        assert_eq!(b.metrics["frames.fps"].stat(Stat::Mean), Some(55.0));
        assert_eq!(b.metrics["cpu.pct"].stat(Stat::Mean), Some(10.0), "a metric the run lacks is kept");
        assert_eq!(b.metrics["frames.fps"].exact, Some(true), "two raw runs stay exact");
        // The host load is the highest of the runs, and a rolled-up run makes the mix inexact.
        let mut loaded = first.clone();
        loaded.host_load = Some(0.4);
        let mut run = Baseline::new("main", "pixel", None, (0, 1), 2 * day, 30);
        run.host_load = Some(1.6);
        let mut rolled = metric(&[50.0; 20]);
        rolled.exact = Some(false);
        run.metrics.insert("frames.fps".into(), rolled);
        let b = loaded.merge(run, 0.5);
        assert_eq!(b.host_load, Some(1.6));
        assert_eq!(b.metrics["frames.fps"].exact, Some(false));
    }

    /// A baseline file as #787's `perf_baseline` wrote it: no `exact` per metric, no `host_load`.
    const PRE_EXACT: &str = r#"{"name": "main", "device": "pixel", "from": 0, "to": 60000, "created": 5, "updated": 5,
        "expires": 9999999999999, "runs": 1, "weight": 1.0,
        "metrics": {"frames.fps": {"unit": "frames/s", "samples": 60, "stats": {"p50": 59.5, "mean": 59.4},
            "spread": {"p50": 0.1, "mean": 0.1}}}}"#;

    #[test]
    fn a_baseline_from_before_exactness_was_kept_loads_as_unknown_and_folding_repairs_it() {
        let t = temp("pre-exact");
        fs::create_dir_all(t.0.join("pixel")).expect("dir");
        fs::write(t.0.join("pixel").join("main.json"), PRE_EXACT).expect("write");
        let b = Baselines::new(&t.0).load("pixel", "main").expect("load").expect("there");
        assert_eq!((b.metrics["frames.fps"].exact, b.host_load), (None, None), "unknown, not rollups");
        assert_eq!(b.metrics["frames.fps"].stat(Stat::P50), Some(59.5));
        let mut run = Baseline::new("main", "pixel", None, (0, 1), 10, 30);
        run.metrics.insert("frames.fps".into(), metric(&[60.0; 20]));
        assert_eq!(b.merge(run, 0.5).metrics["frames.fps"].exact, Some(true), "a raw run folded in makes it known");
        // Written back, an unknown stays absent rather than becoming `false`.
        let json = serde_json::to_value(&b).expect("json");
        assert!(json["metrics"]["frames.fps"].get("exact").is_none(), "{json}");
    }

    #[test]
    fn baselines_are_saved_loaded_and_listed() {
        let t = temp("store");
        let s = Baselines::new(&t.0);
        assert_eq!(s.list(None).expect("empty"), []);
        assert_eq!(s.load("pixel", "main").expect("none"), None);
        let mut a = Baseline::new("main", "pixel", None, (0, 1), 5, 30);
        a.metrics.insert("frames.fps".into(), metric(&[60.0; 12]));
        let b = Baseline::new("cold", "iphone", None, (0, 1), 5, 30);
        s.save(&a).expect("save");
        s.save(&b).expect("save");
        assert_eq!(s.load("pixel", "main").expect("load"), Some(a.clone()));
        let names: Vec<(String, String)> = s.list(None).expect("list").into_iter().map(|b| (b.device, b.name)).collect();
        assert_eq!(names, [("iphone".into(), "cold".into()), ("pixel".into(), "main".into())]);
        assert_eq!(s.list(Some("pixel")).expect("one device").len(), 1);
        assert_eq!(s.list(Some("nothing")).expect("no such device"), []);
        // A file that doesn't parse is left out of the list, and an error to load.
        fs::write(t.0.join("pixel").join("bad.json"), b"{").expect("write");
        assert_eq!(s.list(Some("pixel")).expect("list").len(), 1);
        assert!(s.load("pixel", "bad").is_err());
        for (d, n) in [("../x", "main"), ("pixel", "../main"), ("pixel", "")] {
            assert!(s.load(d, n).is_err(), "{d}/{n}");
        }
        #[cfg(unix)]
        {
            use crate::hostfs::PermissionsExt;
            let mode = |p: &std::path::Path| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode(&t.0.join("pixel")), 0o700);
            assert_eq!(mode(&t.0.join("pixel").join("main.json")), 0o600);
        }
    }
}
