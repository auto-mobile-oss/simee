//! Questions asked of a stored trace (#4120): the slowest functions, what ran during a hang, a
//! call tree, one window of time, and how two traces differ, plus an Android trace's late frames
//! and garbage collection. A trace becomes a [`Profile`] (weighted call stacks and the intervals
//! that may be hangs) from a Perfetto trace (CPU profile samples, else its slices) or from an
//! Instruments export (`time-profile`, `potential-hangs`, `swiftui-updates`); every query reads
//! the profile alone, and every answer is bounded ([`MAX_LIMIT`], [`MAX_DEPTH`], [`MAX_CHILDREN`]).
//! Times in an answer are milliseconds from the trace's start.

use std::collections::HashMap;
use std::sync::Arc;

use serde::Serialize;

use crate::choreographer;
use crate::perfetto::{Phase, Trace};
use crate::xctrace_profile as xp;

/// Most rows an answer lists.
pub const MAX_LIMIT: usize = 100;
/// Rows an answer lists when the caller names no limit.
pub const DEFAULT_LIMIT: usize = 20;
/// Deepest call tree an answer returns.
pub const MAX_DEPTH: usize = 24;
/// Most children a call tree node lists.
pub const MAX_CHILDREN: usize = 20;
/// Most samples or slices read from one trace; the rest are counted in `truncated`.
pub const MAX_EVENTS: usize = 2_000_000;
/// A main-thread slice at least this long is a hang candidate when the caller names no threshold.
pub const DEFAULT_HANG_MS: u64 = 100;

const NS_PER_MS: f64 = 1e6;

fn ms(ns: u64) -> f64 {
    (ns as f64 / NS_PER_MS * 1000.0).round() / 1000.0
}

fn pct(part: u64, whole: u64) -> f64 {
    if whole == 0 { 0.0 } else { (part as f64 / whole as f64 * 10_000.0).round() / 100.0 }
}

/// What a sample's weight counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Unit {
    /// One CPU profile sample each (the sampling interval isn't in the trace).
    Samples,
    /// Nanoseconds of the stack's own time.
    Nanos,
}

/// A weighted call stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sample {
    /// Nanoseconds from the trace's start.
    pub ts: u64,
    pub weight: u64,
    pub tid: u32,
    /// Function names, root first.
    pub stack: Arc<[Arc<str>]>,
}

/// A stretch the main thread may have hung in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interval {
    pub start: u64,
    pub end: u64,
    pub label: String,
    /// The stack the trace itself gives for it (a slice's heaviest chain); empty when it gives none.
    pub stack: Vec<Arc<str>>,
}

/// A trace as the queries read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    /// The format it was read from: `perfetto` or `xctrace`.
    pub source: &'static str,
    /// What the weights count and where they came from, for a reader: `cpu samples`, `slices`...
    pub basis: &'static str,
    pub unit: Unit,
    /// In time order.
    pub samples: Vec<Sample>,
    pub intervals: Vec<Interval>,
    /// Nanoseconds from the start to the last thing in the trace.
    pub span_ns: u64,
    /// Events left out for [`MAX_EVENTS`].
    pub truncated: u64,
}

/// A time window, in nanoseconds from the trace's start; `None` bounds are open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Window {
    pub from: Option<u64>,
    pub to: Option<u64>,
}

impl Window {
    /// A window from milliseconds; a negative bound is an error, and so is `from` after `to`.
    pub fn from_ms(from: Option<f64>, to: Option<f64>) -> Result<Window, String> {
        let ns = |name: &str, v: Option<f64>| match v {
            None => Ok(None),
            Some(v) if v.is_finite() && v >= 0.0 => Ok(Some((v * NS_PER_MS) as u64)),
            Some(_) => Err(format!("`{name}` is a number of milliseconds from the trace's start, 0 or more")),
        };
        let w = Window { from: ns("from_ms", from)?, to: ns("to_ms", to)? };
        match (w.from, w.to) {
            (Some(f), Some(t)) if f >= t => Err("`from_ms` is before `to_ms`".into()),
            _ => Ok(w),
        }
    }

    fn holds(&self, t: u64) -> bool {
        self.from.is_none_or(|f| t >= f) && self.to.is_none_or(|e| t < e)
    }

    fn overlaps(&self, start: u64, end: u64) -> bool {
        self.from.is_none_or(|f| end > f) && self.to.is_none_or(|e| start < e)
    }
}

/// `limit` as a row count: the default when absent, at most [`MAX_LIMIT`], at least 1.
pub fn clamp_limit(limit: Option<u64>) -> usize {
    limit.map_or(DEFAULT_LIMIT, |l| (l as usize).clamp(1, MAX_LIMIT))
}

// ---- Perfetto ----------------------------------------------------------------------------

/// One slice of a Perfetto trace, from ftrace `print` events or track events.
struct Slice {
    /// The thread, when the trace says which.
    tid: Option<u32>,
    main: bool,
    parent: Option<u32>,
    start: u64,
    /// `u64::MAX` while open: a slice the trace cut short stays that way and is left out.
    end: u64,
    name: Arc<str>,
    /// What its closed children took.
    child_ns: u64,
}

impl Slice {
    fn closed(&self) -> bool {
        self.end != u64::MAX
    }

    fn duration(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }
}

/// The slices of `trace`, in the order they began, at most [`MAX_EVENTS`]; and how many events
/// were left out.
fn slices(trace: &Trace) -> (Vec<Slice>, u64) {
    let mut out: Vec<Slice> = Vec::new();
    let mut dropped = 0u64;
    // Per thread (a `print`) or track (a track event), the slices open now.
    let mut open: HashMap<(bool, u64), Vec<u32>> = HashMap::new();
    let close = |out: &mut Vec<Slice>, stack: &mut Vec<u32>, ts: u64| {
        if let Some(i) = stack.pop() {
            let dur = ts.saturating_sub(out[i as usize].start);
            out[i as usize].end = ts;
            if let Some(p) = out[i as usize].parent {
                out[p as usize].child_ns += dur;
            }
        }
    };
    for p in &trace.prints {
        let mut parts = p.text.splitn(3, '|');
        let stack = open.entry((false, u64::from(p.tid))).or_default();
        match parts.next() {
            Some("B") => {
                if out.len() >= MAX_EVENTS {
                    dropped += 1;
                    continue;
                }
                let pid = parts.next().and_then(|s| s.parse::<u32>().ok());
                let name: Arc<str> = Arc::from(parts.next().unwrap_or(""));
                stack.push(out.len() as u32);
                out.push(Slice {
                    tid: Some(p.tid),
                    main: pid == Some(p.tid),
                    parent: stack.len().checked_sub(2).map(|i| stack[i]),
                    start: p.ts,
                    end: u64::MAX,
                    name,
                    child_ns: 0,
                });
            }
            Some("E") => close(&mut out, stack, p.ts),
            _ => {}
        }
    }
    for e in &trace.track_events {
        let stack = open.entry((true, e.track)).or_default();
        match e.phase {
            Phase::Begin => {
                if out.len() >= MAX_EVENTS {
                    dropped += 1;
                    continue;
                }
                stack.push(out.len() as u32);
                out.push(Slice {
                    tid: e.tid,
                    // A track the trace says is a process's, not a thread's, isn't what the main thread
                    // ran: a `signposts` record's lanes hold intervals open for minutes (#4858).
                    main: e.tid == e.pid,
                    parent: stack.len().checked_sub(2).map(|i| stack[i]),
                    start: e.ts,
                    end: u64::MAX,
                    name: e.name.clone(),
                    child_ns: 0,
                });
            }
            Phase::End => close(&mut out, stack, e.ts),
            Phase::Instant => {}
        }
    }
    // An unmatched End on a dropped Begin can pair with the wrong slice; the count says so.
    (out, dropped)
}

fn path(slices: &[Slice], mut at: Option<u32>) -> Vec<Arc<str>> {
    let mut names = Vec::new();
    while let Some(i) = at {
        names.push(slices[i as usize].name.clone());
        at = slices[i as usize].parent;
    }
    names.reverse();
    names
}

impl Profile {
    /// A Perfetto trace's profile: its CPU profile samples when it has any, else each slice's own
    /// time under its enclosing slices. Main-thread slices of `hang_ms` or longer are the
    /// intervals a hang query lists.
    pub fn from_perfetto(trace: &Trace, hang_ms: u64) -> Profile {
        let (all, dropped) = slices(trace);
        let first = [
            trace.start,
            trace.perf_samples.first().map(|s| s.ts),
            trace.prints.first().map(|p| p.ts),
            trace.track_events.first().map(|e| e.ts),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(0);
        let rel = |t: u64| t.saturating_sub(first);
        let last = [trace.perf_samples.last().map(|s| s.ts), trace.prints.last().map(|p| p.ts), trace.track_events.last().map(|e| e.ts)]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(first);

        // The heaviest child of each slice, for a hang's stack.
        let mut heaviest: HashMap<u32, u32> = HashMap::new();
        for (i, s) in all.iter().enumerate().filter(|(_, s)| s.closed()) {
            if let Some(p) = s.parent {
                let best = heaviest.entry(p).or_insert(i as u32);
                if all[*best as usize].duration() < s.duration() {
                    *best = i as u32;
                }
            }
        }
        let hang_ns = hang_ms.saturating_mul(1_000_000);
        let mut intervals = Vec::new();
        for (i, s) in all.iter().enumerate() {
            if !(s.closed() && s.main && s.parent.is_none() && s.duration() >= hang_ns) {
                continue;
            }
            let mut chain = vec![i as u32];
            while let Some(&c) = heaviest.get(chain.last().expect("one")) {
                chain.push(c);
            }
            let leaf = chain.last().copied();
            intervals.push(Interval { start: rel(s.start), end: rel(s.end), label: s.name.to_string(), stack: path(&all, leaf) });
        }
        intervals.sort_by_key(|i| i.start);

        let (unit, basis, mut samples) = if trace.perf_samples.is_empty() {
            let mut samples = Vec::new();
            for (i, s) in all.iter().enumerate().filter(|(_, s)| s.closed()) {
                let own = s.duration().saturating_sub(s.child_ns);
                if own > 0 {
                    samples.push(Sample {
                        ts: rel(s.start),
                        weight: own,
                        tid: s.tid.unwrap_or(0),
                        stack: path(&all, Some(i as u32)).into(),
                    });
                }
            }
            (Unit::Nanos, "slices", samples)
        } else {
            let samples = trace
                .perf_samples
                .iter()
                .take(MAX_EVENTS)
                .map(|s| Sample { ts: rel(s.ts), weight: 1, tid: s.tid, stack: s.frames.clone().into() })
                .filter(|s| !s.stack.is_empty())
                .collect();
            (Unit::Samples, "cpu samples", samples)
        };
        samples.sort_by_key(|s| s.ts);
        let dropped = dropped + trace.perf_samples.len().saturating_sub(MAX_EVENTS) as u64;
        Profile { source: "perfetto", basis, unit, samples, intervals, span_ns: rel(last), truncated: dropped }
    }

    /// An Instruments recording's profile from its exported tables: `time-profile` samples (else
    /// `swiftui-updates`' view bodies, each its own one-frame stack) and `potential-hangs`.
    pub fn from_xctrace(samples: Vec<xp::Sample>, updates: Vec<xp::Update>, hangs: Vec<xp::Hang>) -> Profile {
        let truncated = (samples.len().saturating_sub(MAX_EVENTS) + updates.len().saturating_sub(MAX_EVENTS)) as u64;
        let (basis, mut out): (&'static str, Vec<Sample>) = if samples.is_empty() {
            let flat = updates
                .into_iter()
                .take(MAX_EVENTS)
                .map(|u| Sample { ts: u.start, weight: u.duration, tid: 0, stack: Arc::from(vec![u.name]) })
                .collect();
            ("swiftui view bodies", flat)
        } else {
            let all = samples
                .into_iter()
                .take(MAX_EVENTS)
                .map(|s| Sample { ts: s.ts, weight: s.weight, tid: s.tid, stack: s.stack.into() })
                .collect();
            ("time profile", all)
        };
        out.sort_by_key(|s| s.ts);
        let mut intervals: Vec<Interval> = hangs
            .into_iter()
            .map(|h| Interval { start: h.start, end: h.start.saturating_add(h.duration), label: h.kind, stack: Vec::new() })
            .collect();
        intervals.sort_by_key(|i| i.start);
        let span_ns = out.last().map_or(0, |s| s.ts + s.weight).max(intervals.iter().map(|i| i.end).max().unwrap_or(0));
        Profile { source: "xctrace", basis, unit: Unit::Nanos, samples: out, intervals, span_ns, truncated }
    }

    fn in_window<'a>(&'a self, w: Window) -> impl Iterator<Item = &'a Sample> + 'a {
        self.samples.iter().filter(move |s| w.holds(s.ts))
    }
}

// ---- Answers -----------------------------------------------------------------------------

/// One function's share of a window.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Function {
    pub function: String,
    /// Weight in the function's own frame (nothing it called).
    pub self_weight: u64,
    pub self_pct: f64,
    /// Weight of every stack the function is anywhere in.
    pub total_weight: u64,
    pub total_pct: f64,
    /// Own time in milliseconds, when the weights are time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub self_ms: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Top {
    pub unit: Unit,
    pub basis: &'static str,
    /// Every sample's weight in the window.
    pub total_weight: u64,
    pub samples: usize,
    pub functions: Vec<Function>,
    /// Functions past `limit`.
    pub omitted: usize,
}

fn tally(profile: &Profile, w: Window) -> (HashMap<&str, [u64; 2]>, u64, usize) {
    let mut by: HashMap<&str, [u64; 2]> = HashMap::new();
    let (mut total, mut n) = (0u64, 0usize);
    for s in profile.in_window(w) {
        total += s.weight;
        n += 1;
        if let Some(leaf) = s.stack.last() {
            by.entry(leaf).or_default()[0] += s.weight;
        }
        for (i, f) in s.stack.iter().enumerate() {
            // A function in a stack twice (recursion) counts once.
            if !s.stack[..i].contains(f) {
                by.entry(f).or_default()[1] += s.weight;
            }
        }
    }
    (by, total, n)
}

fn function(profile: &Profile, name: &str, own: u64, all: u64, total: u64) -> Function {
    Function {
        function: name.to_owned(),
        self_weight: own,
        self_pct: pct(own, total),
        total_weight: all,
        total_pct: pct(all, total),
        self_ms: (profile.unit == Unit::Nanos).then(|| ms(own)),
    }
}

/// The functions with the most own weight in `w`.
pub fn top(profile: &Profile, w: Window, limit: usize) -> Top {
    let (by, total, samples) = tally(profile, w);
    let mut rows: Vec<(&str, [u64; 2])> = by.into_iter().collect();
    rows.sort_by(|a, b| b.1[0].cmp(&a.1[0]).then(b.1[1].cmp(&a.1[1])).then(a.0.cmp(b.0)));
    let omitted = rows.len().saturating_sub(limit);
    let functions = rows.into_iter().take(limit).map(|(name, [own, all])| function(profile, name, own, all, total)).collect();
    Top { unit: profile.unit, basis: profile.basis, total_weight: total, samples, functions, omitted }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Node {
    pub function: String,
    pub weight: u64,
    pub pct: f64,
    pub self_weight: u64,
    pub children: Vec<Node>,
    /// Children left out of `children` (past the limit, or past the depth).
    #[serde(skip_serializing_if = "is_zero")]
    pub omitted: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Default)]
struct Trie {
    weight: u64,
    own: u64,
    children: HashMap<Arc<str>, Trie>,
}

fn render(name: &str, t: &Trie, total: u64, depth: usize) -> Node {
    let mut kids: Vec<(&Arc<str>, &Trie)> = t.children.iter().collect();
    kids.sort_by(|a, b| b.1.weight.cmp(&a.1.weight).then(a.0.cmp(b.0)));
    let shown = if depth == 0 { 0 } else { kids.len().min(MAX_CHILDREN) };
    Node {
        function: name.to_owned(),
        weight: t.weight,
        pct: pct(t.weight, total),
        self_weight: t.own,
        children: kids.iter().take(shown).map(|(n, k)| render(n, k, total, depth - 1)).collect(),
        omitted: kids.len() - shown,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Tree {
    pub unit: Unit,
    pub basis: &'static str,
    pub total_weight: u64,
    pub roots: Vec<Node>,
    pub omitted: usize,
}

/// The call tree of `w`: stacks merged from the root, each node's weight the stacks through it,
/// to `depth` levels of functions (at most [`MAX_DEPTH`]) and [`MAX_CHILDREN`] children a node, heaviest first.
pub fn tree(profile: &Profile, w: Window, depth: usize) -> Tree {
    let depth = depth.clamp(1, MAX_DEPTH);
    let mut root = Trie::default();
    for s in profile.in_window(w) {
        root.weight += s.weight;
        let mut at = &mut root;
        for f in s.stack.iter() {
            at = at.children.entry(f.clone()).or_default();
            at.weight += s.weight;
        }
        at.own += s.weight;
    }
    let rendered = render("", &root, root.weight, depth);
    Tree { unit: profile.unit, basis: profile.basis, total_weight: root.weight, roots: rendered.children, omitted: rendered.omitted }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Hang {
    pub start_ms: f64,
    pub duration_ms: f64,
    pub label: String,
    /// Root first: the busiest stack of the samples inside the hang, else the trace's own.
    pub stack: Vec<String>,
    /// `samples` or `slices`: where the stack came from.
    pub stack_from: &'static str,
    /// The samples inside the hang, when the trace has any.
    pub samples: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Hangs {
    pub hangs: Vec<Hang>,
    /// Hangs in the window past `limit`.
    pub omitted: usize,
    /// Why there are none to list: the trace marks no stalls.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

/// The longest hangs in `w` with the stack that ran in each.
pub fn hangs(profile: &Profile, w: Window, limit: usize) -> Hangs {
    let mut found: Vec<&Interval> = profile.intervals.iter().filter(|i| w.overlaps(i.start, i.end)).collect();
    found.sort_by(|a, b| (b.end - b.start).cmp(&(a.end - a.start)).then(a.start.cmp(&b.start)));
    let omitted = found.len().saturating_sub(limit);
    let mut out = Vec::new();
    for i in found.into_iter().take(limit) {
        let inside = Window { from: Some(i.start), to: Some(i.end) };
        let mut by: HashMap<&[Arc<str>], u64> = HashMap::new();
        let mut n = 0;
        for s in profile.in_window(inside) {
            *by.entry(&s.stack[..]).or_default() += s.weight;
            n += 1;
        }
        let busiest = by.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)));
        // A slice profile's samples are the slices' own time: its interval has the better stack.
        let (stack, from): (Vec<String>, _) = match busiest {
            Some((stack, _)) if profile.basis != "slices" || i.stack.is_empty() => {
                (stack.iter().map(|f| f.to_string()).collect(), "samples")
            }
            _ => (i.stack.iter().map(|f| f.to_string()).collect(), "slices"),
        };
        out.push(Hang {
            start_ms: ms(i.start),
            duration_ms: ms(i.end - i.start),
            label: i.label.clone(),
            stack,
            stack_from: from,
            samples: n,
        });
    }
    let unavailable = (out.is_empty() && profile.intervals.is_empty()).then(|| match profile.source {
        "xctrace" => "the recording has no `potential-hangs` table (record with Instruments' Hangs or Time Profiler template)".to_owned(),
        _ => "the trace has no main-thread slice that long (record atrace/track events, or lower `hang_ms`)".to_owned(),
    });
    Hangs { hangs: out, omitted, unavailable }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Windowed {
    pub from_ms: f64,
    pub to_ms: f64,
    pub unit: Unit,
    pub basis: &'static str,
    pub samples: usize,
    pub total_weight: u64,
    pub threads: usize,
    pub hangs: usize,
    pub top: Vec<Function>,
}

/// One window of the trace: how much ran in it, on how many threads, its hangs and its busiest functions.
pub fn window(profile: &Profile, w: Window, limit: usize) -> Windowed {
    let t = top(profile, w, limit);
    let mut threads: Vec<u32> = profile.in_window(w).map(|s| s.tid).collect();
    threads.sort_unstable();
    threads.dedup();
    Windowed {
        from_ms: ms(w.from.unwrap_or(0)),
        to_ms: ms(w.to.unwrap_or(profile.span_ns)),
        unit: profile.unit,
        basis: profile.basis,
        samples: t.samples,
        total_weight: t.total_weight,
        threads: threads.len(),
        hangs: profile.intervals.iter().filter(|i| w.overlaps(i.start, i.end)).count(),
        top: t.functions,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Change {
    pub function: String,
    pub a_pct: f64,
    pub b_pct: f64,
    /// `b_pct - a_pct`: positive where `b` spends more of its time in the function.
    pub delta_pct: f64,
    /// Own time in each trace, in milliseconds, when both weigh time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b_ms: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Comparison {
    pub a: Side,
    pub b: Side,
    /// The functions whose share of own weight moved most, by the size of the move.
    pub changes: Vec<Change>,
    pub omitted: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Side {
    pub source: &'static str,
    pub unit: Unit,
    pub total_weight: u64,
    pub samples: usize,
    pub hangs: usize,
    pub longest_hang_ms: f64,
}

fn side(p: &Profile, w: Window, total: u64, samples: usize) -> Side {
    let hangs: Vec<&Interval> = p.intervals.iter().filter(|i| w.overlaps(i.start, i.end)).collect();
    Side {
        source: p.source,
        unit: p.unit,
        total_weight: total,
        samples,
        hangs: hangs.len(),
        longest_hang_ms: hangs.iter().map(|i| ms(i.end - i.start)).fold(0.0, f64::max),
    }
}

/// How `b` differs from `a`: each function's share of own weight in both (shares, not counts, so
/// traces of different lengths compare), the biggest moves first. Two traces whose weights count
/// different things (samples against time) compare by share all the same, and say so in `unit`.
pub fn compare(a: &Profile, b: &Profile, w: Window, limit: usize) -> Comparison {
    let (ta, total_a, n_a) = tally(a, w);
    let (tb, total_b, n_b) = tally(b, w);
    let mut names: Vec<&str> = ta.keys().chain(tb.keys()).copied().collect();
    names.sort_unstable();
    names.dedup();
    let both_time = a.unit == Unit::Nanos && b.unit == Unit::Nanos;
    let mut rows: Vec<Change> = names
        .into_iter()
        .map(|n| {
            let (own_a, own_b) = (ta.get(n).map_or(0, |v| v[0]), tb.get(n).map_or(0, |v| v[0]));
            let (a_pct, b_pct) = (pct(own_a, total_a), pct(own_b, total_b));
            Change {
                function: n.to_owned(),
                a_pct,
                b_pct,
                delta_pct: ((b_pct - a_pct) * 100.0).round() / 100.0,
                a_ms: both_time.then(|| ms(own_a)),
                b_ms: both_time.then(|| ms(own_b)),
            }
        })
        .filter(|c| c.delta_pct != 0.0)
        .collect();
    rows.sort_by(|x, y| y.delta_pct.abs().total_cmp(&x.delta_pct.abs()).then(x.function.cmp(&y.function)));
    let omitted = rows.len().saturating_sub(limit);
    rows.truncate(limit);
    Comparison { a: side(a, w, total_a, n_a), b: side(b, w, total_b, n_b), changes: rows, omitted }
}

// ---- Android frames ----------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Maybe<T> {
    Value(T),
    Unavailable { unavailable: String },
}

fn unavailable<T>(why: impl Into<String>) -> Maybe<T> {
    Maybe::Unavailable { unavailable: why.into() }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LateFrame {
    pub start_ms: f64,
    pub duration_ms: f64,
    /// What took most of the frame: `garbage collection`, or the slice with the most own time.
    pub cause: String,
    pub cause_ms: f64,
    /// Garbage collection that overlapped the frame, on any thread.
    pub gc_ms: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Reason {
    pub reason: String,
    pub frames: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct JankCount {
    pub jank_type: u32,
    pub frames: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Jank {
    /// App frames SurfaceFlinger's FrameTimeline recorded.
    pub frames: usize,
    pub janky: usize,
    /// The frames by their `JankType` bit mask (`FrameTimelineEvent.JankType`: 1 is none, each
    /// higher bit a reason SurfaceFlinger names), most frames first. The bits are reported as the
    /// trace has them: this reader doesn't name them.
    pub jank_types: Vec<JankCount>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Gc {
    pub collections: usize,
    pub total_ms: f64,
    /// The time some collection ran, over the trace's span.
    pub share_pct: f64,
    /// Collection time inside the late frames.
    pub in_late_frames_ms: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Frames {
    pub frames: usize,
    pub budget_ms: f64,
    pub late: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    /// Why the late frames were late, from what ran in them, most frames first.
    pub late_reasons: Vec<Reason>,
    /// The longest late frames.
    pub worst: Vec<LateFrame>,
    pub frame_timeline: Maybe<Jank>,
    pub gc: Maybe<Gc>,
}

/// A slice of an ART garbage collection: ART's atrace names it `... GC` (`Background concurrent
/// copying GC`, `Concurrent mark compact GC`) or `GC: ...` or `Garbage collection ...`.
fn is_gc(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "gc") || lower.contains("garbage collect")
}

/// Merges `(start, end)` spans and sums them.
fn union_ns(mut spans: Vec<(u64, u64)>) -> u64 {
    spans.sort_unstable();
    let (mut total, mut reach) = (0u64, 0u64);
    for (s, e) in spans {
        let s = s.max(reach);
        if e > s {
            total += e - s;
            reach = e;
        }
    }
    total
}

/// An Android trace's frames: those over the refresh budget with what took their time, the
/// FrameTimeline's reasons where the image recorded one, and the garbage collector's share.
pub fn android_frames(trace: &Trace, refresh_hz: f64, limit: usize) -> Frames {
    let frames = choreographer::frames(trace, None);
    let s = choreographer::summarize(&frames, refresh_hz);
    let (all, _) = slices(trace);
    let origin = [trace.start, trace.prints.first().map(|p| p.ts), trace.track_events.first().map(|e| e.ts)]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(0);
    let rel = |t: u64| t.saturating_sub(origin);

    let mut gc_spans: Vec<(u64, u64)> = all.iter().filter(|s| s.closed() && is_gc(&s.name)).map(|s| (s.start, s.end)).collect();
    gc_spans.sort_unstable();
    let gc_in = |lo: u64, hi: u64| {
        union_ns(gc_spans.iter().filter(|(s, e)| *s < hi && *e > lo).map(|(s, e)| ((*s).max(lo), (*e).min(hi))).collect())
    };

    // Closed slices of a thread, by start, for the frame's descendants.
    let mut by_thread: HashMap<u32, Vec<&Slice>> = HashMap::new();
    for sl in all.iter().filter(|s| s.closed()) {
        if let Some(t) = sl.tid {
            by_thread.entry(t).or_default().push(sl);
        }
    }
    for v in by_thread.values_mut() {
        v.sort_by_key(|s| s.start);
    }

    let mut late: Vec<(&choreographer::Frame, LateFrame)> = Vec::new();
    for f in frames.iter().filter(|f| f.duration_ns() > s.budget_ns) {
        let (gc_ns, cause) = (gc_in(f.start, f.end), {
            let own = f.tid.and_then(|t| by_thread.get(&t)).map(|v| {
                let from = v.partition_point(|s| s.start < f.start);
                let mut best: Option<(&Slice, u64)> = None;
                for sl in v[from..].iter().take_while(|s| s.start <= f.end) {
                    if sl.end > f.end || sl.name.starts_with(choreographer::DO_FRAME) {
                        continue;
                    }
                    let own = sl.duration().saturating_sub(sl.child_ns);
                    if best.is_none_or(|(_, b)| own > b) {
                        best = Some((sl, own));
                    }
                }
                best
            });
            own.flatten()
        });
        let (cause, cause_ns) = if gc_ns * 4 >= f.duration_ns() {
            ("garbage collection".to_owned(), gc_ns)
        } else {
            match cause {
                Some((sl, own)) => (sl.name.to_string(), own),
                None => ("work in doFrame itself (no nested slices)".to_owned(), f.duration_ns()),
            }
        };
        late.push((
            f,
            LateFrame { start_ms: ms(rel(f.start)), duration_ms: ms(f.duration_ns()), cause, cause_ms: ms(cause_ns), gc_ms: ms(gc_ns) },
        ));
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for (_, l) in &late {
        *counts.entry(&l.cause).or_default() += 1;
    }
    let mut late_reasons: Vec<Reason> = counts.into_iter().map(|(r, n)| Reason { reason: r.to_owned(), frames: n }).collect();
    late_reasons.sort_by(|a, b| b.frames.cmp(&a.frames).then(a.reason.cmp(&b.reason)));
    late_reasons.truncate(limit);
    let gc_in_late: u64 = late.iter().map(|(f, _)| gc_in(f.start, f.end)).sum();
    let mut worst: Vec<LateFrame> = late.into_iter().map(|(_, l)| l).collect();
    worst.sort_by(|a, b| b.duration_ms.total_cmp(&a.duration_ms).then(a.start_ms.total_cmp(&b.start_ms)));
    worst.truncate(limit);

    // FrameTimeline judges every app's frames: keep the app's own, the process whose main thread
    // ran the `doFrame` slices (a main thread's tid is its pid).
    let app_pid = {
        let mut by: HashMap<u32, usize> = HashMap::new();
        for t in frames.iter().filter_map(|f| f.tid) {
            *by.entry(t).or_default() += 1;
        }
        by.into_iter().max_by_key(|(t, n)| (*n, std::cmp::Reverse(*t))).map(|(t, _)| t)
    };
    let judged: Vec<&crate::perfetto::FrameJank> =
        trace.frame_timeline.iter().filter(|f| app_pid.is_none_or(|p| f.pid == Some(p))).collect();
    let frame_timeline = if judged.is_empty() {
        unavailable(
            "the trace has no FrameTimeline events: the image doesn't record them, so a late frame's reason comes from what ran in it",
        )
    } else {
        let mut counts: HashMap<u32, usize> = HashMap::new();
        for f in &judged {
            *counts.entry(f.jank_type).or_default() += 1;
        }
        let janky = judged.iter().filter(|f| f.jank_type > 1).count();
        let mut jank_types: Vec<JankCount> = counts.into_iter().map(|(jank_type, frames)| JankCount { jank_type, frames }).collect();
        jank_types.sort_by(|a, b| b.frames.cmp(&a.frames).then(a.jank_type.cmp(&b.jank_type)));
        Maybe::Value(Jank { frames: judged.len(), janky, jank_types })
    };

    let closed: Vec<&Slice> = all.iter().filter(|s| s.closed()).collect();
    let gc = if closed.is_empty() {
        unavailable("the trace has no slices (record atrace categories such as `art` and `view`, or track events)")
    } else {
        let lo = closed.iter().map(|s| s.start).min().unwrap_or(0);
        let hi = closed.iter().map(|s| s.end).max().unwrap_or(0);
        let ran = union_ns(gc_spans.clone());
        Maybe::Value(Gc {
            collections: gc_spans.len(),
            total_ms: ms(ran),
            share_pct: pct(ran, hi.saturating_sub(lo)),
            in_late_frames_ms: ms(gc_in_late),
        })
    };
    Frames {
        frames: s.frames,
        budget_ms: ms(s.budget_ns),
        late: s.over_budget,
        p50_ms: ms(s.p50_ns),
        p95_ms: ms(s.p95_ns),
        late_reasons,
        worst,
        frame_timeline,
        gc,
    }
}

#[cfg(test)]
mod tests;
