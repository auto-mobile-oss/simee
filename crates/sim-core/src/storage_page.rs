//! A `storage` listing as the desktop's Disk use section shows it (#1495): the bar of where the
//! space goes, the items grouped by kind and sorted by size or last use, how long ago each was
//! used, and what a `reclaim` plan says it removes, in the words the confirmation sheet asks with.
//! The listing and the plan are the API's (`storage`, `reclaim`'s dry run); nothing here decides
//! what may be removed: `reclaim` does, and re-checks it when it runs.

use serde::Deserialize;
use serde_json::Value;

use crate::platform::Platform;
use crate::storage::{Kind, human_bytes};

/// One item of a `storage` listing, the fields the section shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Row {
    #[serde(default)]
    pub platform: Option<Platform>,
    #[serde(default)]
    pub kind: Option<Kind>,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub bytes: Option<u64>,
    #[serde(default)]
    pub last_used_unix: Option<u64>,
    /// No protection holds it: a `reclaim` may select it.
    #[serde(default)]
    pub reclaimable: bool,
    /// Why it can't be reclaimed (running, kept, linked, used by a device...).
    #[serde(default)]
    pub protected: Option<String>,
    #[serde(default)]
    pub kept: bool,
    #[serde(default)]
    pub broken: Option<String>,
}

impl Row {
    /// What a `reclaim {items}` names it by: its path, which no other item shares (two AVD homes
    /// can hold AVDs of one name), else its id.
    pub fn target(&self) -> &str {
        self.path.as_deref().filter(|p| !p.is_empty()).unwrap_or(&self.id)
    }

    /// What the list calls it: its name, else its id.
    pub fn label(&self) -> &str {
        if self.name.is_empty() { &self.id } else { &self.name }
    }
}

/// A listing's items; an item that doesn't read as one is left out.
pub fn rows(listing: &Value) -> Vec<Row> {
    listing["items"].as_array().into_iter().flatten().filter_map(|v| serde_json::from_value(v.clone()).ok()).collect()
}

/// How the list orders each kind's items.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    /// Largest first: where the space is.
    #[default]
    Size,
    /// Least recently used first: what nobody misses.
    LastUsed,
}

/// One kind's items, in the order [`Sort`] says, with their totals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub kind: Kind,
    /// Indexes into the rows.
    pub rows: Vec<usize>,
    pub bytes: u64,
    pub reclaimable_bytes: u64,
}

/// The rows grouped by kind, in [`Kind::ALL`]'s order (only kinds that have items), each sorted
/// by `sort`. Items without a size or a last use go last; ties go by name.
pub fn groups(rows: &[Row], sort: Sort) -> Vec<Group> {
    Kind::ALL
        .into_iter()
        .filter_map(|kind| {
            let mut idx: Vec<usize> = (0..rows.len()).filter(|&i| rows[i].kind == Some(kind)).collect();
            if idx.is_empty() {
                return None;
            }
            idx.sort_by(|&a, &b| {
                let (ra, rb) = (&rows[a], &rows[b]);
                let by = match sort {
                    // `None` sorts first in `Option`'s order, so the key flips it last.
                    Sort::Size => (ra.bytes.is_none(), std::cmp::Reverse(ra.bytes)).cmp(&(rb.bytes.is_none(), std::cmp::Reverse(rb.bytes))),
                    Sort::LastUsed => {
                        (ra.last_used_unix.is_none(), ra.last_used_unix).cmp(&(rb.last_used_unix.is_none(), rb.last_used_unix))
                    }
                };
                by.then_with(|| ra.label().cmp(rb.label()))
            });
            let bytes = idx.iter().filter_map(|&i| rows[i].bytes).sum();
            let reclaimable_bytes = idx.iter().filter(|&&i| rows[i].reclaimable).filter_map(|&i| rows[i].bytes).sum();
            Some(Group { kind, rows: idx, bytes, reclaimable_bytes })
        })
        .collect()
}

/// One part of the bar: a kind's share of everything listed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Segment {
    pub kind: Kind,
    pub bytes: u64,
    /// Of the bar's whole width, 0 to 1.
    pub share: f32,
}

/// The bar of where the space goes: one segment a kind that takes any, in [`Kind::ALL`]'s order.
/// Empty when nothing was measured.
pub fn segments(groups: &[Group]) -> Vec<Segment> {
    let total: u64 = groups.iter().map(|g| g.bytes).sum();
    if total == 0 {
        return Vec::new();
    }
    groups.iter().filter(|g| g.bytes > 0).map(|g| Segment { kind: g.kind, bytes: g.bytes, share: g.bytes as f32 / total as f32 }).collect()
}

/// A kind as the section names it, counted: `1 device`, `3 runtimes`, `2 goldens`.
pub fn kind_count(kind: Kind, count: usize) -> String {
    let (one, many) = match kind {
        Kind::Device => ("device", "devices"),
        Kind::Image => ("system image", "system images"),
        Kind::Runtime => ("runtime", "runtimes"),
        Kind::Snapshot => ("golden", "goldens"),
        Kind::Recording => ("recording", "recordings"),
        Kind::Cache => ("cache", "caches"),
    };
    format!("{count} {}", if count == 1 { one } else { many })
}

/// A kind's heading: `Devices`, `System images`, `Runtimes`, `Goldens`, `Recordings`, `Caches`.
pub fn kind_title(kind: Kind) -> &'static str {
    match kind {
        Kind::Device => "Devices",
        Kind::Image => "System images",
        Kind::Runtime => "Runtimes",
        Kind::Snapshot => "Goldens",
        Kind::Recording => "Recordings",
        Kind::Cache => "Caches",
    }
}

/// How long ago `last` was, at `now` (both unix seconds): `used today`, `used 3 days ago`,
/// `used 5 weeks ago`, `used 4 months ago`; `last use unknown` without one.
pub fn ago(last: Option<u64>, now: u64) -> String {
    let Some(last) = last else { return "last use unknown".into() };
    let days = now.saturating_sub(last) / 86_400;
    let (n, unit) = match days {
        0 => return "used today".into(),
        1..14 => (days, "day"),
        14..70 => (days / 7, "week"),
        _ => (days / 30, "month"),
    };
    format!("used {n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// The most items the confirmation names before it says how many more there are.
pub const NAMED: usize = 6;

/// What a `reclaim` dry run removes, as the confirmation sheet asks it: `Remove 2 devices and 1
/// system image (4.2 GB): lane-1, lane-2, android-35.` then, when something the selection asked
/// for is held back, `3 kept: running, kept.` `None` when it removes nothing.
pub fn plan_summary(plan: &Value) -> Option<String> {
    let selected = plan["selected"].as_array().filter(|s| !s.is_empty())?;
    let mut counts: Vec<(Kind, usize)> = Vec::new();
    for kind in selected.iter().filter_map(|s| serde_json::from_value::<Kind>(s["kind"].clone()).ok()) {
        match counts.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, n)) => *n += 1,
            None => counts.push((kind, 1)),
        }
    }
    counts.sort_by_key(|(k, _)| *k);
    let what: Vec<String> = counts.iter().map(|&(k, n)| kind_count(k, n)).collect();
    let what = match what.as_slice() {
        [] => format!("{} items", selected.len()),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    let bytes = plan["reclaimable_bytes"].as_u64().unwrap_or(0);
    let names: Vec<&str> =
        selected.iter().take(NAMED).filter_map(|s| s["name"].as_str().filter(|n| !n.is_empty()).or_else(|| s["id"].as_str())).collect();
    let more = selected.len().saturating_sub(NAMED);
    let mut line = format!("Remove {what} ({}): {}", human_bytes(bytes), names.join(", "));
    if more > 0 {
        line.push_str(&format!(" and {more} more"));
    }
    line.push('.');
    let kept = plan["kept"].as_array().map(Vec::as_slice).unwrap_or_default();
    if !kept.is_empty() {
        let mut why: Vec<&str> = kept.iter().filter_map(|k| k["why"].as_str()).map(short_why).collect();
        why.sort_unstable();
        why.dedup();
        line.push_str(&format!(" {} kept: {}.", kept.len(), why.join(", ")));
    }
    Some(line)
}

/// A protection's reason, cut at its first clause: `running (emulator-5554)` reads `running`.
fn short_why(why: &str) -> &str {
    why.split([':', '(', ';']).next().unwrap_or(why).trim()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const DAY: u64 = 86_400;

    fn listing() -> Value {
        json!({"items": [
            {"kind": "device", "platform": "android", "id": "lane-1", "name": "lane-1", "path": "/avd/lane-1.avd",
             "bytes": 3_000, "last_used_unix": 100 * DAY, "reclaimable": true, "kept": false},
            {"kind": "device", "platform": "ios", "id": "A1", "name": "iPhone 17", "path": "/devices/A1",
             "bytes": 9_000, "last_used_unix": 130 * DAY, "reclaimable": false, "protected": "running", "kept": false},
            {"kind": "device", "platform": "android", "id": "stub.avd", "name": "", "path": "/avd/stub.avd",
             "bytes": 4, "reclaimable": true, "kept": false, "broken": "empty"},
            {"kind": "runtime", "platform": "ios", "id": "iOS-18-2", "name": "iOS 18.2", "bytes": 7_000,
             "reclaimable": true, "kept": false},
            {"kind": "recording", "id": "r1", "name": "take", "reclaimable": true, "kept": true},
            {"kind": "not-a-kind", "id": "x"}
        ]})
    }

    #[test]
    fn rows_read_a_listing_and_name_an_item_by_its_path() {
        let rows = rows(&listing());
        assert_eq!(rows.len(), 5, "a kind it doesn't know (a newer server's) isn't listed");
        assert_eq!((rows[0].target(), rows[0].label()), ("/avd/lane-1.avd", "lane-1"));
        assert_eq!((rows[2].label(), rows[3].target()), ("stub.avd", "iOS-18-2"), "no name: its id; no path: its id");
        assert!(rows[4].kept);
    }

    #[test]
    fn groups_follow_the_kinds_and_sort_by_size_or_by_last_use() {
        let rows = rows(&listing());
        let g = groups(&rows, Sort::Size);
        assert_eq!(g.iter().map(|g| g.kind).collect::<Vec<_>>(), [Kind::Device, Kind::Runtime, Kind::Recording]);
        assert_eq!(g[0].rows, [1, 0, 2], "largest first");
        assert_eq!((g[0].bytes, g[0].reclaimable_bytes), (12_004, 3_004), "the running device isn't reclaimable");
        let g = groups(&rows, Sort::LastUsed);
        assert_eq!(g[0].rows, [0, 1, 2], "oldest first, never-recorded last");
        // A kind's unsized items go after its sized ones.
        let mut two = rows.clone();
        two[0].bytes = None;
        assert_eq!(groups(&two, Sort::Size)[0].rows, [1, 2, 0]);
    }

    #[test]
    fn the_bar_shares_the_measured_bytes_by_kind() {
        let rows = rows(&listing());
        let s = segments(&groups(&rows, Sort::Size));
        assert_eq!(s.iter().map(|s| (s.kind, s.bytes)).collect::<Vec<_>>(), [(Kind::Device, 12_004), (Kind::Runtime, 7_000)]);
        assert!((s.iter().map(|s| s.share).sum::<f32>() - 1.0).abs() < 1e-6);
        assert!(segments(&groups(&rows[4..5], Sort::Size)).is_empty(), "nothing measured: no bar");
    }

    #[test]
    fn last_use_reads_in_days_weeks_and_months() {
        let now = 200 * DAY;
        assert_eq!(ago(None, now), "last use unknown");
        assert_eq!(ago(Some(now - 60), now), "used today");
        assert_eq!(ago(Some(now - DAY), now), "used 1 day ago");
        assert_eq!(ago(Some(now - 13 * DAY), now), "used 13 days ago");
        assert_eq!(ago(Some(now - 14 * DAY), now), "used 2 weeks ago");
        assert_eq!(ago(Some(now - 100 * DAY), now), "used 3 months ago");
        assert_eq!(ago(Some(now + 5), now), "used today", "a clock ahead of the file reads today");
    }

    #[test]
    fn kinds_are_counted_and_titled() {
        assert_eq!(kind_count(Kind::Device, 1), "1 device");
        assert_eq!(kind_count(Kind::Image, 2), "2 system images");
        assert_eq!(kind_count(Kind::Snapshot, 3), "3 goldens");
        assert_eq!(Kind::ALL.map(kind_title), ["Devices", "System images", "Runtimes", "Goldens", "Recordings", "Caches"]);
    }

    #[test]
    fn a_plan_says_what_goes_how_much_and_what_stays() {
        let selected: Vec<Value> =
            (0..8).map(|i| json!({"kind": "device", "id": format!("lane-{i}"), "name": format!("lane-{i}")})).collect();
        let mut plan = json!({"selected": selected, "reclaimable_bytes": 36_000_000_000u64, "kept": [
            {"id": "a", "why": "running (emulator-5554)"}, {"id": "b", "why": "kept"}, {"id": "c", "why": "running (emulator-5556)"}]});
        plan["selected"].as_array_mut().expect("selected").push(json!({"kind": "runtime", "id": "iOS-18-2", "name": "iOS 18.2"}));
        assert_eq!(
            plan_summary(&plan).as_deref(),
            Some(
                "Remove 8 devices and 1 runtime (36.0 GB): lane-0, lane-1, lane-2, lane-3, lane-4, lane-5 and 3 more. 3 kept: kept, running."
            )
        );
        let one = json!({"selected": [{"kind": "image", "id": "system-images;android-35"}], "reclaimable_bytes": 2_800_000_000u64});
        assert_eq!(plan_summary(&one).as_deref(), Some("Remove 1 system image (2.8 GB): system-images;android-35."));
        assert_eq!(plan_summary(&json!({"selected": [], "kept": [{"why": "kept"}]})), None, "nothing to remove: nothing to ask");
    }
}
