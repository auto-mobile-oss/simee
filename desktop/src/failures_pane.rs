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

use std::collections::HashSet;
use std::fmt::Write as _;

use rune::tok::{Theme, radius, type_};
use rune::{El, Tx, col, el, row, text};
use serde_json::{Value, json};
use sim_core::dropbox::{Entry, Kind};
use sim_core::failure_group::{self, Failure, Group, Report};

use crate::debug::{DebugAction, api};
use crate::sidebar::{PaneId, header};
use crate::{Action, State, icons};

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

/// The call the Open report button makes: the device's reports, the group's app's alone when known.
fn open_call(open: &OpenReport) -> DebugAction {
    let mut params = json!({});
    if let Some(app) = &open.bundle_id {
        params["bundle_id"] = json!(app);
    }
    api("Open report", "crash_reports", params)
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
    if let Some(message) = m.empty_message() {
        return c.child(text(message).key("failures-empty").font(type_::BODY).color(t.text_secondary).wrap());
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
    if let Some(open) = m.open_report() {
        let call = open_call(&open);
        c = c.child(
            row()
                .key("failures-open-report")
                .role("button")
                .label("Open report")
                .help(format!("Read the device's crash reports and take the one filed at {}", open.time))
                .h(28.0)
                .px(10.0)
                .gap(6.0)
                .center_y()
                .radius(radius::SM)
                .fill(t.control_off)
                .hover(t.hover)
                .on_press(move |s: &mut State, _: &mut Tx| s.actions.push(Action::Debug(call.clone())))
                .child(rune::icon(&icons::EXPORT, 15.0).color(t.text))
                .child(text("Open report").font(type_::LABEL).color(t.text)),
        );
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
    fn selecting_a_group_shows_its_timeline_and_occurrences_and_open_report() {
        let mut rt = window(|s| crate::sidebar::scene(s, PaneId::Failures, false, true));
        press(&mut rt, "failures-row-0");
        assert!(rt.state.debug.failures.selected().is_some());
        assert!(info(&rt, "failures-timeline").is_some());
        assert_eq!(texts(&rt, "failures-timeline-text").split(' ').next(), Some("3"));
        assert!(texts(&rt, "failures-occurrence-0").starts_with("2026-12-12 09:30:10"));
        assert!(info(&rt, "failures-occurrence-2").is_some() && info(&rt, "failures-occurrence-3").is_none());
        press(&mut rt, "failures-open-report");
        let call = open_call(&rt.state.debug.failures.open_report().expect("an Android group"));
        assert!(matches!(&call, DebugAction::Api { method: "crash_reports", params, .. } if params["bundle_id"] == "com.example.shop"));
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
