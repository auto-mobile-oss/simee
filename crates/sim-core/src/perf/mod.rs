//! Performance history, kept twice (#664): a compact time-series store queryable by device, metric
//! and time range, and in-depth records (capture artifacts, detailed events) that link to it by
//! device and span. Both live under `~/.simee/perf/` ([`store::Store::default_root`]):
//!
//! ```text
//! series/<device>/{raw,10s,1m}/<start>.seg   Gorilla-style blocks (codec), one tier each (tier)
//! series/<device>/writer.lock                the one writer's lock (store::Writer)
//! records/<device>/<id>/manifest.json        a record and its artifact (record)
//! records/index.jsonl                        every manifest, append-only
//! retention.json                             how long each tier and the records are kept
//! ```
//!
//! Raw samples are kept 24 h, 10 s rollups (min, max, mean, p95, count) 7 days and 1 min rollups
//! 90 days, by default, and the writer enforces that (store). Directories are 0700 and files 0600.
//! The format, the live reads and their lag, crash safety and the measured costs:
//! docs/research/perf-store.md.
//!
//! Unlike the rest of this crate, this module reads and writes files: it is the store's whole
//! logic, tested against temporary directories, so every front end (the API, the desktop) shares
//! one implementation.

pub mod codec;
mod private;
pub mod record;
pub mod store;
pub mod tier;

/// The metric names both platforms share, with their units. Platform-specific detail goes under
/// `native.` (`native.ios.hitches`, `native.android.jank_pct`).
pub const METRICS: &[(&str, &str)] =
    &[("frames.fps", "frames/s"), ("frames.long", "frames"), ("cpu.pct", "% of a core"), ("mem.footprint", "bytes"), ("energy.w", "W")];

/// The unit of a shared metric.
pub fn unit(metric: &str) -> Option<&'static str> {
    METRICS.iter().find(|(m, _)| *m == metric).map(|(_, u)| *u)
}

/// Whether `name` is a metric name: 1 to 64 lowercase letters, digits, `.` and `_`, starting with a
/// letter.
pub fn valid_metric(name: &str) -> bool {
    name.len() <= codec::MAX_METRIC
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '_')
}

/// Whether `id` can name a device's directory: a UDID or an AVD name (letters, digits, `.`, `_` and
/// `-`, not starting with `.`), at most 128 bytes.
pub fn valid_device(id: &str) -> bool {
    (1..=128).contains(&id.len()) && !id.starts_with('.') && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for m in ["frames.fps", "native.ios.hitches", "cpu.pct"] {
            assert!(valid_metric(m), "{m}");
        }
        for m in ["", "CPU", "1cpu", "cpu pct", "cpu/pct", &"a".repeat(65)] {
            assert!(!valid_metric(m), "{m}");
        }
        for d in ["8B529975-BB5F-4ED5-8309-0FF04764BAE6", "Pixel_9_API_36", "pixel.fold"] {
            assert!(valid_device(d), "{d}");
        }
        for d in ["", "..", ".hidden", "a/b", "a\\b", "a b"] {
            assert!(!valid_device(d), "{d}");
        }
        assert_eq!(unit("energy.w"), Some("W"));
        assert_eq!(unit("native.x"), None);
    }
}
