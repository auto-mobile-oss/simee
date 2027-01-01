//! The Failures pane's view model (#3438): the crashes, ANRs and native crashes of `failures_watch`
//! feeds, grouped by `sim_guest::failure_group` signature across devices, with each group's count,
//! devices, first and last seen, a timeline and the `crash_reports` entry to open. Pure: no Rune,
//! no device, no clock; the view that draws [`FailuresPane::rows`] and [`FailuresPane::text`]
//! sits beside it.
//!
//! - **Feeds** add: [`FailuresPane::push_watch`] reads one `failures_watch` answer for a device,
//!   and a failure the pane already has (same device, time, tag and pid) is kept once, so a feed
//!   that re-delivers an entry doesn't double its group's count.
//! - **Selection** is by group id (a hash of the signature), so it survives every feed update:
//!   a group's rows move as counts change, its id doesn't.
//! - **Timeline** cuts a group's first-to-last span into equal buckets, empty ones included.
//! - **Report** shows the selected group's newest failure's text in the page: both platforms'
//!   groups already hold it, so showing it makes no second call.
//! - **Follow** ([`Follow`]) is the page's feed: on open, the cursor first (`failures_watch` with
//!   none) and then the `crash_reports` list, so a crash from before the page opened is listed and
//!   none falls between the two; then `failures_watch` from the cursor every few seconds. A device
//!   without `failures_watch` still gets the list, and the page says that it doesn't follow
//!   ([`FailuresPane::not_following`]). An answer a device can't give is said in the page
//!   ([`FailuresPane::failed`]), never shown as "No failures yet".

use std::collections::HashSet;
use std::fmt::Write as _;

use rune::tok::{Theme, radius, type_};
use rune::{El, Tx, col, el, row, text};
use serde_json::{Value, json};
use sim_guest::dropbox::{Entry, Kind};
use sim_guest::failure_group::{self, Failure, Group, IosCrash, Report};

use crate::State;
use crate::sidebar::{PaneId, header};

/// One group's row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The group's id (12 hex digits of its signature's hash); the selection's key.
    pub id: String,
    /// What the group says: the newest failure's process and summary (either alone if that is all
    /// there is), else the signature.
    pub title: String,
    /// `crash`, `anr`, `native crash` or `ios`.
    pub kind: &'static str,
    pub count: usize,
    pub devices: Vec<String>,
    pub first: String,
    pub last: String,
    pub selected: bool,
}

/// One timeline bucket: the failures at or after `start` and before the next bucket's start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bucket {
    /// Seconds since the epoch of the bucket's start (the guest's clock read as UTC).
    pub start: i64,
    pub count: usize,
}

#[derive(Default)]
pub struct FailuresPane {
    failures: Vec<Failure>,
    selected: Option<String>,
    /// Why the feed can't be read (the device's own words), until an answer comes.
    error: Option<String>,
    /// What an answer says is missing (`incomplete`): shown above the list.
    note: Option<String>,
    /// Why new failures don't appear by themselves on this device, when they don't.
    unfollowed: Option<String>,
    /// The first listing of the page is out: not "No failures yet" until it is back.
    loading: bool,
}

impl FailuresPane {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one `failures_watch` answer for `device`; how many failures were new. An answer with no
    /// `failures` array adds none.
    pub fn push_watch(&mut self, device: &str, answer: &Value) -> usize {
        let failures = answer.get("failures").and_then(Value::as_array).into_iter().flatten();
        self.push_failures(failures.filter_map(|v| watched(device, v)).collect())
    }

    /// Add one answer of the feed for `device`: a `failures_watch` object or a `crash_reports`
    /// list (an Android report's text, or an iOS report read from its file: [`read_reports`]); how
    /// many failures were new. The first listing selects the newest group.
    pub fn took(&mut self, device: &str, answer: &Value) -> usize {
        let was_empty = self.failures.is_empty();
        self.loading = false;
        self.error = None;
        let added = match answer.as_array() {
            Some(list) => {
                self.note = list.iter().filter_map(Value::as_str).find(|l| l.starts_with("incomplete:")).map(str::to_owned);
                self.push_failures(list.iter().filter_map(|v| failure_of(device, v)).collect())
            }
            None => {
                if let Some(n) = answer.get("incomplete").and_then(Value::as_str) {
                    self.note = Some(n.to_owned());
                }
                self.push_watch(device, answer)
            }
        };
        if was_empty && self.selected.is_none() {
            let newest = self.groups().into_iter().max_by(|a, b| a.last.cmp(&b.last)).map(|g| g.id);
            self.selected = newest;
        }
        added
    }

    /// The feed can't be read: say why in the page.
    pub fn failed(&mut self, why: String) {
        self.loading = false;
        self.error = Some(why);
    }

    /// The device lists its failures but has no feed to follow: say so above the list.
    pub fn not_following(&mut self, why: &str) {
        self.unfollowed = Some(format!("New failures don't appear by themselves here (reload to read them): {why}"));
    }

    /// The page opened on a device: its first listing is on the way.
    pub fn loading(&mut self) {
        self.loading = true;
        self.error = None;
        self.note = None;
        self.unfollowed = None;
    }

    /// Add DropBox entries seen on `device`; how many were new.
    pub fn push(&mut self, device: &str, entries: Vec<Entry>) -> usize {
        let failures = entries.into_iter().map(|e| Failure { device: device.to_owned(), report: Report::Android(e) }).collect();
        self.push_failures(failures)
    }

    /// Add failures of either platform; how many were new.
    pub fn push_failures(&mut self, failures: Vec<Failure>) -> usize {
        let mut seen: HashSet<String> = self.failures.iter().map(identity).collect();
        let before = self.failures.len();
        self.failures.extend(failures.into_iter().filter(|f| seen.insert(identity(f))));
        self.failures.len() - before
    }

    /// Forget every failure and the selection.
    pub fn clear(&mut self) {
        self.failures.clear();
        self.selected = None;
        self.error = None;
        self.note = None;
        self.loading = false;
    }

    pub fn is_empty(&self) -> bool {
        self.failures.is_empty()
    }

    /// How many distinct failures (groups) the page lists: the count a nav row shows so a crash
    /// can be noticed with the page closed.
    pub fn group_count(&self) -> usize {
        self.groups().len()
    }

    /// What the pane says when there is nothing to list.
    pub fn empty_message(&self) -> Option<&'static str> {
        self.is_empty().then_some("No failures yet. Crashes, ANRs and native crashes from watched devices appear here, grouped.")
    }

    /// What the page says in the list's place: why the feed can't be read, that it is being read,
    /// else (with nothing to list) the empty text.
    pub fn status(&self) -> Option<String> {
        if let Some(e) = &self.error {
            return Some(format!("Can't read this device's failures: {e}"));
        }
        if self.loading && self.is_empty() {
            return Some("Reading the device's crash reports…".to_owned());
        }
        self.empty_message().map(str::to_owned)
    }

    pub fn note(&self) -> Option<&str> {
        self.note.as_deref().or(self.unfollowed.as_deref())
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Select a group by id; an unknown id clears the selection.
    pub fn select(&mut self, id: Option<&str>) {
        self.selected = id.filter(|id| self.groups().iter().any(|g| g.id == *id)).map(str::to_owned);
    }

    /// The groups, most frequent first, then most recent.
    pub fn rows(&self) -> Vec<Row> {
        failure_group::group(&self.failures)
            .into_iter()
            .map(|g| Row {
                selected: self.selected.as_deref() == Some(g.id.as_str()),
                title: title_of(&g),
                kind: kind_of(&g.representative.report),
                id: g.id,
                count: g.count,
                devices: g.devices,
                first: g.first,
                last: g.last,
            })
            .collect()
    }

    /// The selected group's failures in `buckets` equal slices of its first-to-last span (one
    /// bucket when it happened once or `buckets` is 0). A time the pane can't read counts in the
    /// first bucket.
    pub fn timeline(&self, buckets: usize) -> Vec<Bucket> {
        let Some(sig) = self.selected.as_deref().and_then(|id| self.signature_of(id)) else { return Vec::new() };
        let times: Vec<Option<i64>> =
            self.failures.iter().filter(|f| failure_group::signature(&f.report) == sig).map(|f| epoch_secs(f.report.time())).collect();
        let known: Vec<i64> = times.iter().flatten().copied().collect();
        let (Some(&lo), Some(&hi)) = (known.iter().min(), known.iter().max()) else {
            return vec![Bucket { start: 0, count: times.len() }];
        };
        let n = if hi == lo { 1 } else { buckets.max(1) };
        let span = (hi - lo + 1) as usize;
        let mut out: Vec<Bucket> = (0..n).map(|i| Bucket { start: lo + (i * span / n) as i64, count: 0 }).collect();
        for t in times {
            let i = t.map_or(0, |t| (((t - lo) as usize) * n / span).min(n - 1));
            out[i].count += 1;
        }
        out
    }

    /// The selected group's failures, newest first, as (device, time) lines.
    pub fn occurrences(&self) -> Vec<(String, String)> {
        let Some(sig) = self.selected.as_deref().and_then(|id| self.signature_of(id)) else { return Vec::new() };
        let mut out: Vec<(String, String)> = self
            .failures
            .iter()
            .filter(|f| failure_group::signature(&f.report) == sig)
            .map(|f| (f.device.clone(), f.report.time().to_owned()))
            .collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// The selected group's newest failure as report text: an Android entry's first line and text,
    /// an iOS report as the device wrote it. `None` with no selection.
    pub fn report_text(&self) -> Option<String> {
        let id = self.selected.as_deref()?;
        let group = self.groups().into_iter().find(|g| g.id == id)?;
        Some(match &group.representative.report {
            Report::Android(e) => e.report(),
            Report::Ios(c) => c.text.clone(),
        })
    }

    /// The pane as text: the empty message, else one line a group (the selection `>`, count,
    /// kind, title, devices, first and last seen), then the selected group's timeline.
    pub fn text(&self) -> String {
        if self.is_empty() || self.error.is_some() {
            return format!("{}\n", self.status().unwrap_or_default());
        }
        let mut out = String::new();
        for r in self.rows() {
            let _ = writeln!(
                out,
                "{} {}x {} {} [{}] {} .. {}",
                if r.selected { '>' } else { ' ' },
                r.count,
                r.kind,
                r.title,
                r.devices.join(", "),
                r.first,
                r.last
            );
        }
        let line = self.timeline(8);
        if !line.is_empty() {
            let _ = writeln!(out, "timeline: {}", line.iter().map(|b| b.count.to_string()).collect::<Vec<_>>().join(" "));
        }
        out
    }

    fn groups(&self) -> Vec<Group> {
        failure_group::group(&self.failures)
    }

    fn signature_of(&self, id: &str) -> Option<String> {
        self.groups().into_iter().find(|g| g.id == id).map(|g| g.signature)
    }
}

/// A failure's place in the feed: a re-delivered entry has the same one.
fn identity(f: &Failure) -> String {
    match &f.report {
        Report::Android(e) => format!("{}|{}|{}|{}", f.device, e.time, e.tag, e.pid.map_or(String::new(), |p| p.to_string())),
        Report::Ios(c) => format!("{}|{}|{}", f.device, c.time, c.process.as_deref().unwrap_or("")),
    }
}

fn kind_of(report: &Report) -> &'static str {
    match report {
        Report::Android(e) => match e.kind {
            Kind::Crash => "crash",
            Kind::Anr => "anr",
            Kind::Native => "native crash",
        },
        Report::Ios(_) => "ios",
    }
}

fn title_of(g: &Group) -> String {
    match &g.representative.report {
        // Two apps can fail with the same exception: the process tells them apart.
        Report::Android(e) => match (&e.process, &e.summary) {
            (Some(p), Some(s)) if !s.contains(p.as_str()) => Some(format!("{p}: {s}")),
            (p, s) => s.clone().or_else(|| p.clone()),
        },
        Report::Ios(c) => c.process.clone(),
    }
    .unwrap_or_else(|| g.signature.clone())
}

/// One item of a `crash_reports` list as a failure of `device`: an Android report's text, or an iOS
/// report (`{"path", "text"}`, [`read_reports`]). The `incomplete:` note and anything else isn't one.
fn failure_of(device: &str, v: &Value) -> Option<Failure> {
    let report = match v {
        Value::String(text) => Report::Android(Entry::from_report(text)?),
        Value::Object(o) => ios_report(o.get("path"), o.get("text")?.as_str()?),
        _ => return None,
    };
    Some(Failure { device: device.to_owned(), report })
}

/// One item of a `failures_watch` answer as a failure of `device`: an iOS item has the `path` of its
/// report file and the whole file as its `report`.
fn watched(device: &str, v: &Value) -> Option<Failure> {
    let report = match v.get("path") {
        Some(path) => ios_report(Some(path), v.get("report")?.as_str()?),
        None => Report::Android(entry_of(v)?),
    };
    Some(Failure { device: device.to_owned(), report })
}

/// An iOS report file's `text`, dated by its file name's `YYYY-MM-DD-HHMMSS` when it has no date.
fn ios_report(path: Option<&Value>, text: &str) -> Report {
    let mut crash = IosCrash::parse(text);
    if crash.time.is_empty() {
        crash.time = path.and_then(Value::as_str).and_then(time_of_file).unwrap_or_default();
    }
    Report::Ios(crash)
}

/// `YYYY-MM-DD HH:MM:SS` from a report file's name (`App-2026-12-11-234427.ips`).
fn time_of_file(path: &str) -> Option<String> {
    let name = path.rsplit('/').next()?;
    let digits: Vec<(usize, char)> = name.char_indices().collect();
    (0..digits.len()).find_map(|i| {
        let w = name.get(digits[i].0..)?.get(..17)?;
        let b = w.as_bytes();
        let ok = b[4] == b'-'
            && b[7] == b'-'
            && b[10] == b'-'
            && w.bytes().enumerate().all(|(k, c)| [4, 7, 10].contains(&k) || c.is_ascii_digit());
        ok.then(|| format!("{} {}:{}:{}", &w[..10], &w[11..13], &w[13..15], &w[15..17]))
    })
}

/// The largest iOS report file read, and how many of the newest.
const REPORT_BYTES: u64 = 2 << 20;
const REPORT_FILES: usize = 20;

/// A `crash_reports` answer with its file paths (iOS's shape) read: each of the newest
/// [`REPORT_FILES`] becomes `{"path", "text"}`; an Android answer (report text) is kept as it is.
/// Reads files, so it runs on a worker, never the UI thread.
pub fn read_reports(answer: Value) -> Value {
    let Value::Array(list) = answer else { return answer };
    let mut files = 0;
    let read = |v: Value| match v {
        Value::String(s) if is_report_path(&s) => {
            files += 1;
            if files > REPORT_FILES {
                return None;
            }
            let ok = std::fs::metadata(&s).is_ok_and(|m| m.len() <= REPORT_BYTES);
            let text = ok.then(|| std::fs::read_to_string(&s).ok()).flatten()?;
            Some(json!({"path": s, "text": text}))
        }
        other => Some(other),
    };
    Value::Array(list.into_iter().filter_map(read).collect())
}

/// An iOS `crash_reports` item: a path to an `.ips` or `.crash` file, not a report's text.
fn is_report_path(s: &str) -> bool {
    !s.contains('\n') && (s.ends_with(".ips") || s.ends_with(".crash"))
}

/// How often the page reads the feed again while it shows, seconds: Android's `failures_watch` runs
/// seven `dumpsys` calls, iOS's lists the host's reports and reads the new ones.
pub const POLL: f64 = 5.0;

/// The page's feed: which device it follows, from which cursor, and the one poll out. A device
/// switch or a hidden page lets go of it, and an answer it didn't ask for is dropped
/// ([`Follow::accepts`]).
#[derive(Debug, Default)]
pub struct Follow {
    device: Option<String>,
    cursor: Option<String>,
    /// The device has no `failures_watch`: the list is all there is.
    refused: bool,
    /// Answers numbered at or below this are an earlier feed's.
    since: u64,
    /// The poll submitted and not answered: one at a time.
    out: Option<u64>,
    last: Option<f64>,
    /// Reads in a row that failed; each doubles the wait, up to 8 times.
    fails: u32,
    /// The `crash_reports` list was taken.
    listed: bool,
}

impl Follow {
    /// Start over on `device`: answers numbered up to `since` are dropped from now on.
    pub fn open(&mut self, device: &str, since: u64) {
        *self = Follow { device: Some(device.to_owned()), since, ..Follow::default() };
    }

    /// The page is gone (or the device): nothing is polled and no late answer is taken.
    pub fn close(&mut self) {
        *self = Follow::default();
    }

    pub fn device(&self) -> Option<&str> {
        self.device.as_deref()
    }

    /// Whether a poll is out.
    #[cfg(test)]
    pub fn polling(&self) -> bool {
        self.out.is_some()
    }

    /// Whether an answer numbered `seq` from `device` belongs to the feed as it is now.
    pub fn accepts(&self, device: &str, seq: u64) -> bool {
        self.device.as_deref() == Some(device) && seq > self.since
    }

    /// An answer was taken: its cursor, and whether it was the `crash_reports` list.
    pub fn answered(&mut self, cursor: Option<&str>, list: bool) {
        if let Some(c) = cursor {
            self.cursor = Some(c.to_owned());
        }
        self.listed |= list;
        if self.ready() {
            self.fails = 0;
        }
    }

    /// The opening reads are in: the list, and the cursor where there is one.
    fn ready(&self) -> bool {
        self.listed && (self.cursor.is_some() || self.refused)
    }

    /// Whether `why`, a read's error, is the device having no `failures_watch` (an older simee's
    /// iOS): asked first, so that is the opening's first error. The list is still to come.
    pub fn refuses(&mut self, why: &str) -> bool {
        let first = !self.refused && !self.listed && self.cursor.is_none() && why.contains("isn't available on");
        self.refused |= first;
        first
    }

    /// A read failed: wait longer before the next.
    pub fn failed(&mut self) {
        self.fails = self.fails.saturating_add(1);
    }

    /// The poll numbered `seq` is back (whatever its answer was).
    pub fn polled(&mut self, seq: u64) {
        if self.out == Some(seq) {
            self.out = None;
        }
    }

    /// Seconds between reads now.
    pub fn wait(&self) -> f64 {
        POLL * f64::from(1u32 << self.fails.min(3))
    }

    /// The next read at `now`, if one is due: `(method, params without the device)`; and the
    /// seconds until the next look. [`Follow::sent`] says the poll went out.
    pub fn due(&mut self, now: f64) -> (Option<(&'static str, Value)>, f64) {
        let wait = self.wait();
        if self.out.is_some() || !self.ready() {
            return (None, wait);
        }
        let at = self.last.map_or(now, |t| t + wait);
        if now < at {
            return (None, at - now);
        }
        let Some(cursor) = &self.cursor else { return (None, wait) };
        self.last = Some(now);
        (Some(("failures_watch", json!({"cursor": cursor, "wait_ms": 0}))), wait)
    }

    /// The poll was submitted as `seq`.
    pub fn sent(&mut self, seq: u64) {
        self.out = Some(seq);
    }

    /// Whether an opening read failed, so the feed starts over once the wait is up.
    pub fn restart_due(&self, now: f64) -> bool {
        self.fails > 0 && !self.ready() && self.last.is_some_and(|t| now >= t + self.wait())
    }

    /// The feed's clock starts at `now` if it hasn't: the first poll and a restart wait from here.
    pub fn touch(&mut self, now: f64) {
        self.last.get_or_insert(now);
    }
}

/// One `failures` item of an Android `failures_watch` answer as an entry. The item's `report` is the
/// entry's header line then its text.
fn entry_of(v: &Value) -> Option<Entry> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    let tag = s("tag")?;
    let report = s("report").unwrap_or_default();
    Some(Entry {
        time: s("at")?,
        kind: Kind::of(&tag)?,
        tag,
        process: s("process"),
        pid: v.get("pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok()),
        package: s("package"),
        summary: s("summary"),
        text: report.split_once('\n').map_or(String::new(), |(_, rest)| rest.to_owned()),
    })
}

/// Seconds since the epoch of `YYYY-MM-DD HH:MM:SS[.mmm]`, read as UTC; `None` for other text.
fn epoch_secs(time: &str) -> Option<i64> {
    let (date, clock) = time.split_once(' ')?;
    let num = |s: &str| s.parse::<i64>().ok();
    let mut d = date.split('-');
    let (y, m, day) = (num(d.next()?)?, num(d.next()?)?, num(d.next()?)?);
    let mut c = clock.split('.').next()?.split(':');
    let (h, mi, s) = (num(c.next()?)?, num(c.next()?)?, num(c.next()?)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    // Days from civil (Hinnant): the date's day count since 1970-01-01.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400 + h * 3600 + mi * 60 + s)
}

// ----- the view ---------------------------------------------------------------------------------

/// How many timeline buckets the pane draws.
const BUCKETS: usize = 12;

/// The tallest timeline bar.
const BAR_MAX: f32 = 32.0;

/// Selects the group `id` (a press on its row), or none when it already is.
fn toggle(s: &mut State, id: &str) {
    let on = s.debug.failures.selected() == Some(id);
    s.debug.failures.select(if on { None } else { Some(id) });
}

fn group_row(r: &Row, nth: usize, t: Theme) -> El {
    let id = r.id.clone();
    let (fill, hover) = if r.selected { (t.control_track, t.control_track) } else { (t.control_off, t.hover) };
    let what = format!("{}x {} {}", r.count, r.kind, r.title);
    row()
        .key(format!("failures-row-{nth}"))
        .role("button")
        .label(what.clone())
        .a11y_selected(r.selected)
        .w_full()
        .gap(8.0)
        .px(8.0)
        .py(6.0)
        .radius(radius::SM)
        .fill(fill)
        .hover(hover)
        .on_press(move |s: &mut State, _: &mut Tx| toggle(s, &id))
        .child(text(format!("{}x", r.count)).key(format!("failures-count-{nth}")).font(type_::MONO_CAPTION).color(t.text).w(36.0))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(text(format!("{} {}", r.kind, r.title)).key(format!("failures-title-{nth}")).font(type_::LABEL).color(t.text).wrap())
                .child(
                    text(format!("{} · {} .. {}", r.devices.join(", "), r.first, r.last))
                        .key(format!("failures-seen-{nth}"))
                        .font(type_::MONO_CAPTION)
                        .color(t.text_secondary)
                        .wrap(),
                ),
        )
}

/// The most of a report the page draws: a long ANR holds every thread's stack.
const REPORT_SHOWN: usize = 6000;

fn clip(report: &str) -> String {
    match report.char_indices().nth(REPORT_SHOWN) {
        Some((end, _)) => format!("{}\n… {} more characters", &report[..end], report[end..].chars().count()),
        None => report.to_owned(),
    }
}

fn timeline(buckets: &[Bucket], t: Theme) -> El {
    let top = buckets.iter().map(|b| b.count).max().unwrap_or(1).max(1);
    let mut bars = row().key("failures-timeline").w_full().h(BAR_MAX).gap(2.0).items_end().a11y_hidden();
    for (i, b) in buckets.iter().enumerate() {
        let h = if b.count == 0 { 2.0 } else { 4.0 + (BAR_MAX - 4.0) * b.count as f32 / top as f32 };
        let color = if b.count == 0 { t.control_off } else { t.text_secondary };
        bars = bars.child(el().key(format!("failures-bucket-{i}")).grow(1.0).h(h).radius(1.0).fill(color));
    }
    bars
}

pub fn body(s: &State, t: Theme) -> El {
    let m = &s.debug.failures;
    let reload = crate::debug::view_trailing::<State>(&s.debug, t);
    let mut c = col().key("panel-failures").w_full().gap(8.0).child(header(PaneId::Failures, reload, t));
    if let Some(message) = m.status().filter(|_| m.is_empty() || m.error.is_some()) {
        return c.child(text(message).key("failures-empty").font(type_::BODY).color(t.text_secondary).wrap());
    }
    if let Some(note) = m.note() {
        c = c.child(text(note.to_owned()).key("failures-note").font(type_::MONO_CAPTION).color(t.text_secondary).wrap());
    }
    let mut list = col().key("failures-list").w_full().gap(4.0);
    for (i, r) in m.rows().iter().enumerate() {
        list = list.child(group_row(r, i, t));
    }
    c = c.child(list);
    if m.selected().is_none() {
        return c.child(text("Select a group to see when it happened.").key("failures-hint").font(type_::LABEL).color(t.text_secondary));
    }
    let line = m.timeline(BUCKETS);
    let total: usize = line.iter().map(|b| b.count).sum();
    c = c
        .child(text("TIMELINE").font(type_::SECTION).color(t.text_secondary))
        .child(timeline(&line, t))
        .child(
            text(format!("{total} in {} slices: {}", line.len(), line.iter().map(|b| b.count.to_string()).collect::<Vec<_>>().join(" ")))
                .key("failures-timeline-text")
                .font(type_::MONO_CAPTION)
                .color(t.text_secondary),
        )
        .child(text("OCCURRENCES").font(type_::SECTION).color(t.text_secondary));
    for (i, (device, time)) in m.occurrences().iter().enumerate() {
        c = c.child(text(format!("{time}  {device}")).key(format!("failures-occurrence-{i}")).font(type_::MONO_CAPTION).color(t.text));
    }
    if let Some(report) = m.report_text() {
        c = c
            .child(text("REPORT").font(type_::SECTION).color(t.text_secondary))
            .child(text(clip(&report)).key("failures-report").font(type_::MONO_CAPTION).color(t.text).wrap());
    }
    c
}

// ----- scenes -----------------------------------------------------------------------------------

/// A `failures_watch` answer as the API gives it: a crash of one app on two devices (filed
/// twice) and an ANR on the first.
pub fn fixture() -> [(&'static str, Value); 2] {
    let crash = |at: &str, pid: u32| {
        json!({"at": at, "tag": "data_app_crash", "process": "com.example.shop", "pid": pid, "package": "com.example.shop",
            "summary": "java.lang.NullPointerException: Attempt to invoke virtual method on a null object reference",
            "report": format!("{at} data_app_crash (text, 600 bytes)\nProcess: com.example.shop\n\njava.lang.NullPointerException: Attempt to invoke virtual method on a null object reference\n\tat com.example.shop.CartViewModel.total(CartViewModel.kt:42)\n\tat com.example.shop.CartFragment.onClick(CartFragment.kt:67)\n")})
    };
    let anr = json!({"at": "2026-12-12 09:40:00", "tag": "data_app_anr", "process": "com.example.shop", "pid": 4242, "package": "com.example.shop",
        "summary": "Application Not Responding: main thread blocked for 5+ seconds",
        "report": "2026-12-12 09:40:00 data_app_anr (text, 800 bytes)\nProcess: com.example.shop\nSubject: Application Not Responding\n\n\"main\" prio=5 tid=1 Blocked\n  at com.example.shop.db.OrderDao.load(OrderDao.kt:88)\n"});
    [
        (
            "emulator-5554",
            json!({"cursor": "c1", "failures": [crash("2026-12-12 09:15:42", 4242), anr, crash("2026-12-12 09:30:10", 4300)]}),
        ),
        ("emulator-5556", json!({"cursor": "c2", "failures": [crash("2026-12-12 09:25:00", 77)]})),
    ]
}

/// The demo's answers: two groups, the crash on both devices.
pub fn demo(m: &mut FailuresPane) {
    for (device, answer) in fixture() {
        m.push_watch(device, &answer);
    }
}

/// `pane-failures`'s sibling `pane-failures-selected`: the first group picked.
pub fn selected_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Failures, false, true);
    let first = s.debug.failures.rows().first().map(|r| r.id.clone());
    s.debug.failures.select(first.as_deref());
}

/// `pane-failures-empty`: nothing came in yet.
pub fn empty_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Failures, false, true);
    s.debug.failures.clear();
}

/// The Failures pane's headless scenes beside the sidebar's `pane-failures` (#3495).
pub static SCENES: &[crate::Scene] = &[("pane-failures-empty", empty_scene), ("pane-failures-selected", selected_scene)];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sim_guest::dropbox;

    const FIXTURES: [&str; 4] = [
        include_str!("../../crates/sim-guest/testdata/failure-group/mock-failure-group-1.txt"),
        include_str!("../../crates/sim-guest/testdata/failure-group/mock-failure-group-2.txt"),
        include_str!("../../crates/sim-guest/testdata/failure-group/mock-failure-group-3.txt"),
        include_str!("../../crates/sim-guest/testdata/failure-group/mock-failure-group-4.txt"),
    ];

    fn mock(i: usize) -> Vec<Entry> {
        dropbox::parse(FIXTURES[i - 1])
    }

    /// The mock's crash at a later time, as another build or device would file it.
    fn later(i: usize, time: &str, pid: u32) -> Vec<Entry> {
        mock(i).into_iter().map(|e| Entry { time: time.to_owned(), pid: Some(pid), ..e }).collect()
    }

    fn two_devices() -> FailuresPane {
        let mut p = FailuresPane::new();
        p.push("emulator-5554", mock(1));
        p.push("emulator-5554", mock(2));
        p.push("emulator-5556", later(1, "2026-11-29 10:25:00", 77));
        p
    }

    #[test]
    fn groups_one_bug_across_two_devices() {
        let rows = two_devices().rows();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].count, 2);
        assert_eq!(rows[0].devices, ["emulator-5554", "emulator-5556"]);
        assert_eq!(rows[0].kind, "crash");
        assert_eq!(rows[1].devices, ["emulator-5554"]);
        assert_eq!(rows[1].kind, "anr");
    }

    /// #5026: the same exception in two apps is two rows that name the apps.
    #[test]
    fn each_row_names_its_process() {
        let mut p = FailuresPane::new();
        p.push("d", mock(1));
        let mine = p.failures[0].clone();
        let Report::Android(e) = &mine.report else { panic!("an Android entry") };
        let (process, summary) = (e.process.clone().expect("a process"), e.summary.clone().expect("a summary"));
        assert_eq!(p.rows()[0].title, format!("{process}: {summary}"));
        // Neither is said twice, and either alone is enough.
        let title = |process: Option<&str>, summary: Option<&str>| {
            let report = Report::Android(Entry { process: process.map(str::to_owned), summary: summary.map(str::to_owned), ..e.clone() });
            title_of(&failure_group::group(&[Failure { device: "d".into(), report }])[0])
        };
        assert_eq!(title(Some("com.b"), Some("boom")), "com.b: boom");
        assert_eq!(title(Some("com.b"), Some("ANR in com.b")), "ANR in com.b");
        assert_eq!((title(Some("com.b"), None), title(None, Some("boom"))), ("com.b".into(), "boom".into()));
    }

    #[test]
    fn counts_and_first_and_last_seen() {
        let rows = two_devices().rows();
        assert_eq!((rows[0].first.as_str(), rows[0].last.as_str()), ("2026-11-29 10:15:42", "2026-11-29 10:25:00"));
        assert_eq!((rows[1].count, rows[1].first.as_str(), rows[1].last.as_str()), (1, "2026-11-29 10:20:00", "2026-11-29 10:20:00"));
    }

    #[test]
    fn all_four_mocks_are_four_groups() {
        let mut p = FailuresPane::new();
        for i in 1..=4 {
            p.push("d", mock(i));
        }
        assert_eq!(p.rows().len(), 4);
    }

    #[test]
    fn selection_is_kept_across_feed_updates() {
        let mut p = two_devices();
        let anr = p.rows()[1].id.clone();
        p.select(Some(&anr));
        // Two more of the other group: the ANR's row moves, its selection doesn't.
        p.push("emulator-5556", later(1, "2026-11-29 10:30:00", 78));
        p.push("emulator-5554", later(1, "2026-11-29 10:31:00", 79));
        assert_eq!(p.selected(), Some(anr.as_str()));
        let rows = p.rows();
        assert!(rows[1].selected && rows[1].id == anr && !rows[0].selected);
        // A new group doesn't take it; an unknown id clears it.
        p.push("d", mock(4));
        assert_eq!(p.selected(), Some(anr.as_str()));
        p.select(Some("nope"));
        assert_eq!(p.selected(), None);
    }

    #[test]
    fn a_redelivered_failure_is_kept_once() {
        let mut p = FailuresPane::new();
        assert_eq!(p.push("d", mock(1)), 1);
        assert_eq!(p.push("d", mock(1)), 0);
        assert_eq!(p.rows()[0].count, 1);
        // The same entry from another device is another failure.
        assert_eq!(p.push("e", mock(1)), 1);
        assert_eq!(p.rows()[0].count, 2);
    }

    #[test]
    fn timeline_buckets_the_selected_group() {
        let mut p = two_devices();
        assert!(p.timeline(4).is_empty(), "no selection, no timeline");
        // 10:15:42, 10:25:00 and 10:35:41: a 1200 s span, 300 s a bucket.
        p.push("emulator-5556", later(1, "2026-11-29 10:35:41", 80));
        p.select(Some(&p.rows()[0].id.clone()));
        let t = p.timeline(4);
        assert_eq!(t.iter().map(|b| b.count).collect::<Vec<_>>(), [1, 1, 0, 1]);
        assert_eq!(t[1].start - t[0].start, 300);
        // One failure is one bucket however many are asked for.
        p.select(Some(&p.rows()[1].id.clone()));
        assert_eq!(p.timeline(4), [Bucket { start: epoch_secs("2026-11-29 10:20:00").unwrap(), count: 1 }]);
        assert!(p.text().contains("timeline: 1\n"), "{}", p.text());
    }

    #[test]
    fn occurrences_are_newest_first() {
        let mut p = two_devices();
        p.select(Some(&p.rows()[0].id.clone()));
        assert_eq!(
            p.occurrences(),
            [
                ("emulator-5556".to_owned(), "2026-11-29 10:25:00".to_owned()),
                ("emulator-5554".to_owned(), "2026-11-29 10:15:42".to_owned())
            ]
        );
    }

    #[test]
    fn watch_answers_are_read_and_a_second_answer_adds_to_the_groups() {
        let entry = &mock(2)[0];
        let answer = json!({"cursor": "f2|x|", "failures": [{
            "at": entry.time, "kind": "anr", "tag": entry.tag, "process": entry.process, "pid": entry.pid,
            "package": entry.package, "summary": entry.summary, "report": entry.report()}]});
        let mut p = FailuresPane::new();
        assert_eq!(p.push_watch("emulator-5554", &answer), 1);
        assert_eq!(p.push_watch("emulator-5554", &json!({"cursor": "f2|x|", "failures": []})), 0);
        let again = |at: &str, pid: u64| {
            let mut v = answer.clone();
            v["failures"][0]["at"] = json!(at);
            v["failures"][0]["pid"] = json!(pid);
            v
        };
        p.push_watch("emulator-5556", &again("2026-11-29 11:00:00", 9));
        let rows = p.rows();
        assert_eq!(rows.len(), 1, "the report's stack groups the two answers: {rows:?}");
        assert_eq!((rows[0].count, rows[0].kind), (2, "anr"));
    }

    #[test]
    fn an_empty_pane_says_so() {
        let mut p = FailuresPane::new();
        assert!(p.rows().is_empty() && p.timeline(4).is_empty());
        assert!(p.text().starts_with("No failures yet."), "{}", p.text());
        p.push("d", mock(1));
        assert_eq!(p.empty_message(), None);
        p.select(Some(&p.rows()[0].id.clone()));
        p.clear();
        assert!(p.is_empty() && p.selected().is_none());
    }

    #[test]
    fn text_marks_the_selection() {
        let mut p = two_devices();
        p.select(Some(&p.rows()[0].id.clone()));
        let text = p.text();
        let first = text.lines().next().unwrap();
        assert!(first.starts_with("> 2x crash "), "{text}");
        assert!(first.contains("[emulator-5554, emulator-5556]"), "{text}");
        assert!(text.lines().nth(1).unwrap().starts_with("  1x anr "), "{text}");
    }

    #[test]
    fn epoch_seconds_read_dropbox_times() {
        assert_eq!(epoch_secs("1970-01-01 00:00:00"), Some(0));
        assert_eq!(epoch_secs("2026-11-29 10:15:42.123"), Some(1_795_947_342));
        assert_eq!(epoch_secs("2024-03-01 00:00:00").unwrap() - epoch_secs("2024-02-28 00:00:00").unwrap(), 2 * 86_400);
        assert_eq!(epoch_secs("soon"), None);
    }

    fn report(at: &str, pid: u32) -> String {
        let (text, summary) = (
            "Process: com.example.app\nPackage: com.example.app v1\n\njava.lang.IllegalStateException: boom\n\tat com.example.app.Main.run(Main.kt:1)",
            "boom",
        );
        Entry {
            time: at.into(),
            tag: "data_app_crash".into(),
            kind: Kind::Crash,
            process: Some("com.example.app".into()),
            pid: Some(pid),
            package: Some("com.example.app".into()),
            summary: Some(summary.into()),
            text: text.into(),
        }
        .report()
    }

    #[test]
    fn a_crash_reports_list_fills_the_page_and_the_newest_group_is_selected() {
        let mut p = FailuresPane::new();
        p.loading();
        assert_eq!(p.status().as_deref(), Some("Reading the device's crash reports…"));
        let list = json!(["incomplete: data_app_anr was cut", report("2026-12-12 09:20:00", 2), report("2026-12-12 09:10:00", 1)]);
        assert_eq!(p.took("emulator-5554", &list), 2, "the note isn't a failure");
        assert_eq!(p.note(), Some("incomplete: data_app_anr was cut"));
        assert_eq!(p.rows().len(), 1);
        assert_eq!(p.rows()[0].count, 2);
        assert!(p.selected().is_some(), "the newest group is selected");
        assert!(p.report_text().is_some_and(|t| t.contains("IllegalStateException")));
        // The same crash from the watch feed is the one already listed.
        let watch =
            json!({"cursor": "c", "failures": [{"at": "2026-12-12 09:20:00", "tag": "data_app_crash", "pid": 2, "report": "x\ny"}]});
        assert_eq!(p.took("emulator-5554", &watch), 0);
        // A press that unselects isn't undone by a later poll.
        p.select(None);
        p.took("emulator-5554", &json!({"cursor": "d", "failures": []}));
        assert_eq!(p.selected(), None);
    }

    #[test]
    fn an_ios_report_file_is_a_failure_dated_by_its_text_or_its_name() {
        let ips = "{\"app_name\":\"Demo\",\"timestamp\":\"2026-12-11 23:44:27.00 -0800\"}\n{\"procName\":\"Demo\",\"captureTime\":\"2026-12-11 23:44:27.1 -0800\"}";
        let mut p = FailuresPane::new();
        let list = json!([{"path": "/Logs/Demo-2026-12-11-234427.ips", "text": ips}, {"path": "/Logs/Old-2026-12-10-101010.ips", "text": "not json"}]);
        assert_eq!(p.took("ios-1", &list), 2);
        let rows = p.rows();
        assert!(rows.iter().all(|r| r.kind == "ios"), "{rows:?}");
        assert!(rows.iter().any(|r| r.last == "2026-12-11 23:44:27"), "{rows:?}");
        assert!(rows.iter().any(|r| r.last == "2026-12-10 10:10:10"), "dated by its file name: {rows:?}");
        assert_eq!(time_of_file("/x/a.ips"), None);
    }

    #[test]
    fn report_files_are_read_on_the_worker_and_android_text_is_kept() {
        let dir = std::env::temp_dir().join(format!("simee-failures-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("App-2026-12-11-234427.ips");
        std::fs::write(&path, "report text").expect("file");
        let gone = dir.join("Gone-2026-12-11-000000.ips");
        let android = report("2026-12-12 09:20:00", 2);
        let out = read_reports(json!([path.to_string_lossy(), gone.to_string_lossy(), android]));
        std::fs::remove_dir_all(&dir).ok();
        let list = out.as_array().expect("list");
        assert_eq!(list.len(), 2, "a file that's gone is left out: {list:?}");
        assert_eq!(list[0]["text"], "report text");
        assert_eq!(list[1], json!(android));
        assert_eq!(read_reports(json!({"cursor": "c"})), json!({"cursor": "c"}));
    }

    #[test]
    fn a_failed_read_is_said_not_shown_as_no_failures() {
        let mut p = FailuresPane::new();
        p.failed("failures_watch isn't available on iOS devices".into());
        let said = p.status().expect("a status");
        assert!(said.contains("isn't available on iOS devices") && !said.contains("No failures yet"), "{said}");
        assert!(p.text().contains("isn't available"), "{}", p.text());
        // The next answer clears it, and an empty one then says so.
        p.took("d", &json!([]));
        assert!(p.status().is_some_and(|s| s.starts_with("No failures yet")));
    }

    #[test]
    fn the_feed_follows_one_device_at_a_time() {
        let mut f = Follow::default();
        assert_eq!(f.due(0.0).0, None, "nothing open");
        f.open("a", 10);
        assert!(f.accepts("a", 11) && !f.accepts("a", 10) && !f.accepts("b", 11));
        assert_eq!(f.due(0.0).0, None, "not before the cursor and the list");
        f.answered(Some("c1"), false);
        f.answered(None, true);
        f.touch(0.0);
        assert_eq!(f.due(1.0).0, None, "an interval from opening");
        let (call, _) = f.due(POLL);
        assert_eq!(call, Some(("failures_watch", json!({"cursor": "c1", "wait_ms": 0}))));
        f.sent(20);
        assert_eq!(f.due(POLL * 3.0).0, None, "one at a time");
        f.polled(20);
        f.failed();
        assert_eq!(f.wait(), POLL * 2.0, "a failure backs off");
        f.close();
        assert!(!f.accepts("a", 99) && f.device().is_none());
        // No `failures_watch` there: the list is all, and nothing starts over for it.
        f.open("old", 0);
        assert!(f.refuses("`failures_watch` isn't available on iOS devices (it works on Android)"));
        assert!(!f.refuses("`crash_reports` isn't available on iOS devices"), "the list's own error");
        f.answered(None, true);
        f.touch(0.0);
        assert_eq!(f.due(POLL * 9.0).0, None);
        assert!(!f.restart_due(POLL * 9.0));
        // Any other error is a failed read.
        f.open("off", 0);
        assert!(!f.refuses("the device isn't booted"));
    }

    #[test]
    fn an_ios_watch_answer_is_the_same_failure_as_its_list_item() {
        let text = include_str!("../../crates/sim-guest/testdata/ips-settings-abort-ios27.ips");
        let path = "/L/Preferences-2026-12-25-061204.ips";
        let mut p = FailuresPane::new();
        p.took("ios", &json!([{"path": path, "text": text}]));
        let listed = p.rows();
        assert_eq!((listed.len(), listed[0].count, listed[0].kind), (1, 1, "ios"));
        let item = sim_guest::ips_feed::failure(path, text);
        assert_eq!(p.took("ios", &json!({"cursor": "i1|1|[]", "failures": [item]})), 0, "counted once");
        assert_eq!(p.rows(), listed);
        // Alone, it is the same failure.
        let mut q = FailuresPane::new();
        assert_eq!(q.took("ios", &json!({"cursor": "i1|1|[]", "failures": [item]})), 1);
        assert_eq!((q.rows()[0].id.as_str(), q.rows()[0].last.as_str()), (listed[0].id.as_str(), listed[0].last.as_str()));
    }

    use crate::registry::testing::{info, press, window};

    fn texts(rt: &rune::Runtime<State>, key: &str) -> String {
        info(rt, key).and_then(|e| e.text).unwrap_or_default()
    }

    #[test]
    fn the_scene_lists_two_groups_with_their_counts() {
        let rt = window(|s| crate::sidebar::scene(s, PaneId::Failures, false, true));
        assert!(info(&rt, "panel-failures").is_some());
        assert_eq!(texts(&rt, "failures-count-0"), "3x");
        assert_eq!(texts(&rt, "failures-count-1"), "1x");
        assert!(texts(&rt, "failures-title-0").starts_with("crash "));
        assert!(texts(&rt, "failures-title-1").starts_with("anr "));
        assert!(texts(&rt, "failures-seen-0").contains("emulator-5554, emulator-5556"));
        assert!(info(&rt, "failures-timeline").is_none(), "nothing selected: no timeline");
        assert!(info(&rt, "failures-empty").is_none());
    }

    #[test]
    fn selecting_a_group_shows_its_timeline_occurrences_and_report() {
        let mut rt = window(|s| crate::sidebar::scene(s, PaneId::Failures, false, true));
        press(&mut rt, "failures-row-0");
        assert!(rt.state.debug.failures.selected().is_some());
        assert!(info(&rt, "failures-timeline").is_some());
        assert_eq!(texts(&rt, "failures-timeline-text").split(' ').next(), Some("3"));
        assert!(texts(&rt, "failures-occurrence-0").starts_with("2026-12-12 09:30:10"));
        assert!(info(&rt, "failures-occurrence-2").is_some() && info(&rt, "failures-occurrence-3").is_none());
        assert!(texts(&rt, "failures-report").contains("CartFragment.onClick"), "the report is in the page, no second call");
        press(&mut rt, "failures-row-0");
        assert!(rt.state.debug.failures.selected().is_none(), "a second press unselects");
        assert!(info(&rt, "failures-timeline").is_none());
    }

    #[test]
    fn the_empty_scene_says_so() {
        let rt = window(empty_scene);
        assert_eq!(texts(&rt, "failures-empty"), FailuresPane::new().empty_message().unwrap());
        assert!(info(&rt, "failures-row-0").is_none());
    }

    #[test]
    fn the_demo_is_the_fixture_answers() {
        let mut p = FailuresPane::new();
        demo(&mut p);
        assert_eq!(p.rows().iter().map(|r| r.count).collect::<Vec<_>>(), [3, 1]);
    }
}
