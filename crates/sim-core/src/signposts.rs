//! Generic `os_signpost` intervals for iOS (#3305): any app's or the system's begin/end/event
//! lines from `log stream --signpost --style ndjson`, paired into intervals and named as perf
//! series. Pure: lines and a [`StreamClock`] in, intervals out; the reader, its watchdog and the
//! store belong to `sim-api`. [`crate::signpost`] has the Core Animation `Commit` special case.
//!
//! A begin and an end pair when process, subsystem, category, name and `signpostID` agree. Begins
//! that share all five nest: an end closes the latest one. Ends with no begin and begins still
//! open when the collection stops are reported, not dropped.
//!
//! The lines in the tests follow `log`'s ndjson fields (`signpostType`, `signpostID`,
//! `signpostName`, `machTimestamp`); they were written from that description, not recorded.

use std::collections::HashMap;

use serde_json::Value;

use crate::perf::codec::MAX_METRIC;
use crate::signpost::StreamClock;

pub mod export;

/// Which signposts a session keeps. An empty filter keeps everything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filters {
    pub subsystem: Option<String>,
    pub category: Option<String>,
    pub name: Option<String>,
    pub pid: Option<u32>,
}

/// A string as a predicate literal: quoted, with `\` and `"` escaped.
fn literal(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

impl Filters {
    /// The device `log` predicate for these filters: the clauses joined by `AND`, or
    /// `TRUEPREDICATE` for none.
    pub fn predicate(&self) -> String {
        let mut clauses = Vec::new();
        if let Some(s) = &self.subsystem {
            clauses.push(format!("subsystem == {}", literal(s)));
        }
        if let Some(c) = &self.category {
            clauses.push(format!("category == {}", literal(c)));
        }
        if let Some(n) = &self.name {
            clauses.push(format!("signpostName == {}", literal(n)));
        }
        if let Some(p) = self.pid {
            clauses.push(format!("processID == {p}"));
        }
        if clauses.is_empty() { "TRUEPREDICATE".to_owned() } else { clauses.join(" AND ") }
    }

    /// The arguments of the in-device `log` that streams the matching signposts.
    pub fn log_args(&self) -> Vec<String> {
        crate::signpost::stream_args(&self.predicate())
    }

    /// Whether `line` passes the filters (the stream's predicate already did on the device).
    pub fn matches(&self, line: &Signpost) -> bool {
        self.subsystem.as_deref().is_none_or(|s| s == line.subsystem)
            && self.category.as_deref().is_none_or(|c| c == line.category)
            && self.name.as_deref().is_none_or(|n| n == line.name)
            && self.pid.is_none_or(|p| p == line.pid)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Begin,
    End,
    Event,
}

/// One signpost line.
#[derive(Clone, Debug, PartialEq)]
pub struct Signpost {
    pub kind: Kind,
    pub id: u64,
    pub pid: u32,
    pub subsystem: String,
    pub category: String,
    pub name: String,
    /// Seconds on the host's uptime clock.
    pub at_s: f64,
    pub message: String,
}

/// One signpost line, or `None` for banners, other JSON and lines missing a field.
pub fn parse_line(line: &str, clock: StreamClock) -> Option<Signpost> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    let kind = match v["signpostType"].as_str()? {
        "begin" | "interval begin" => Kind::Begin,
        "end" | "interval end" => Kind::End,
        "event" => Kind::Event,
        _ => return None,
    };
    // `log` prints the id as a number, or as a hex string on some versions.
    let id = match &v["signpostID"] {
        Value::Number(n) => n.as_u64()?,
        Value::String(s) => u64::from_str_radix(s.strip_prefix("0x").unwrap_or(s), 16).ok()?,
        _ => return None,
    };
    Some(Signpost {
        kind,
        id,
        pid: u32::try_from(v["processID"].as_u64()?).ok()?,
        subsystem: v["subsystem"].as_str().unwrap_or_default().to_owned(),
        category: v["category"].as_str().unwrap_or_default().to_owned(),
        name: v["signpostName"].as_str()?.to_owned(),
        at_s: clock.seconds(v["machTimestamp"].as_u64()?),
        message: v["eventMessage"].as_str().unwrap_or_default().to_owned(),
    })
}

/// A paired begin and end.
#[derive(Clone, Debug, PartialEq)]
pub struct Interval {
    pub pid: u32,
    pub subsystem: String,
    pub category: String,
    pub name: String,
    pub id: u64,
    pub begin_s: f64,
    pub end_s: f64,
    pub message: String,
}

impl Interval {
    pub fn duration_ms(&self) -> f64 {
        (self.end_s - self.begin_s) * 1e3
    }
}

/// What a collection found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Collected {
    /// Closed intervals, by end time.
    pub intervals: Vec<Interval>,
    /// Point events.
    pub events: Vec<Signpost>,
    /// Ends that had no begin (the begin was before collection started, or dropped).
    pub unpaired_ends: Vec<Signpost>,
    /// Begins with no end yet, by begin time.
    pub open: Vec<Signpost>,
}

type Key = (u32, String, String, String, u64);

/// Pairs lines as they arrive; [`Pairer::finish`] reports what is still open.
#[derive(Default)]
pub struct Pairer {
    open: HashMap<Key, Vec<Signpost>>,
    out: Collected,
    /// Lines taken, for `status`.
    pub seen: u64,
}

impl Pairer {
    pub fn push(&mut self, sp: Signpost) {
        self.seen += 1;
        let key = (sp.pid, sp.subsystem.clone(), sp.category.clone(), sp.name.clone(), sp.id);
        match sp.kind {
            Kind::Event => self.out.events.push(sp),
            Kind::Begin => self.open.entry(key).or_default().push(sp),
            Kind::End => match self.open.get_mut(&key).and_then(Vec::pop) {
                Some(b) => {
                    if self.open.get(&key).is_some_and(Vec::is_empty) {
                        self.open.remove(&key);
                    }
                    self.out.intervals.push(Interval {
                        pid: b.pid,
                        subsystem: b.subsystem,
                        category: b.category,
                        name: b.name,
                        id: b.id,
                        begin_s: b.at_s,
                        end_s: sp.at_s,
                        message: b.message,
                    });
                }
                None => self.out.unpaired_ends.push(sp),
            },
        }
    }

    /// Intervals closed so far, without ending the collection.
    pub fn closed(&self) -> &[Interval] {
        &self.out.intervals
    }

    /// Ends the collection: still-open begins are reported in `open`.
    pub fn finish(mut self) -> Collected {
        let mut open: Vec<Signpost> = self.open.into_values().flatten().collect();
        open.sort_by(|a, b| a.at_s.total_cmp(&b.at_s));
        self.out.open = open;
        self.out.intervals.sort_by(|a, b| a.end_s.total_cmp(&b.end_s));
        self.out
    }
}

/// Collects the lines of `text` that pass `filters`.
pub fn collect(text: &str, filters: &Filters, clock: StreamClock) -> Collected {
    let mut p = Pairer::default();
    text.lines().filter_map(|l| parse_line(l, clock)).filter(|s| filters.matches(s)).for_each(|s| p.push(s));
    p.finish()
}

/// The perf metric an interval kind's durations are stored under, in ms:
/// `signpost.<subsystem>.<category>.<name>.ms` with other characters `_`, and a name past the
/// store's limit cut and ended with a hash of the whole.
pub fn metric(subsystem: &str, category: &str, name: &str) -> String {
    let slug = |s: &str| -> String {
        let t: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c.to_ascii_lowercase() } else { '_' }).collect();
        if t.is_empty() { "_".to_owned() } else { t }
    };
    let full = format!("signpost.{}.{}.{}.ms", slug(subsystem), slug(category), slug(name));
    if full.len() <= MAX_METRIC {
        return full;
    }
    let hash = [subsystem, category, name]
        .iter()
        .flat_map(|s| s.bytes().chain([0]))
        .fold(0x811c_9dc5_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    let keep = MAX_METRIC - ".ms".len() - 1 - 8;
    format!("{}_{hash:08x}.ms", &full[..keep])
}

/// One perf point: an interval's duration at its end, `at_ms` on the host's uptime clock.
#[derive(Clone, Debug, PartialEq)]
pub struct Point {
    pub metric: String,
    pub at_ms: f64,
    pub value_ms: f64,
}

/// `intervals` as perf points, in order.
pub fn points(intervals: &[Interval]) -> Vec<Point> {
    intervals
        .iter()
        .map(|i| Point { metric: metric(&i.subsystem, &i.category, &i.name), at_ms: i.end_s * 1e3, value_ms: i.duration_ms() })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signpost::Timebase;

    const CLOCK: StreamClock = StreamClock { timebase: Timebase { numer: 125, denom: 3 }, slept_ns: 0 };
    const DATA: &str = include_str!("../testdata/signposts/mixed.ndjson");

    /// Mach ticks of `ms` milliseconds at 24 MHz.
    fn ticks(ms: u64) -> u64 {
        ms * 24_000
    }

    fn sp(kind: &str, id: u64, name: &str, ms: u64) -> String {
        format!(
            r#"{{"subsystem":"app","category":"net","signpostName":"{name}","signpostType":"{kind}","signpostID":{id},"processID":7,"machTimestamp":{},"eventMessage":"m"}}"#,
            ticks(ms)
        )
    }

    fn run(lines: &[String]) -> Collected {
        collect(&lines.join("\n"), &Filters::default(), CLOCK)
    }

    #[test]
    fn pairs_a_begin_and_end_with_the_right_duration() {
        let c = run(&[sp("begin", 1, "load", 100), sp("end", 1, "load", 500)]);
        assert_eq!(c.intervals.len(), 1);
        assert!((c.intervals[0].duration_ms() - 400.0).abs() < 1e-6);
        assert!(c.open.is_empty() && c.unpaired_ends.is_empty());
    }

    #[test]
    fn nested_begins_with_one_id_close_innermost_first() {
        let c = run(&[sp("begin", 1, "a", 0), sp("begin", 1, "a", 10), sp("end", 1, "a", 20), sp("end", 1, "a", 50)]);
        let d: Vec<f64> = c.intervals.iter().map(|i| i.duration_ms().round()).collect();
        assert_eq!(d, [10.0, 50.0]);
    }

    #[test]
    fn an_id_reused_after_its_end_makes_two_intervals() {
        let c = run(&[sp("begin", 1, "a", 0), sp("end", 1, "a", 10), sp("begin", 1, "a", 20), sp("end", 1, "a", 50)]);
        assert_eq!(c.intervals.len(), 2);
        assert!(c.open.is_empty() && c.unpaired_ends.is_empty());
    }

    #[test]
    fn interleaved_ids_and_names_pair_apart() {
        let c = run(&[
            sp("begin", 1, "a", 0),
            sp("begin", 2, "a", 5),
            sp("end", 1, "a", 30),
            sp("begin", 1, "b", 31),
            sp("end", 2, "a", 40),
            sp("end", 1, "b", 45),
        ]);
        let mut d: Vec<(u64, String, i64)> = c.intervals.iter().map(|i| (i.id, i.name.clone(), i.duration_ms().round() as i64)).collect();
        d.sort();
        assert_eq!(d, [(1, "a".into(), 30), (1, "b".into(), 14), (2, "a".into(), 35)]);
    }

    #[test]
    fn unpaired_ends_and_open_begins_are_reported() {
        let c = run(&[
            sp("end", 9, "x", 1),
            sp("begin", 2, "y", 2),
            sp("begin", 3, "z", 1),
            sp("event", 4, "e", 3),
            sp("end", 2, "y", 5),
            sp("end", 2, "y", 6),
        ]);
        assert_eq!(c.intervals.len(), 1);
        assert_eq!(c.unpaired_ends.iter().map(|s| s.id).collect::<Vec<_>>(), [9, 2]);
        assert_eq!(c.open.iter().map(|s| s.id).collect::<Vec<_>>(), [3]);
        assert_eq!(c.events.len(), 1);
    }

    #[test]
    fn another_process_with_the_same_id_does_not_pair() {
        let other = sp("end", 1, "a", 9).replace("\"processID\":7", "\"processID\":8");
        let c = run(&[sp("begin", 1, "a", 0), other]);
        assert!(c.intervals.is_empty());
        assert_eq!((c.open.len(), c.unpaired_ends.len()), (1, 1));
    }

    #[test]
    fn hex_string_ids_and_foreign_lines_parse() {
        let hex = r#"{"subsystem":"s","category":"c","signpostName":"n","signpostType":"begin","signpostID":"0x1f","processID":1,"machTimestamp":24000}"#;
        assert_eq!(parse_line(hex, CLOCK).map(|s| s.id), Some(31));
        assert!(parse_line("Filtering the log data", CLOCK).is_none());
        assert!(
            parse_line(r#"{"signpostType":"weird","signpostID":1,"processID":1,"signpostName":"n","machTimestamp":1}"#, CLOCK).is_none()
        );
        assert!(parse_line(r#"{"eventMessage":"x"}"#, CLOCK).is_none());
    }

    #[test]
    fn the_predicate_follows_the_filters() {
        assert_eq!(Filters::default().predicate(), "TRUEPREDICATE");
        let f = Filters { subsystem: Some("com.acme".into()), name: Some("say \"hi\"".into()), pid: Some(3), ..Filters::default() };
        assert_eq!(f.predicate(), r#"subsystem == "com.acme" AND signpostName == "say \"hi\"" AND processID == 3"#);
        let args = f.log_args();
        assert_eq!(&args[..5], ["stream", "--signpost", "--style", "ndjson", "--predicate"]);
        assert_eq!(args[5], f.predicate());
        let b = Filters { name: Some(r"a\\b".into()), ..Filters::default() };
        assert_eq!(b.predicate(), r#"signpostName == "a\\\\b""#);
    }

    #[test]
    fn filters_narrow_a_recorded_stream() {
        let all = collect(DATA, &Filters::default(), CLOCK);
        assert_eq!(all.intervals.len(), 5);
        assert_eq!((all.unpaired_ends.len(), all.open.len(), all.events.len()), (1, 1, 1));
        assert_eq!(
            all.intervals.iter().filter(|i| i.name == "retry").map(|i| i.duration_ms().round() as i64).collect::<Vec<_>>(),
            [20, 80]
        );
        let net = collect(DATA, &Filters { category: Some("network".into()), ..Filters::default() }, CLOCK);
        assert_eq!(net.intervals.len(), 1);
        assert!((net.intervals[0].duration_ms() - 412.0).abs() < 1e-6);
        let sys = collect(DATA, &Filters { subsystem: Some("com.apple.UIKit".into()), ..Filters::default() }, CLOCK);
        assert_eq!(sys.intervals.len(), 1);
        assert!(collect(DATA, &Filters { pid: Some(99), ..Filters::default() }, CLOCK).intervals.is_empty());
    }

    #[test]
    fn intervals_become_perf_points_under_store_legal_names() {
        let p = points(&collect(DATA, &Filters { category: Some("network".into()), ..Filters::default() }, CLOCK).intervals);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].metric, "signpost.com_acme_app.network.fetch_profile.ms");
        assert!((p[0].value_ms - 412.0).abs() < 1e-6);
        assert!(crate::perf::valid_metric(&p[0].metric));
        let long = metric(&"s".repeat(40), &"c".repeat(40), &"n".repeat(40));
        assert!(long.len() <= MAX_METRIC && long.ends_with(".ms") && crate::perf::valid_metric(&long));
        assert_ne!(long, metric(&"s".repeat(40), &"c".repeat(40), &"m".repeat(40)));
        assert!(crate::perf::valid_metric(&metric("com.my-co.app", "Net Work", "Fetch-1")));
        assert_eq!(metric("", "", ""), "signpost._._._.ms");
    }
}
