//! What `recording_attach`, the automatic attach of a perf record and the perf window copy decide
//! before touching a file (#1045; design: docs/design/record-playback.md, sections 1 and 6): an
//! attachment's kind and its checked file name, where a perf record's Unix-ms range falls on the
//! recording clock, and how a recording's `perf/samples.jsonl` is filled where the live sampler
//! left a gap. No file I/O.

use sim_core::clock::ClockMap;

use super::events::Sample;
use super::store::valid_attachment_name;

/// The metrics a recording's `perf/samples.jsonl` carries: sampled live at 1 Hz where the host's
/// frame monitor has them, and filled from the perf store at stop where the store has more.
pub const PERF_METRICS: [&str; 4] = ["frames.fps", "frames.long", "cpu.pct", "mem.footprint"];

/// How near an existing sample of the same metric makes a store point redundant: half the 1 Hz
/// sampling step.
pub const GAP_TOLERANCE_NS: i64 = 500_000_000;

/// The longest attachment kind.
const MAX_KIND: usize = 32;

/// Whether `kind` names a kind of attachment: lowercase letters, digits, `_` and `-`, at most 32
/// bytes, starting with a letter (`perfetto`, `xctrace`, `ui_updates`, `hprof`, `memgraph`,
/// `budget_breach`, or a client's own).
pub fn valid_kind(kind: &str) -> bool {
    kind.len() <= MAX_KIND
        && kind.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && kind.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
}

/// The attachment kind of a perf store record of `kind` and `format`, when a live recording takes
/// it in on its own: Perfetto traces and xctrace bundles, `ui_updates.json`, heap dumps, memgraphs
/// and budget breaches. `None` for the rest (a hang, an app death, an audit: events, not captures).
pub fn kind_of_record(kind: &str, format: &str) -> Option<&'static str> {
    match (kind, format) {
        ("trace", "xctrace") => Some("xctrace"),
        ("trace", _) => Some("perfetto"),
        ("hprof", _) => Some("hprof"),
        ("memgraph", _) => Some("memgraph"),
        ("ui_updates", _) => Some("ui_updates"),
        ("budget_breach", _) => Some("budget_breach"),
        _ => None,
    }
}

/// The file name an attachment gets in `attachments/`: `requested` when given, else the last
/// component of `source` (a path or a name). It must be one plain name ([`valid_attachment_name`]):
/// a name that could leave the directory, or hide, is refused rather than repaired.
pub fn file_name(requested: Option<&str>, source: &str) -> Result<String, String> {
    let (name, given) = match requested {
        Some(n) => (n, true),
        None => (source.rsplit(['/', '\\']).next().unwrap_or(source), false),
    };
    if valid_attachment_name(name) {
        return Ok(name.to_owned());
    }
    let hint = if given {
        "`name` is one file name of letters, digits, `.`, `_` and `-`, not starting with `.`, at most 128 bytes"
    } else {
        "pass `name`: one file name of letters, digits, `.`, `_` and `-`, not starting with `.`, at most 128 bytes"
    };
    Err(format!("{name:?} can't be an attachment's file name: {hint}"))
}

/// `name`, or `name` with `-2`, `-3`… before its extension, so that it isn't one of `taken`.
pub fn unique_name(taken: &[&str], name: &str) -> String {
    if !taken.contains(&name) {
        return name.to_owned();
    }
    // A leading dot never starts the extension (names don't start with one anyway).
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    (2u32..)
        .map(|n| format!("{stem}-{n}{ext}"))
        .find(|c| !taken.contains(&c.as_str()) && valid_attachment_name(c))
        .unwrap_or_else(|| name.to_owned())
}

/// A Unix-ms time as nanoseconds on the recording clock (from `origin_mono_ns`), through the
/// clock's snapshots; floored at 0. `None` when the clock has no snapshot.
pub fn unix_ms_to_t(map: &ClockMap, origin_mono_ns: u64, unix_ms: i64) -> Option<u64> {
    let unix_ns = u64::try_from(unix_ms).ok()?.checked_mul(1_000_000)?;
    Some(map.wall_to_mono(unix_ns)?.saturating_sub(origin_mono_ns))
}

/// A perf record's `[t0, t1]` (Unix ms) on the recording clock.
pub fn record_range(map: &ClockMap, origin_mono_ns: u64, t0_ms: i64, t1_ms: i64) -> Option<(u64, u64)> {
    let (a, b) = (unix_ms_to_t(map, origin_mono_ns, t0_ms)?, unix_ms_to_t(map, origin_mono_ns, t1_ms)?);
    Some((a, b.max(a)))
}

/// An attachment's range: the caller's `t0_ns` and `t1_ns` over the perf record's range, over the
/// recording's whole span (`0` to `limit_ns`, how far its clock has run). An end past the limit is
/// cut to it; a start past it, or an end before the start, is refused.
pub fn resolve_range(t0: Option<u64>, t1: Option<u64>, record: Option<(u64, u64)>, limit_ns: u64) -> Result<(u64, u64), String> {
    let (d0, d1) = record.unwrap_or((0, limit_ns));
    let (t0, t1) = (t0.unwrap_or(d0), t1.unwrap_or(d1));
    if t0 > limit_ns {
        return Err(format!("`t0_ns` ({t0}) is after the end of the recording ({limit_ns} ns)"));
    }
    if t1 < t0 {
        return Err(format!("`t1_ns` ({t1}) is before `t0_ns` ({t0})"));
    }
    Ok((t0, t1.min(limit_ns)))
}

/// Whether a perf record spanning `[t0_ms, t1_ms]` (Unix ms) belongs to a recording that started
/// at `origin_unix_ns` and, while it records (`ended_unix_ns` none), is still running: the record
/// ends after the recording began and starts before it ended.
pub fn overlaps_recording(origin_unix_ns: u64, ended_unix_ns: Option<u64>, t0_ms: i64, t1_ms: i64) -> bool {
    let to_ns = |ms: i64| u64::try_from(ms).unwrap_or(0).saturating_mul(1_000_000);
    to_ns(t1_ms) >= origin_unix_ns && ended_unix_ns.is_none_or(|end| to_ns(t0_ms) <= end)
}

/// `existing` (the live sampler's rows) with the `extra` rows added wherever `extra`'s metric has
/// no sample within [`GAP_TOLERANCE_NS`] of it, in time order (ties keep the live row first).
/// Rows of other metrics and negative times are dropped from `extra`.
pub fn fill_gaps(mut existing: Vec<Sample>, extra: Vec<Sample>) -> Vec<Sample> {
    let mut added: Vec<Sample> = Vec::new();
    // Per metric, the times already covered, sorted.
    let mut covered: std::collections::HashMap<String, Vec<i64>> = std::collections::HashMap::new();
    for s in &existing {
        covered.entry(s.m.clone()).or_default().push(s.t);
    }
    for times in covered.values_mut() {
        times.sort_unstable();
    }
    let mut extra: Vec<Sample> = extra.into_iter().filter(|s| s.t >= 0 && PERF_METRICS.contains(&s.m.as_str())).collect();
    extra.sort_by_key(|s| s.t);
    for s in extra {
        let times = covered.entry(s.m.clone()).or_default();
        let i = times.partition_point(|&t| t < s.t - GAP_TOLERANCE_NS);
        if times.get(i).is_some_and(|&t| t <= s.t + GAP_TOLERANCE_NS) {
            continue;
        }
        times.insert(i, s.t);
        added.push(s);
    }
    existing.extend(added);
    existing.sort_by_key(|s| s.t);
    existing
}

/// The distinct metrics of `rows`, in [`PERF_METRICS`]' order first, then the rest sorted.
pub fn metrics_of(rows: &[Sample]) -> Vec<String> {
    let mut names: Vec<String> = rows.iter().map(|s| s.m.clone()).collect();
    names.sort();
    names.dedup();
    names.sort_by_key(|n| PERF_METRICS.iter().position(|m| m == n).unwrap_or(PERF_METRICS.len()));
    names
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use sim_core::clock::Snapshot;

    fn s(t: i64, m: &str, v: f64) -> Sample {
        Sample { t, m: m.into(), v }
    }

    #[test]
    fn kinds_are_lowercase_words() {
        for k in ["perfetto", "xctrace", "ui_updates", "budget-breach", "hprof2"] {
            assert!(valid_kind(k), "{k}");
        }
        for k in ["", "Perfetto", "2fast", "a b", "../x", "a/b", &"k".repeat(33)] {
            assert!(!valid_kind(k), "{k:?}");
        }
    }

    #[test]
    fn records_that_a_live_recording_takes_in() {
        assert_eq!(kind_of_record("trace", "perfetto-trace"), Some("perfetto"));
        assert_eq!(kind_of_record("trace", "xctrace"), Some("xctrace"));
        assert_eq!(kind_of_record("hprof", "hprof"), Some("hprof"));
        assert_eq!(kind_of_record("memgraph", "memgraph"), Some("memgraph"));
        assert_eq!(kind_of_record("ui_updates", "json"), Some("ui_updates"));
        assert_eq!(kind_of_record("budget_breach", "json"), Some("budget_breach"));
        for kind in ["long_frames", "hang", "app_death", "audit"] {
            assert_eq!(kind_of_record(kind, "json"), None, "{kind}");
        }
    }

    #[test]
    fn a_name_is_one_plain_file_name_or_refused() {
        assert_eq!(file_name(None, "/tmp/run/trace.perfetto").unwrap(), "trace.perfetto");
        assert_eq!(file_name(None, "C:\\cap\\a.trace").unwrap(), "a.trace");
        assert_eq!(file_name(Some("mine.json"), "/tmp/x").unwrap(), "mine.json");
        for bad in ["../x", "a/b", "a\\b", ".hidden", "", "a b", "x\0y", &"n".repeat(129)] {
            let e = file_name(Some(bad), "/tmp/ok.bin").unwrap_err();
            assert!(e.contains("`name`"), "{bad:?}: {e}");
        }
        // A path with no usable last component asks for a name.
        assert!(file_name(None, "/tmp/dir/").unwrap_err().contains("pass `name`"));
        assert!(file_name(None, "/tmp/..").unwrap_err().contains("pass `name`"));
        assert!(file_name(None, "/tmp/.bashrc").is_err());
    }

    #[test]
    fn a_taken_name_gets_a_number_before_its_extension() {
        assert_eq!(unique_name(&[], "t.perfetto"), "t.perfetto");
        assert_eq!(unique_name(&["t.perfetto"], "t.perfetto"), "t-2.perfetto");
        assert_eq!(unique_name(&["t.perfetto", "t-2.perfetto"], "t.perfetto"), "t-3.perfetto");
        assert_eq!(unique_name(&["dump"], "dump"), "dump-2");
        assert_eq!(unique_name(&["a.b.c"], "a.b.c"), "a.b-2.c");
    }

    fn map() -> ClockMap {
        // Mono 1000 s was 5000 s of Unix time; a step of 2 s after mono 1010 s.
        ClockMap {
            snapshots: vec![
                Snapshot { mono_ns: 1_000_000_000_000, unix_ns: 5_000_000_000_000 },
                Snapshot { mono_ns: 1_010_000_000_000, unix_ns: 5_012_000_000_000 },
            ],
        }
    }

    #[test]
    fn a_unix_ms_range_goes_through_the_clock_snapshots() {
        let origin = 1_000_000_000_000;
        // 5003 s: 3 s after the start, by the first snapshot.
        assert_eq!(unix_ms_to_t(&map(), origin, 5_003_000), Some(3_000_000_000));
        // 5013 s: by the second snapshot (the step), 11 s... 1010 + 1 s - origin.
        assert_eq!(unix_ms_to_t(&map(), origin, 5_013_000), Some(11_000_000_000));
        assert_eq!(record_range(&map(), origin, 5_003_000, 5_008_000), Some((3_000_000_000, 8_000_000_000)));
        // Before the recording began: floored at 0; an inverted record is an instant.
        assert_eq!(record_range(&map(), origin, 4_000_000, 4_500_000), Some((0, 0)));
        assert_eq!(record_range(&map(), origin, 5_005_000, 5_004_000), Some((5_000_000_000, 5_000_000_000)));
        assert_eq!(unix_ms_to_t(&ClockMap::default(), origin, 5_003_000), None);
        assert_eq!(unix_ms_to_t(&map(), origin, -1), None);
    }

    #[test]
    fn a_range_is_the_callers_then_the_records_then_the_whole_span() {
        assert_eq!(resolve_range(None, None, None, 9), Ok((0, 9)));
        assert_eq!(resolve_range(None, None, Some((2, 5)), 9), Ok((2, 5)));
        assert_eq!(resolve_range(Some(3), None, Some((2, 5)), 9), Ok((3, 5)));
        assert_eq!(resolve_range(None, Some(4), None, 9), Ok((0, 4)));
        assert!(resolve_range(Some(6), Some(5), None, 9).unwrap_err().contains("before"));
        // Past the recording: the end is cut to it, a start is refused.
        assert_eq!(resolve_range(None, Some(50), None, 9), Ok((0, 9)));
        assert_eq!(resolve_range(None, None, Some((2, 50)), 9), Ok((2, 9)));
        assert!(resolve_range(Some(10), None, None, 9).unwrap_err().contains("after the end"));
        assert!(resolve_range(None, None, Some((12, 15)), 9).is_err());
        // A caller's start past the record's end is inverted, not clamped.
        assert!(resolve_range(Some(8), None, Some((2, 5)), 9).is_err());
    }

    #[test]
    fn a_record_belongs_to_a_recording_it_overlaps_in_time() {
        let origin = 5_000_000_000_000u64;
        assert!(overlaps_recording(origin, None, 5_003_000, 5_008_000), "running: anything since the start");
        assert!(overlaps_recording(origin, None, 4_990_000, 5_001_000), "began before, ended in it");
        assert!(!overlaps_recording(origin, None, 4_000_000, 4_999_000), "ended before it began");
        let end = Some(5_010_000_000_000u64);
        assert!(overlaps_recording(origin, end, 5_009_000, 5_020_000));
        assert!(!overlaps_recording(origin, end, 5_011_000, 5_020_000), "began after it ended");
    }

    #[test]
    fn the_store_fills_only_where_the_live_sampler_has_a_gap() {
        let live = vec![s(1_000_000_000, "frames.fps", 60.0), s(2_000_000_000, "frames.fps", 59.0), s(5_000_000_000, "frames.fps", 58.0)];
        let store = vec![
            s(1_100_000_000, "frames.fps", 1.0),        // within 500 ms of a live sample
            s(3_000_000_000, "frames.fps", 57.0),       // a gap
            s(4_000_000_000, "frames.fps", 56.0),       // a gap
            s(4_200_000_000, "frames.fps", 55.0),       // within 500 ms of the one just added
            s(1_000_000_000, "cpu.pct", 12.0),          // a metric the live sampler never had
            s(2_000_000_000, "host.load_per_cpu", 1.0), // not a recording metric
            s(-5, "cpu.pct", 3.0),                      // before the recording
        ];
        let rows = fill_gaps(live, store);
        let got: Vec<(i64, &str, f64)> = rows.iter().map(|r| (r.t, r.m.as_str(), r.v)).collect();
        assert_eq!(
            got,
            vec![
                (1_000_000_000, "frames.fps", 60.0),
                (1_000_000_000, "cpu.pct", 12.0),
                (2_000_000_000, "frames.fps", 59.0),
                (3_000_000_000, "frames.fps", 57.0),
                (4_000_000_000, "frames.fps", 56.0),
                (5_000_000_000, "frames.fps", 58.0),
            ]
        );
        assert_eq!(metrics_of(&rows), ["frames.fps", "cpu.pct"]);
    }

    #[test]
    fn nothing_to_fill_leaves_the_rows_as_they_are() {
        let live = vec![s(1, "frames.fps", 60.0), s(2, "frames.long", 0.0)];
        assert_eq!(fill_gaps(live.clone(), Vec::new()), live);
        assert_eq!(metrics_of(&[]), Vec::<String>::new());
    }
}
