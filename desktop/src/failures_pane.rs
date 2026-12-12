//! The Failures pane's view model (#3438): the crashes, ANRs and native crashes of `failures_watch`
//! feeds, grouped by `sim_core::failure_group` signature across devices, with each group's count,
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
//! - **Open report** names the `crash_reports` call and the entry in it that the selected group's
//!   newest failure is: the pane never reads a report itself.

#![cfg_attr(not(test), allow(dead_code))]

use std::collections::HashSet;
use std::fmt::Write as _;

use serde_json::Value;
use sim_core::dropbox::{Entry, Kind};
use sim_core::failure_group::{self, Failure, Group, Report};

/// One group's row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The group's id (12 hex digits of its signature's hash); the selection's key.
    pub id: String,
    /// What the group says: the newest failure's summary, else its process, else the signature.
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

/// The `crash_reports` entry to open: call it for `device` (with `bundle_id` when the report names
/// a package) and take the entry filed at `time` with `tag`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenReport {
    pub device: String,
    pub bundle_id: Option<String>,
    pub time: String,
    pub tag: Option<String>,
}

#[derive(Default)]
pub struct FailuresPane {
    failures: Vec<Failure>,
    selected: Option<String>,
}

impl FailuresPane {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one `failures_watch` answer for `device`; how many failures were new. An answer with no
    /// `failures` array adds none.
    pub fn push_watch(&mut self, device: &str, answer: &Value) -> usize {
        let entries = answer.get("failures").and_then(Value::as_array).into_iter().flatten().filter_map(entry_of).collect();
        self.push(device, entries)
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
    }

    pub fn is_empty(&self) -> bool {
        self.failures.is_empty()
    }

    /// What the pane says when there is nothing to list.
    pub fn empty_message(&self) -> Option<&'static str> {
        self.is_empty().then_some("No failures yet. Crashes, ANRs and native crashes from watched devices appear here, grouped.")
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

    /// The `crash_reports` entry of the selected group's newest failure. `None` for an iOS
    /// failure (its report is a host file, not an entry of the call) or no selection.
    pub fn open_report(&self) -> Option<OpenReport> {
        let id = self.selected.as_deref()?;
        let group = self.groups().into_iter().find(|g| g.id == id)?;
        let Report::Android(e) = &group.representative.report else { return None };
        Some(OpenReport {
            device: group.representative.device.clone(),
            bundle_id: e.package.clone(),
            time: e.time.clone(),
            tag: Some(e.tag.clone()),
        })
    }

    /// The pane as text: the empty message, else one line a group (the selection `>`, count,
    /// kind, title, devices, first and last seen), then the selected group's timeline.
    pub fn text(&self) -> String {
        if let Some(m) = self.empty_message() {
            return format!("{m}\n");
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
        Report::Android(e) => e.summary.clone().or_else(|| e.process.clone()),
        Report::Ios(c) => c.process.clone(),
    }
    .unwrap_or_else(|| g.signature.clone())
}

/// One `failures` item of a `failures_watch` answer as an entry. The item's `report` is the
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sim_core::dropbox;

    const FIXTURES: [&str; 4] = [
        include_str!("../../crates/sim-core/testdata/failure-group/mock-failure-group-1.txt"),
        include_str!("../../crates/sim-core/testdata/failure-group/mock-failure-group-2.txt"),
        include_str!("../../crates/sim-core/testdata/failure-group/mock-failure-group-3.txt"),
        include_str!("../../crates/sim-core/testdata/failure-group/mock-failure-group-4.txt"),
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
    fn open_report_names_the_newest_entry() {
        let mut p = two_devices();
        assert_eq!(p.open_report(), None);
        p.select(Some(&p.rows()[0].id.clone()));
        assert_eq!(
            p.open_report(),
            Some(OpenReport {
                device: "emulator-5556".into(),
                bundle_id: Some("com.example.app".into()),
                time: "2026-11-29 10:25:00".into(),
                tag: Some("data_app_crash".into()),
            })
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
        assert!(p.rows().is_empty() && p.timeline(4).is_empty() && p.open_report().is_none());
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
}
