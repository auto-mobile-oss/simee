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

use std::collections::{BTreeMap, HashMap};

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
    /// The device `log` predicate for these filters: the clauses joined by `AND`, or `None` for
    /// none. Never the literal `TRUEPREDICATE`: an iOS 27.2 simulator's `log stream` returns nothing
    /// for it (#4543), so an unfiltered stream passes no `--predicate`.
    pub fn predicate(&self) -> Option<String> {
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
        (!clauses.is_empty()).then(|| clauses.join(" AND "))
    }

    /// The arguments of the in-device `log` that streams the matching signposts.
    pub fn log_args(&self) -> Vec<String> {
        crate::signpost::stream_args(self.predicate().as_deref())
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
    /// An emitted interval's begin (seconds, uptime clock): an event whose format marks its first
    /// argument `signpost.description:begin_time` (UIKit's `UpdateSequence`) ended at `at_s` and
    /// began here. [`Pairer`] takes it as a closed interval.
    pub begin_s: Option<f64>,
}

/// The longest an emitted interval ([`Signpost::begin_s`]) is believed to last; a longer one is a
/// misread number, and the line stays an event.
pub const MAX_EMITTED_S: f64 = 60.0;

/// The begin of an event whose format says its first argument is the begin time (mach ticks of the
/// continuous clock, as `machTimestamp`), when it is a plausible begin for an end at `end_s`.
fn emitted_begin(v: &Value, end_s: f64, clock: StreamClock) -> Option<f64> {
    if !v["formatString"].as_str()?.trim_start().starts_with("%{public, signpost.description:begin_time}") {
        return None;
    }
    let ticks: u64 = v["eventMessage"].as_str()?.split_whitespace().next()?.parse().ok()?;
    let begin = clock.seconds(ticks);
    (begin <= end_s && end_s - begin < MAX_EMITTED_S).then_some(begin)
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
    let at_s = clock.seconds(v["machTimestamp"].as_u64()?);
    Some(Signpost {
        kind,
        id,
        pid: u32::try_from(v["processID"].as_u64()?).ok()?,
        subsystem: v["subsystem"].as_str().unwrap_or_default().to_owned(),
        category: v["category"].as_str().unwrap_or_default().to_owned(),
        name: v["signpostName"].as_str()?.to_owned(),
        at_s,
        message: v["eventMessage"].as_str().unwrap_or_default().to_owned(),
        begin_s: if kind == Kind::Event { emitted_begin(&v, at_s, clock) } else { None },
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

/// What a bounded [`Pairer`] let go of once a list reached its cap (counts, not the lines).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Dropped {
    /// Closed intervals past the cap (their perf points were still made, as they closed).
    pub intervals: u64,
    pub events: u64,
    pub unpaired_ends: u64,
    /// Open begins let go at the cap, the oldest first, to hold the newer one: their ends will
    /// come unpaired.
    pub open: u64,
}

impl Dropped {
    pub fn total(&self) -> u64 {
        self.intervals + self.events + self.unpaired_ends + self.open
    }
}

/// Pairs lines as they arrive; [`Pairer::finish`] reports what is still open. A
/// [`Pairer::bounded`] one keeps at most `cap` of each list (intervals, events, unpaired ends and
/// open begins) and counts the rest in `dropped`, so a collection left on holds bounded memory.
/// At the cap of open begins the oldest is let go, so begins that never end (a crashed app, a
/// long-lived system span) don't stop the pairing of newer ones.
pub struct Pairer {
    /// Open begins by key, each with its arrival number.
    open: HashMap<Key, Vec<(u64, Signpost)>>,
    /// The open begins by arrival: the oldest is the first let go.
    order: BTreeMap<u64, Key>,
    next: u64,
    out: Collected,
    cap: usize,
    /// Lines taken, for `status`.
    pub seen: u64,
    /// Intervals closed, kept or not.
    pub closed_n: u64,
    pub dropped: Dropped,
}

impl Default for Pairer {
    fn default() -> Self {
        Self::bounded(usize::MAX)
    }
}

impl Pairer {
    /// A pairer that keeps at most `cap` of each list.
    pub fn bounded(cap: usize) -> Self {
        Pairer {
            open: HashMap::new(),
            order: BTreeMap::new(),
            next: 0,
            out: Collected::default(),
            cap,
            seen: 0,
            closed_n: 0,
            dropped: Dropped::default(),
        }
    }

    /// Takes one line; a closed interval comes back as a perf [`Point`], kept or not.
    pub fn push(&mut self, sp: Signpost) -> Option<Point> {
        self.seen += 1;
        let key = (sp.pid, sp.subsystem.clone(), sp.category.clone(), sp.name.clone(), sp.id);
        match sp.kind {
            Kind::Event if sp.begin_s.is_some() => {
                let begin_s = sp.begin_s.unwrap_or(sp.at_s);
                let i = Interval {
                    pid: sp.pid,
                    subsystem: sp.subsystem,
                    category: sp.category,
                    name: sp.name,
                    id: sp.id,
                    begin_s,
                    end_s: sp.at_s,
                    message: sp.message,
                };
                Some(self.close(i))
            }
            Kind::Event => {
                if self.out.events.len() < self.cap {
                    self.out.events.push(sp);
                } else {
                    self.dropped.events += 1;
                }
                None
            }
            Kind::Begin => {
                if self.cap == 0 {
                    self.dropped.open += 1;
                    return None;
                }
                while self.order.len() >= self.cap {
                    self.evict_oldest();
                }
                let n = self.next;
                self.next += 1;
                self.order.insert(n, key.clone());
                self.open.entry(key).or_default().push((n, sp));
                None
            }
            Kind::End => match self.open.get_mut(&key).and_then(Vec::pop) {
                Some((n, b)) => {
                    self.order.remove(&n);
                    if self.open.get(&key).is_some_and(Vec::is_empty) {
                        self.open.remove(&key);
                    }
                    let i = Interval {
                        pid: b.pid,
                        subsystem: b.subsystem,
                        category: b.category,
                        name: b.name,
                        id: b.id,
                        begin_s: b.at_s,
                        end_s: sp.at_s,
                        message: b.message,
                    };
                    Some(self.close(i))
                }
                None => {
                    if self.out.unpaired_ends.len() < self.cap {
                        self.out.unpaired_ends.push(sp);
                    } else {
                        self.dropped.unpaired_ends += 1;
                    }
                    None
                }
            },
        }
    }

    /// Lets the oldest open begin go, counted in `dropped.open`.
    fn evict_oldest(&mut self) {
        let Some((n, key)) = self.order.pop_first() else { return };
        if let Some(stack) = self.open.get_mut(&key) {
            stack.retain(|(m, _)| *m != n);
            if stack.is_empty() {
                self.open.remove(&key);
            }
        }
        self.dropped.open += 1;
    }

    /// Counts a closed interval and keeps it under the cap: its perf point either way.
    fn close(&mut self, i: Interval) -> Point {
        self.closed_n += 1;
        let point = Point { metric: metric(&i.subsystem, &i.category, &i.name), at_ms: i.end_s * 1e3, value_ms: i.duration_ms() };
        if self.out.intervals.len() < self.cap {
            self.out.intervals.push(i);
        } else {
            self.dropped.intervals += 1;
        }
        point
    }

    /// Intervals closed so far, without ending the collection.
    pub fn closed(&self) -> &[Interval] {
        &self.out.intervals
    }

    /// Begins open now.
    pub fn open_count(&self) -> usize {
        self.order.len()
    }

    /// Unpaired ends and events kept so far.
    pub fn unpaired_count(&self) -> usize {
        self.out.unpaired_ends.len()
    }

    pub fn event_count(&self) -> usize {
        self.out.events.len()
    }

    /// Ends the collection: still-open begins are reported in `open`.
    pub fn finish(mut self) -> Collected {
        let mut open: Vec<Signpost> = self.open.into_values().flatten().map(|(_, s)| s).collect();
        open.sort_by(|a, b| a.at_s.total_cmp(&b.at_s));
        self.out.open = open;
        self.out.intervals.sort_by(|a, b| a.end_s.total_cmp(&b.end_s));
        self.out
    }
}

/// Collects the lines of `text` that pass `filters`.
pub fn collect(text: &str, filters: &Filters, clock: StreamClock) -> Collected {
    let mut p = Pairer::default();
    text.lines().filter_map(|l| parse_line(l, clock)).filter(|s| filters.matches(s)).for_each(|s| {
        p.push(s);
    });
    p.finish()
}

/// The perf metric an interval kind's durations are stored under, in ms. The store's names are
/// lowercase letters, digits, `_` and `.`, so a part of only lowercase letters, digits and `_` is
/// kept as it is: `signpost.<subsystem>.<category>.<name>.ms`. Any other part (`com.acme`,
/// `Load`, empty) is slugged (lowercased, other characters `_`) and the name gets a hash of the
/// exact parts before `.ms`: `signpost.com_acme.net.load.<8 hex>.ms`, so `com.acme` and
/// `com_acme`, or `Load` and `load`, are two series. A name past the store's limit is cut and
/// ended with that hash. Distinct kinds share a metric only on a 32-bit hash collision.
pub fn metric(subsystem: &str, category: &str, name: &str) -> String {
    let exact = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    let slug = |s: &str| -> String {
        let t: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c.to_ascii_lowercase() } else { '_' }).collect();
        if t.is_empty() { "_".to_owned() } else { t }
    };
    let hash = [subsystem, category, name]
        .iter()
        .flat_map(|s| s.bytes().chain([0]))
        .fold(0x811c_9dc5_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    let parts = format!("signpost.{}.{}.{}", slug(subsystem), slug(category), slug(name));
    let full = if [subsystem, category, name].into_iter().all(exact) { format!("{parts}.ms") } else { format!("{parts}.{hash:08x}.ms") };
    if full.len() <= MAX_METRIC {
        return full;
    }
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
    fn a_bounded_pairer_keeps_its_cap_and_counts_the_rest() {
        let mut p = Pairer::bounded(2);
        let lines = [
            sp("begin", 1, "a", 0),
            sp("begin", 2, "a", 1),
            // Past the cap of open begins: the oldest (1) is let go, so its end comes unpaired.
            sp("begin", 3, "a", 2),
            sp("end", 1, "a", 10),
            sp("end", 2, "a", 20),
            sp("end", 3, "a", 30),
            sp("begin", 4, "a", 40),
            sp("end", 4, "a", 50),
            sp("end", 8, "a", 60),
            sp("end", 9, "a", 70),
            sp("event", 5, "e", 1),
            sp("event", 6, "e", 2),
            sp("event", 7, "e", 3),
        ];
        let points: Vec<Point> = lines.iter().filter_map(|l| parse_line(l, CLOCK)).filter_map(|s| p.push(s)).collect();
        // Every closed interval made a point, the one past the cap too.
        assert_eq!(points.iter().map(|p| p.value_ms.round() as i64).collect::<Vec<_>>(), [19, 28, 10]);
        assert_eq!(p.closed_n, 3);
        assert_eq!(p.dropped, Dropped { intervals: 1, events: 1, unpaired_ends: 1, open: 1 });
        assert_eq!(p.dropped.total(), 4);
        assert_eq!((p.open_count(), p.unpaired_count(), p.event_count()), (0, 2, 2));
        let c = p.finish();
        assert_eq!((c.intervals.len(), c.unpaired_ends.len(), c.events.len(), c.open.len()), (2, 2, 2, 0));
    }

    #[test]
    fn begins_that_never_end_dont_stop_the_pairing_of_new_ones() {
        let mut p = Pairer::bounded(3);
        // A crashed app's begins: never ended.
        for id in 0..10 {
            p.push(parse_line(&sp("begin", 100 + id, "stuck", id), CLOCK).expect("begin"));
        }
        assert_eq!((p.open_count(), p.dropped.open), (3, 7));
        // Newer begins still pair, each letting the oldest stuck one go.
        for id in 0..5 {
            p.push(parse_line(&sp("begin", id, "fresh", 100 + id), CLOCK).expect("begin"));
            let end = p.push(parse_line(&sp("end", id, "fresh", 110 + id), CLOCK).expect("end"));
            assert_eq!(end.map(|e| e.value_ms.round() as i64), Some(10), "{id}");
        }
        assert_eq!((p.closed_n, p.open_count(), p.dropped.open, p.unpaired_count()), (5, 2, 8, 0));
        // Nested begins under one key: the oldest goes, the newest still closes first.
        let mut q = Pairer::bounded(2);
        for ms in [0, 10, 20] {
            q.push(parse_line(&sp("begin", 1, "n", ms), CLOCK).expect("begin"));
        }
        let d: Vec<i64> = (0..3)
            .filter_map(|_| q.push(parse_line(&sp("end", 1, "n", 50), CLOCK).expect("end")))
            .map(|e| e.value_ms.round() as i64)
            .collect();
        assert_eq!((d, q.dropped.open, q.unpaired_count()), (vec![30, 40], 1, 1));
        // A pairer of cap 0 holds nothing.
        let mut z = Pairer::bounded(0);
        z.push(parse_line(&sp("begin", 1, "n", 0), CLOCK).expect("begin"));
        assert_eq!((z.open_count(), z.dropped.open), (0, 1));
    }

    /// UIKit's `UpdateSequence` as iOS 27.2's `log stream --signpost --style ndjson` printed it
    /// (fields cut to the ones read; recorded from Settings while scrolling).
    const UPDATE_SEQUENCE: &str = r#"{"subsystem":"com.apple.UIKit","category":"UpdateCycle","signpostName":"UpdateSequence","signpostType":"event","signpostID":17216892719917625070,"processID":62843,"machTimestamp":3944063689212,"formatString":"%{public, signpost.description:begin_time}llu instructionCountDelta=%{public}llu","eventMessage":"3944063655725 instructionCountDelta=5359782"}"#;

    #[test]
    fn an_event_that_carries_its_begin_time_is_an_interval() {
        let c = collect(UPDATE_SEQUENCE, &Filters::default(), CLOCK);
        assert_eq!((c.intervals.len(), c.events.len()), (1, 0));
        // 33,487 ticks at 24 MHz.
        assert!((c.intervals[0].duration_ms() - 1.395_291).abs() < 1e-3, "{}", c.intervals[0].duration_ms());
        assert_eq!(c.intervals[0].name, "UpdateSequence");
        // A begin after the end, or a minute before it, is no begin: the line stays an event.
        let late = UPDATE_SEQUENCE.replace("\"3944063655725 ", "\"3944063699999 ");
        let early = UPDATE_SEQUENCE.replace("\"3944063655725 ", "\"1 ");
        let plain = UPDATE_SEQUENCE.replace("%{public, signpost.description:begin_time}llu", "%{public}llu");
        for line in [late, early, plain] {
            let c = collect(&line, &Filters::default(), CLOCK);
            assert_eq!((c.intervals.len(), c.events.len()), (0, 1), "{line}");
        }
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
        assert_eq!(Filters::default().predicate(), None);
        let f = Filters { subsystem: Some("com.acme".into()), name: Some("say \"hi\"".into()), pid: Some(3), ..Filters::default() };
        assert_eq!(f.predicate(), Some(r#"subsystem == "com.acme" AND signpostName == "say \"hi\"" AND processID == 3"#.to_owned()));
        let args = f.log_args();
        assert_eq!(&args[..5], ["stream", "--signpost", "--style", "ndjson", "--predicate"]);
        assert_eq!(Some(&args[5]), f.predicate().as_ref());
        assert_eq!(args.len(), 6);
        let b = Filters { name: Some(r"a\\b".into()), ..Filters::default() };
        assert_eq!(b.predicate().as_deref(), Some(r#"signpostName == "a\\\\b""#));
    }

    #[test]
    fn an_unfiltered_stream_passes_no_predicate() {
        // iOS 27.2's `log stream` returns nothing for the literal `TRUEPREDICATE` (#4543).
        assert_eq!(Filters::default().log_args(), ["stream", "--signpost", "--style", "ndjson"]);
        let f = Filters { pid: Some(3), ..Filters::default() };
        assert_eq!(f.log_args()[4..], ["--predicate", "processID == 3"]);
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
        assert!(p[0].metric.starts_with("signpost.com_acme_app.network.fetch_profile.") && p[0].metric.ends_with(".ms"), "{}", p[0].metric);
        assert!((p[0].value_ms - 412.0).abs() < 1e-6);
        assert!(crate::perf::valid_metric(&p[0].metric));
        let long = metric(&"s".repeat(40), &"c".repeat(40), &"n".repeat(40));
        assert!(long.len() <= MAX_METRIC && long.ends_with(".ms") && crate::perf::valid_metric(&long));
        assert_ne!(long, metric(&"s".repeat(40), &"c".repeat(40), &"m".repeat(40)));
        assert!(crate::perf::valid_metric(&metric("com.my-co.app", "Net Work", "Fetch-1")));
        assert!(metric("", "", "").starts_with("signpost._._._.") && crate::perf::valid_metric(&metric("", "", "")));
    }

    #[test]
    fn metric_names_dont_collide_when_parts_are_slugged() {
        // Parts already store-legal stay as they are.
        assert_eq!(metric("app", "net", "load_2"), "signpost.app.net.load_2.ms");
        let pairs = [
            (("com.acme", "c", "n"), ("com_acme", "c", "n")),
            (("s", "c", "Load"), ("s", "c", "load")),
            (("a-b", "c", "n"), ("a.b", "c", "n")),
            (("", "c", "n"), ("_", "c", "n")),
            (("a", "b.c", "d"), ("a.b", "c", "d")),
        ];
        for ((a, b, c), (x, y, z)) in pairs {
            let (m, n) = (metric(a, b, c), metric(x, y, z));
            assert_ne!(m, n, "{a}/{b}/{c} and {x}/{y}/{z}");
            assert!(crate::perf::valid_metric(&m) && crate::perf::valid_metric(&n), "{m} {n}");
        }
        let uikit = metric("com.apple.UIKit", "UpdateCycle", "UpdateSequence");
        assert!(uikit.starts_with("signpost.com_apple_uikit.updatecycle.updatesequence.") && uikit.len() <= MAX_METRIC, "{uikit}");
        assert_eq!(uikit, metric("com.apple.UIKit", "UpdateCycle", "UpdateSequence"), "stable");
    }
}
