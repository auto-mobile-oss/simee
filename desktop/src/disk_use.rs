//! The Tooling page's Disk use section (#1495): what devices, system images, runtimes, goldens,
//! recordings and caches take on this host, and freeing it.
//!
//! - **Seeing:** `storage` (sizes measured, every platform) is read with the rest of the page,
//!   behind the SDK's reads, with its progress on the page's progress line. The section shows the
//!   total and what of it is reclaimable, a bar of where the space goes by kind, and the items
//!   grouped by kind, sorted by size or by last use. The grouping, sorting and wording are
//!   `sim_core::storage_page`'s.
//! - **Freeing** always previews first: a suggestion (`storage`'s one-click rules) or the checked
//!   items go to `reclaim` as a dry run, and the plan it returns (what goes, what it frees, what is
//!   kept and why) is the confirmation sheet's question. Only its yes runs `reclaim` with
//!   `dry_run: false`, the reviewed `plan_token` and `confirm: true`; a selection that changed
//!   since comes back as a new plan, which is asked again, and nothing ran. `reclaim` decides what
//!   may go: it never selects a running, linked or kept device, or an image or runtime something
//!   uses, and checks again as it runs.
//! - **Keep** marks an item (`storage_mark {keep}`) so no reclaim ever takes it; pressed again, it
//!   clears the mark. Not destructive, so it asks nothing.

use std::collections::BTreeSet;

use rune::tok::{self, Theme, type_};
use rune::{El, col, el, row, text};
use serde_json::{Value, json};
use sim_core::storage::{Kind as ItemKind, human_bytes};
use sim_core::storage_page::{self as page, Row, Sort};

use crate::debug::{icon_button, switch};
use crate::tooling_pane::{Kind, Op, Tooling};
use crate::tools::{Does, Tool};
use crate::{Action, State, icons};

/// What the confirmation says past the plan: what removing means, and that it is final.
pub const CONSEQUENCE: &str = "Devices go with their data; system images and runtimes download again when something needs them. \
     This can't be undone.";

/// The section's state, part of the Tooling pane's.
#[derive(Default)]
pub struct Disk {
    /// `storage`'s last answer.
    pub listing: Option<Value>,
    pub sort: Sort,
    /// The items are listed (folded by default: the total, the bar and the suggestions come first).
    pub open: bool,
    /// Checked items, by [`Row::target`].
    pub selected: BTreeSet<String>,
    /// The `reclaim` parameters of the dry run in flight or on the sheet.
    reviewing: Option<Value>,
    /// The reviewed plan waiting for a yes.
    pub plan: Option<Value>,
    /// A plan came back: the next poll asks.
    pub ask: bool,
    /// Why the last review asks nothing (it removes nothing), or what the last run did.
    pub last: Vec<String>,
}

impl Disk {
    /// The listing's items.
    pub fn rows(&self) -> Vec<Row> {
        self.listing.as_ref().map(page::rows).unwrap_or_default()
    }

    /// Checks or unchecks an item a reclaim may take; others can't be checked.
    pub fn toggle(&mut self, target: &str) {
        if !self.selected.remove(target) && self.rows().iter().any(|r| r.target() == target && r.reclaimable) {
            self.selected.insert(target.to_owned());
        }
    }

    /// The checked items still listed and reclaimable, and their bytes.
    pub fn picked(&self) -> (Vec<String>, u64) {
        let rows = self.rows();
        let picked: Vec<&Row> = rows.iter().filter(|r| r.reclaimable && self.selected.contains(r.target())).collect();
        (picked.iter().map(|r| r.target().to_owned()).collect(), picked.iter().filter_map(|r| r.bytes).sum())
    }

    /// A new listing: checks on items that went or can't be reclaimed any more drop.
    fn listed(&mut self, v: Value) {
        self.listing = Some(v);
        let keep: BTreeSet<String> = self.rows().iter().filter(|r| r.reclaimable).map(|r| r.target().to_owned()).collect();
        self.selected.retain(|t| keep.contains(t));
    }

    /// A dry run's plan: asked about when it removes something, said when it doesn't.
    fn planned(&mut self, v: Value) {
        self.last.clear();
        if page::plan_summary(&v).is_some() {
            self.plan = Some(v);
            self.ask = true;
        } else {
            self.plan = None;
            self.reviewing = None;
            let kept = v["kept"].as_array().map_or(0, Vec::len);
            self.last.push(if kept > 0 {
                format!("Nothing to remove: the {kept} item{} it named are kept (running, kept, linked or in use)", plural(kept))
            } else {
                "Nothing to remove".to_owned()
            });
        }
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

impl Tooling {
    /// Reads what everything takes, measuring sizes.
    pub(crate) fn read_disk(&mut self) {
        self.queue(Kind::Storage, "storage", json!({}));
    }

    /// Previews a removal: `reclaim`'s dry run with `params` (a suggestion's rule, or `items`).
    pub fn review_reclaim(&mut self, params: Value) {
        if self.busy() {
            return;
        }
        self.error = None;
        let mut p = params;
        p["dry_run"] = json!(true);
        self.disk.reviewing = Some(p.clone());
        self.queue(Kind::ReclaimPlan, "reclaim", p);
    }

    /// Previews removing the checked items.
    pub fn review_selected(&mut self) {
        let (items, _) = self.disk.picked();
        if !items.is_empty() {
            self.review_reclaim(json!({"items": items}));
        }
    }

    /// Keeps an item out of every reclaim, or lets it go again.
    pub fn set_kept(&mut self, row: &Row, keep: bool) {
        if self.busy() {
            return;
        }
        self.error = None;
        let mut p = json!({"items": [row.id], "keep": keep});
        if let Some(platform) = row.platform {
            p["platform"] = json!(platform);
        }
        self.queue(Kind::Mark, "storage_mark", p);
    }

    /// The confirmed run: the reviewed plan's parameters, its token, and the yes.
    pub(crate) fn run_reclaim(&mut self) {
        let (Some(mut p), Some(token)) =
            (self.disk.reviewing.clone(), self.disk.plan.as_ref().and_then(|v| v["plan_token"].as_str()).map(str::to_owned))
        else {
            self.error = Some("Review what to remove first".into());
            return;
        };
        p["dry_run"] = json!(false);
        p["plan_token"] = json!(token);
        p["confirm"] = json!(true);
        self.queue(Kind::Reclaim, "reclaim", p);
    }

    /// A finished disk call's answer; returns a status line.
    pub(crate) fn disk_done(&mut self, kind: Kind, v: Value) -> Option<String> {
        match kind {
            Kind::Storage => self.disk.listed(v),
            Kind::ReclaimPlan => self.disk.planned(v),
            Kind::Mark => {
                if self.queued.is_empty() {
                    self.read_disk();
                }
            }
            Kind::Reclaim if v["status"] == "replanned" => {
                // Nothing ran: the new plan is asked about in its place.
                self.disk.last = vec![v["note"].as_str().unwrap_or("What it selects changed: review it again").to_owned()];
                self.disk.plan = Some(v);
                self.disk.ask = true;
                return Some("disk: the selection changed, nothing was removed".into());
            }
            Kind::Reclaim => {
                self.disk.last = result_lines(&v);
                self.disk.plan = None;
                self.disk.reviewing = None;
                self.disk.selected.clear();
                if self.queued.is_empty() {
                    self.read_disk();
                }
                return Some(format!("disk: freed {}", human_bytes(v["freed_bytes"].as_u64().unwrap_or(0))));
            }
            _ => {}
        }
        None
    }
}

/// One line a result: `deleted device lane-1 (3.0 GB)`, or why it didn't go.
fn result_lines(v: &Value) -> Vec<String> {
    v["results"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            let detail = match (r["freed_bytes"].as_u64(), r["reason"].as_str()) {
                (Some(b), _) => format!(" ({})", human_bytes(b)),
                (None, Some(why)) => format!(": {why}"),
                _ => String::new(),
            };
            let kind = r["kind"].as_str().map(|k| format!("{k} ")).unwrap_or_default();
            format!("{} {kind}{}{detail}", r["status"].as_str().unwrap_or("?").replace('_', " "), r["id"].as_str().unwrap_or("?"))
        })
        .collect()
}

/// Asks before the reviewed plan runs: the sheet names what goes and what it frees.
pub fn ask(s: &mut State) {
    s.tooling.disk.ask = false;
    let Some(about) = s.tooling.disk.plan.as_ref().and_then(page::plan_summary) else { return };
    // The sheet puts its own full stop between this and the consequence.
    let mut tool = Tool::new("reclaim", "tooling-reclaim", "Remove").about(about.trim_end_matches('.'));
    tool.does = Does::Act(Action::Tooling(Op::Reclaim));
    (tool.destructive, tool.consequence) = (true, CONSEQUENCE);
    crate::palette::confirm(s, &tool);
}

// ----- view ------------------------------------------------------------------------------------

/// A kind's color in the bar and its legend.
fn color(kind: ItemKind, dark: bool) -> rune::Color {
    tok::accent(ItemKind::ALL.iter().position(|k| *k == kind).unwrap_or(0), dark)
}

fn note(key: String, line: String, t: Theme) -> El {
    text(line).key(key).font(type_::LABEL).color(t.text_secondary).wrap()
}

/// The section, at the top of the Tooling page.
pub fn section(s: &State, t: Theme) -> El {
    let m = &s.tooling;
    let d = &m.disk;
    let idle = !m.busy();
    let mut c = col().key("disk-use").w_full().gap(4.0).child(text("Disk use").key("disk-heading").font(type_::BODY).color(t.text).pt(8.0));
    let Some(listing) = &d.listing else {
        let line = if m.running == Some(Kind::Storage) { "Measuring devices, images and runtimes…" } else { "Not measured yet" };
        return c.child(note("disk-empty".into(), line.into(), t));
    };
    let rows = d.rows();
    let groups = page::groups(&rows, d.sort);
    let (total, reclaimable) = (listing["bytes"].as_u64().unwrap_or(0), listing["reclaimable_bytes"].as_u64().unwrap_or(0));
    c = c.child(
        text(format!("{} on disk, {} of it reclaimable", human_bytes(total), human_bytes(reclaimable)))
            .key("disk-total")
            .font(type_::LABEL)
            .color(t.text),
    );

    // Where the space goes: one segment a kind, then its legend.
    let segments = page::segments(&groups);
    if !segments.is_empty() {
        let mut bar = row().key("disk-bar").w_full().h(10.0).radius(5.0).fill(t.control_off).gap(1.0);
        for seg in &segments {
            bar = bar.child(el().h(10.0).radius(5.0).fill(color(seg.kind, s.dark)).grow(seg.share.max(0.01)));
        }
        // Three to a line, so six kinds take two lines in a narrow pane too.
        let mut legend = col().key("disk-legend").w_full().gap(2.0);
        for line in segments.chunks(3) {
            let mut r = row().w_full().gap(12.0);
            for seg in line {
                r = r.child(
                    row()
                        .key(format!("disk-legend-{}", seg.kind.name()))
                        .gap(4.0)
                        .center_y()
                        .child(el().w(8.0).h(8.0).radius(2.0).fill(color(seg.kind, s.dark)))
                        .child(
                            text(format!("{} {}", page::kind_title(seg.kind), human_bytes(seg.bytes)))
                                .font(type_::LABEL)
                                .color(t.text_secondary),
                        ),
                );
            }
            legend = legend.child(r);
        }
        c = c.child(bar).child(legend);
    }
    c = c.child(note("disk-upper-bound".into(), "Sizes are per item: clones share blocks, so deleting can free less.".into(), t));

    // One click each: a rule `storage` offers, previewed before anything goes.
    let suggestions = listing["suggestions"].as_array().map(Vec::as_slice).unwrap_or_default();
    for (i, sug) in suggestions.iter().enumerate() {
        let rule = sug["rule"].clone();
        let title = sug["title"].as_str().unwrap_or("Remove").to_owned();
        let b = icon_button(format!("disk-suggest-{i}"), &icons::TRASH, &format!("{title}…"), true, t, move |s: &mut State| {
            s.tooling.review_reclaim(rule.clone());
        });
        c = c.child(if idle { b } else { b.disabled(true) });
    }

    let fold = if d.open { "Hide the items".to_owned() } else { format!("Show the {} items", rows.len()) };
    let (picked, bytes) = d.picked();
    let mut tools = row().w_full().gap(8.0).child(icon_button(
        "disk-items",
        if d.open { &icons::CHEVRON_UP } else { &icons::CHEVRON_DOWN },
        &fold,
        true,
        t,
        |s: &mut State| s.tooling.disk.open = !s.tooling.disk.open,
    ));
    let remove = icon_button(
        "disk-remove",
        &icons::TRASH,
        &format!("Remove {} selected ({})…", picked.len(), human_bytes(bytes)),
        true,
        t,
        |s: &mut State| {
            s.tooling.review_selected();
        },
    );
    if !picked.is_empty() {
        tools = tools.child(if idle { remove } else { remove.disabled(true) });
    }
    c = c.child(tools);
    if !d.open {
        return last_lines(c, d, t);
    }
    let (sort_label, next) = match d.sort {
        Sort::Size => ("Sorted by size", Sort::LastUsed),
        Sort::LastUsed => ("Sorted by last use", Sort::Size),
    };
    c = c.child(icon_button("disk-sort", &icons::SORT, sort_label, true, t, move |s: &mut State| s.tooling.disk.sort = next));

    let now = listing["now_unix"].as_u64().unwrap_or(0);
    for g in &groups {
        let k = g.kind.name();
        c = c.child(
            text(format!(
                "{} · {} · {} ({} reclaimable)",
                page::kind_title(g.kind),
                g.rows.len(),
                human_bytes(g.bytes),
                human_bytes(g.reclaimable_bytes)
            ))
            .key(format!("disk-group-{k}"))
            .font(type_::SECTION)
            .color(t.text_secondary)
            .padding(2.0),
        );
        for (n, &i) in g.rows.iter().enumerate() {
            c = c.child(item_row(&rows[i], &format!("{k}-{n}"), d.selected.contains(rows[i].target()), idle, now, t));
        }
    }

    last_lines(c, d, t)
}

/// What the last review or removal said, one line an item.
fn last_lines(mut c: El, d: &Disk, t: Theme) -> El {
    for (i, l) in d.last.iter().enumerate() {
        c = c.child(note(format!("disk-last-{i}"), l.clone(), t));
    }
    c
}

/// One item: its check box (only what a reclaim may take), name, size, last use or why it stays,
/// and its Keep toggle.
fn item_row(r: &Row, key: &str, on: bool, idle: bool, now: u64, t: Theme) -> El {
    let mut detail = vec![r.bytes.map_or_else(|| "size unknown".to_owned(), human_bytes), page::ago(r.last_used_unix, now)];
    if let Some(b) = &r.broken {
        detail.push(format!("broken: {b}"));
    }
    if let Some(why) = r.protected.as_ref().filter(|_| !r.reclaimable) {
        detail.push(why.clone());
    }
    let target = r.target().to_owned();
    let check = if r.reclaimable {
        row()
            .key(format!("disk-check-{key}"))
            .role("checkbox")
            .label(r.label().to_owned())
            // Its state, or UI Automation has no Toggle pattern and reads no "checked" (#2026).
            .checked(on)
            .child(switch(on, t))
            .on_press(move |s: &mut State| s.tooling.disk.toggle(&target))
    } else {
        el().w(28.0)
    };
    let item = r.clone();
    let keep =
        icon_button(format!("disk-keep-{key}"), &icons::LOCK, if r.kept { "Kept" } else { "Keep" }, true, t, move |s: &mut State| {
            s.tooling.set_kept(&item, !item.kept);
        });
    row()
        .key(format!("disk-item-{key}"))
        .w_full()
        .gap(8.0)
        .center_y()
        .py(2.0)
        .child(check)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(text(r.label().to_owned()).font(type_::MONO_CAPTION).color(t.text).truncate())
                .child(text(detail.join(" · ")).key(format!("disk-detail-{key}")).font(type_::LABEL).color(t.text_secondary).wrap()),
        )
        .child(if idle { keep } else { keep.disabled(true) })
}

// ----- scenes ----------------------------------------------------------------------------------

/// The demo's host: a few devices (one running, one kept, lanes not used in weeks, a broken stub),
/// a system image and a runtime nothing uses, a golden, a recording and a cache.
pub fn demo(d: &mut Disk) {
    const DAY: u64 = 86_400;
    let now = 1_796_000_000u64;
    let item = |kind: &str, platform: &str, id: &str, name: &str, bytes: u64, days: Option<u64>, protected: Option<&str>| {
        let mut v = json!({"kind": kind, "platform": platform, "id": id, "name": name, "path": format!("/host/{id}"), "bytes": bytes,
            "reclaimable": protected.is_none(), "kept": protected == Some("kept")});
        if let Some(days) = days {
            v["last_used_unix"] = json!(now - days * DAY);
        }
        if let Some(p) = protected {
            v["protected"] = json!(p);
        }
        v
    };
    let mut items = vec![
        item("device", "ios", "iPhone-17-Pro", "iPhone 17 Pro", 6_400_000_000, Some(0), Some("running")),
        item("device", "android", "Pixel_9", "Pixel 9", 9_100_000_000, Some(2), Some("kept")),
        item("device", "android", "lane-repro-1", "lane-repro-1", 7_300_000_000, Some(38), None),
        item("device", "android", "lane-repro-2", "lane-repro-2", 6_900_000_000, Some(36), None),
        item("device", "ios", "iPad-probe", "iPad probe", 4_200_000_000, Some(21), None),
        item(
            "image",
            "android",
            "system-images;android-36;google_apis;arm64-v8a",
            "Android 36 (google_apis)",
            4_300_000_000,
            Some(2),
            Some("used by 2 devices"),
        ),
        item("image", "android", "system-images;android-33;default;arm64-v8a", "Android 33 (default)", 3_100_000_000, Some(160), None),
        item("runtime", "ios", "com.apple.CoreSimulator.SimRuntime.iOS-18-2", "iOS 18.2", 7_900_000_000, Some(120), None),
        item("snapshot", "android", "golden-36", "golden-36", 2_600_000_000, Some(2), Some("used by 1 device")),
        item("recording", "android", "rec-1", "checkout flow", 410_000_000, Some(5), None),
        item("cache", "android", ".downloads", ".downloads", 1_200_000_000, Some(9), None),
    ];
    let mut stub = item("device", "android", "stub.avd", "stub.avd", 4_096, None, None);
    stub["broken"] = json!("an .avd directory with nothing in it");
    items.push(stub);
    let rows: Vec<Row> = items.iter().filter_map(|v| serde_json::from_value(v.clone()).ok()).collect();
    let bytes: u64 = rows.iter().filter_map(|r| r.bytes).sum();
    let reclaimable: u64 = rows.iter().filter(|r| r.reclaimable).filter_map(|r| r.bytes).sum();
    d.listing = Some(json!({"items": items, "bytes": bytes, "reclaimable_bytes": reclaimable, "now_unix": now, "suggestions": [
        {"title": "Remove 1 broken AVD stubs (4.1 kB)", "rule": {"broken": true}, "count": 1, "bytes": 4_096},
        {"title": "Remove 3 devices not used in 2 weeks (18.4 GB)", "rule": {"unused_days": 14, "kinds": ["device"]}, "count": 3,
         "bytes": 18_400_000_000u64},
        {"title": "Remove 2 images and runtimes no device uses (11.0 GB)", "rule": {"orphaned": true, "kinds": ["image", "runtime"]},
         "count": 2, "bytes": 11_000_000_000u64}]}));
    d.selected.insert("/host/lane-repro-1".into());
}

/// `tooling-disk-items`: the items listed, by size, with a lane device checked.
pub fn items_scene(s: &mut State) {
    crate::sidebar::scene(s, crate::sidebar::PaneId::Tooling, false, true);
    s.tooling.disk.open = true;
}

/// `tooling-disk-confirm`: the sheet before a suggestion runs, with the plan its dry run returned.
pub fn confirm_scene(s: &mut State) {
    crate::sidebar::scene(s, crate::sidebar::PaneId::Tooling, false, true);
    s.tooling.disk.reviewing = Some(json!({"unused_days": 14, "kinds": ["device"], "dry_run": true}));
    s.tooling.disk.planned(json!({"plan_token": "0123456789abcdef", "reclaimable_bytes": 18_400_000_000u64, "selected": [
        {"kind": "device", "id": "lane-repro-1", "name": "lane-repro-1"}, {"kind": "device", "id": "lane-repro-2", "name": "lane-repro-2"},
        {"kind": "device", "id": "iPad-probe", "name": "iPad probe"}],
        "kept": [{"id": "Pixel_9", "why": "kept"}]}));
    ask(s);
}

/// The Tooling pane's disk items and their confirmation.
pub static SCENES: &[crate::Scene] = &[("tooling-disk-confirm", confirm_scene), ("tooling-disk-items", items_scene)];

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::registry::testing::{info, press, window};
    use crate::sidebar::PaneId;

    fn scene(s: &mut State) {
        crate::sidebar::scene(s, PaneId::Tooling, false, true);
    }

    /// The scene with the items listed.
    fn listed(s: &mut State) {
        scene(s);
        s.tooling.disk.open = true;
    }

    fn texts(rt: &rune::Runtime<State>, key: &str) -> String {
        info(rt, key).and_then(|e| e.text).unwrap_or_default()
    }

    /// A button's name.
    fn label(rt: &rune::Runtime<State>, key: &str) -> String {
        info(rt, key).and_then(|e| e.label).unwrap_or_default()
    }

    /// The last queued call: its kind, method and parameters.
    fn queued(rt: &rune::Runtime<State>) -> (Kind, &'static str, Value) {
        let job = rt.state.tooling.queued.last().expect("a queued call");
        (job.kind, job.method, job.params.clone())
    }

    /// The demo's three-device plan, as `reclaim`'s dry run of "not used in 2 weeks" returns it.
    fn plan() -> Value {
        json!({"plan_token": "0123456789abcdef", "reclaimable_bytes": 18_400_000_000u64, "selected": [
            {"kind": "device", "id": "lane-repro-1", "name": "lane-repro-1"},
            {"kind": "device", "id": "lane-repro-2", "name": "lane-repro-2"},
            {"kind": "device", "id": "iPad-probe", "name": "iPad probe"}],
            "kept": [{"id": "Pixel_9", "why": "kept"}]})
    }

    #[test]
    fn the_section_shows_the_total_the_bar_the_suggestions_and_each_kind() {
        let mut rt = window(scene);
        rt.poll = None;
        assert!(texts(&rt, "disk-total").ends_with("reclaimable"), "{}", texts(&rt, "disk-total"));
        for key in ["disk-bar", "disk-legend-device", "disk-legend-runtime", "disk-suggest-1"] {
            assert!(info(&rt, key).is_some(), "{key}");
        }
        assert!(info(&rt, "disk-item-device-0").is_none(), "the items start folded under the summary");
        assert!(label(&rt, "disk-remove").contains("1 selected (7.3 GB)"), "{}", label(&rt, "disk-remove"));
        press(&mut rt, "disk-items");
        assert!(texts(&rt, "disk-group-device").starts_with("Devices · 6 ·"), "{}", texts(&rt, "disk-group-device"));
        // Largest first: the kept Pixel, which can't be checked and says why.
        assert!(info(&rt, "disk-check-device-0").is_none(), "a kept device has no check box");
        assert!(texts(&rt, "disk-detail-device-0").contains("kept"), "{}", texts(&rt, "disk-detail-device-0"));
        assert!(info(&rt, "disk-check-device-1").is_some(), "an unused lane device can be checked");
        assert!(info(&rt, "disk-group-cache").is_some());
    }

    #[test]
    fn sorting_by_last_use_puts_the_longest_unused_first() {
        let mut rt = window(listed);
        rt.poll = None;
        press(&mut rt, "disk-sort");
        assert_eq!(rt.state.tooling.disk.sort, Sort::LastUsed);
        assert!(texts(&rt, "disk-detail-device-0").contains("used 5 weeks ago"), "{}", texts(&rt, "disk-detail-device-0"));
        assert!(texts(&rt, "disk-detail-device-5").contains("last use unknown"), "the stub, with no last use, goes last");
    }

    #[test]
    fn a_suggestion_previews_asks_then_runs_the_reviewed_token() {
        let mut rt = window(scene);
        rt.poll = None;
        press(&mut rt, "disk-suggest-1");
        let (kind, method, params) = queued(&rt);
        assert_eq!((kind, method), (Kind::ReclaimPlan, "reclaim"), "a dry run first");
        assert_eq!(params, json!({"unused_days": 14, "kinds": ["device"], "dry_run": true}));
        rt.state.tooling.queued.clear();
        rt.update(|s, _| {
            let _ = s.tooling.disk_done(Kind::ReclaimPlan, plan());
            if s.tooling.disk.ask {
                ask(s);
            }
        });
        crate::registry::testing::settle(&mut rt);
        assert!(info(&rt, "tool-confirm-sheet").is_some() && rt.state.actions.is_empty(), "asked, not run");
        let body = texts(&rt, "tool-confirm-body");
        assert!(body.contains("Remove 3 devices (18.4 GB): lane-repro-1, lane-repro-2, iPad probe. 1 kept: kept."), "{body}");
        assert!(body.contains("can't be undone"), "{body}");
        press(&mut rt, "tool-confirm-cancel");
        assert!(rt.state.actions.is_empty() && rt.state.tooling.queued.is_empty(), "Cancel runs nothing");
        rt.update(|s, _| ask_again(s));
        crate::registry::testing::settle(&mut rt);
        press(&mut rt, "tool-confirm-yes");
        assert_eq!(rt.state.actions, [Action::Tooling(Op::Reclaim)]);
        rt.state.tooling.perform(Op::Reclaim);
        let (kind, _, p) = queued(&rt);
        assert_eq!(kind, Kind::Reclaim);
        assert_eq!(
            p,
            json!({"unused_days": 14, "kinds": ["device"], "dry_run": false, "plan_token": "0123456789abcdef", "confirm": true}),
            "the reviewed rule, its token and the yes"
        );
    }

    fn ask_again(s: &mut State) {
        s.tooling.disk.ask = true;
        ask(s);
    }

    #[test]
    fn a_selection_that_changed_runs_nothing_and_is_asked_again() {
        let mut rt = window(scene);
        rt.poll = None;
        rt.state.tooling.review_reclaim(json!({"broken": true}));
        let _ = rt.state.tooling.disk_done(Kind::ReclaimPlan, plan());
        let mut changed = plan();
        changed["status"] = json!("replanned");
        changed["plan_token"] = json!("ffff");
        changed["note"] = json!("nothing was deleted: what the rule selects changed");
        let line = rt.state.tooling.disk_done(Kind::Reclaim, changed);
        assert_eq!(line.as_deref(), Some("disk: the selection changed, nothing was removed"));
        let d = &rt.state.tooling.disk;
        assert!(d.ask, "the new plan is the next question");
        assert_eq!(d.plan.as_ref().map(|p| p["plan_token"].clone()), Some(json!("ffff")));
        assert!(rt.state.tooling.queued.iter().all(|j| j.kind != Kind::Storage), "nothing ran, so nothing is measured again");
    }

    #[test]
    fn a_finished_removal_reports_each_item_and_measures_again() {
        let mut rt = window(scene);
        rt.poll = None;
        rt.state.tooling.review_reclaim(json!({"items": ["/host/lane-repro-1"]}));
        rt.state.tooling.queued.clear();
        let _ = rt.state.tooling.disk_done(Kind::ReclaimPlan, plan());
        let done = json!({"done": 1, "freed_bytes": 7_300_000_000u64, "results": [
            {"id": "lane-repro-1", "kind": "device", "status": "deleted", "freed_bytes": 7_300_000_000u64},
            {"id": "iPad-probe", "kind": "device", "status": "failed", "reason": "simctl: busy"}]});
        let line = rt.state.tooling.disk_done(Kind::Reclaim, done);
        assert_eq!(line.as_deref(), Some("disk: freed 7.3 GB"));
        let d = &rt.state.tooling.disk;
        assert_eq!(d.last, ["deleted device lane-repro-1 (7.3 GB)", "failed device iPad-probe: simctl: busy"]);
        assert!(d.selected.is_empty() && d.plan.is_none());
        assert_eq!(queued(&rt).1, "storage", "what is left is measured again");
    }

    #[test]
    fn a_plan_that_removes_nothing_asks_nothing_and_says_why() {
        let mut rt = window(scene);
        rt.poll = None;
        let _ = rt.state.tooling.disk_done(Kind::ReclaimPlan, json!({"selected": [], "kept": [{"id": "Pixel_9", "why": "kept"}]}));
        let d = &rt.state.tooling.disk;
        assert!(!d.ask && d.plan.is_none());
        assert_eq!(d.last, ["Nothing to remove: the 1 item it named are kept (running, kept, linked or in use)"]);
    }

    #[test]
    fn only_reclaimable_items_check_and_removing_them_previews_by_path() {
        let mut rt = window(scene);
        rt.poll = None;
        let d = &mut rt.state.tooling.disk;
        d.toggle("/host/iPhone-17-Pro");
        assert!(!d.selected.contains("/host/iPhone-17-Pro"), "a running device can't be checked");
        d.toggle("/host/lane-repro-2");
        assert_eq!(d.picked(), (vec!["/host/lane-repro-1".to_owned(), "/host/lane-repro-2".to_owned()], 14_200_000_000));
        press(&mut rt, "disk-remove");
        let (kind, _, p) = queued(&rt);
        assert_eq!((kind, p), (Kind::ReclaimPlan, json!({"items": ["/host/lane-repro-1", "/host/lane-repro-2"], "dry_run": true})));
        assert!(info(&rt, "tool-confirm-sheet").is_none(), "nothing is asked before the plan is back");
    }

    #[test]
    fn keep_marks_the_item_and_asks_nothing() {
        let mut rt = window(listed);
        rt.poll = None;
        press(&mut rt, "disk-keep-device-1");
        let (kind, method, p) = queued(&rt);
        assert_eq!((kind, method), (Kind::Mark, "storage_mark"));
        assert_eq!(p, json!({"items": ["lane-repro-1"], "keep": true, "platform": "android"}));
        assert!(info(&rt, "tool-confirm-sheet").is_none());
        rt.state.tooling.queued.clear();
        let _ = rt.state.tooling.disk_done(Kind::Mark, json!({"changed": true}));
        assert_eq!(queued(&rt).1, "storage", "the listing is read again with the mark");
    }

    #[test]
    fn opening_the_page_measures_disk_use_after_the_sdk() {
        let mut m = Tooling::default();
        m.refresh();
        let methods: Vec<&str> = m.queued.iter().map(|j| j.method).collect();
        assert_eq!(methods.last(), Some(&"storage"), "{methods:?}");
        assert_eq!(m.queued.last().map(|j| j.params.clone()), Some(json!({})), "every platform, sizes measured");
    }
}
