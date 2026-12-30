//! `storage` and `reclaim` (#1495): what devices, system images, runtimes, goldens, recordings and
//! caches take on disk, as one list, and which of them a cleanup rule selects. Pure: `sim-api`
//! reads the host (`tooling_inventory`'s items, links, recordings, AVD directories) and does the
//! deleting; this module turns what it read into [`Item`]s and judges them.
//!
//! The one rule above every other: a selection never includes a device that is running (or whose
//! state is unknown), anything marked kept, a device in a link, or an image or runtime something
//! uses. Those are reported as `kept`, with the reason, never silently dropped.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::platform::Platform;

/// What an item is, as a person sorts disk use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// An AVD or a simulator, with everything on it (and the stubs a failed create leaves).
    Device,
    /// An Android system image.
    Image,
    /// An Apple simulator runtime.
    Runtime,
    /// A golden: the booted, saved base simee clones AVDs from.
    Snapshot,
    /// A device recording (`record_start`).
    Recording,
    /// What simee or the SDK rebuild or fetch again: renderer revisions, `.downloads`, and
    /// CoreSimulator's per-device temp and log directories (#2748).
    Cache,
}

impl Kind {
    pub const ALL: [Kind; 6] = [Kind::Device, Kind::Image, Kind::Runtime, Kind::Snapshot, Kind::Recording, Kind::Cache];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Device => "device",
            Kind::Image => "image",
            Kind::Runtime => "runtime",
            Kind::Snapshot => "snapshot",
            Kind::Recording => "recording",
            Kind::Cache => "cache",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.name() == s)
    }
}

/// One thing on disk.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Item {
    pub platform: Option<Platform>,
    pub kind: Option<Kind>,
    /// What `tooling_inventory` calls it (`avd`, `sim_device`, `orphan_avd_dir`, `system_image`,
    /// `sim_runtime`, `golden`, `renderer`, `downloads`), or `dangling_ini`, `recording`.
    pub source: String,
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Allocated bytes (`st_blocks`): see [`UPPER_BOUND_NOTE`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// What deleting only this item frees: [`Item::bytes`] less the blocks APFS clones share with
    /// another file (a compressed file counts its allocated bytes). Absent where it isn't told
    /// (not macOS or not APFS, a runtime, unmeasured): the item's `bytes` stand.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub private_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_unix: Option<u64>,
    /// `inventory` (the tool's own record: simctl's `lastBootedAt`, the AVD's files), `simee` (a
    /// later boot simee recorded) or `mtime` (the directory's modification time, when neither has
    /// one).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_from: Option<String>,
    /// `None`: it can't be told (a stock emulator nothing accounts for, an unreadable process list).
    pub in_use: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub in_use_by: Vec<String>,
    /// A device's runtime or system image, a golden's image.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<String>,
    /// Whether [`Item::depends_on`] is installed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depends_on_installed: Option<bool>,
    /// What uses an image or runtime (`avd:pixel`, `sim_device:<udid>`, `golden:<id>`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub used_by: Vec<String>,
    /// The links a device is in.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub linked: Vec<String>,
    pub kept: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// Why it is a broken stub (an AVD directory with no config or image, a `.ini` pointing at nothing).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broken: Option<String>,
    /// An AVD's home or a simulator's device set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
}

impl Item {
    /// What deleting this item frees now: [`Item::private_bytes`] where known, else its `bytes`.
    pub fn freed_bytes(&self) -> u64 {
        self.private_bytes.or(self.bytes).unwrap_or(0)
    }
}

/// `bytes` is what each item allocates on its own volume, counted per item: APFS clones (an AVD
/// cloned from a golden, a simulator cloned from another) share blocks, so their sum is an upper
/// bound of what deleting frees. `private_bytes` is what deleting that item alone frees; a family
/// of clones all share the same blocks, so it sums to a lower bound for deleting them together.
pub const UPPER_BOUND_NOTE: &str = "bytes are allocated bytes per item; APFS clones (AVDs cloned from a golden, simulators cloned from \
     another) share blocks, so totals of bytes are an upper bound of what deleting frees. private_bytes (macOS) is what deleting \
     that item alone frees, so its total is a lower bound for deleting clones together";

/// The `source` of an emulator snapshot inside an AVD (`<avd>/snapshots/<name>`). Its `bytes` are
/// already in its AVD's, so [`totals`] counts them apart under this key, and a rule never selects
/// one: only a named item does (#1495, owner decision 2026-12-07).
pub const AVD_SNAPSHOT: &str = "avd_snapshot";

/// The id of the snapshot `name` of the AVD `avd`.
pub fn avd_snapshot_id(avd: &str, name: &str) -> String {
    format!("{avd}/{name}")
}

/// What `sim-api` read beside the inventory, keyed so [`from_inventory`] can attach it.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// Broken stubs by path, with the reason ([`broken_avd_dir`]).
    pub broken: BTreeMap<String, String>,
    /// Each device id's links.
    pub links: BTreeMap<String, Vec<String>>,
    /// An AVD's `simee.created_by` (its `config.ini`), by AVD name.
    pub created_by: BTreeMap<String, String>,
    /// Modification times by path, for items the inventory gives no last use.
    pub mtimes: BTreeMap<String, u64>,
    /// When simee last booted each device ([`booted_key`]): a last use the tools' own records
    /// often lack (simctl's `lastBootedAt` reads never for most devices).
    pub booted: BTreeMap<String, u64>,
    pub marks: Marks,
}

/// A device's key in [`Facts::booted`] and `<state dir>/storage/booted.json`: its platform and
/// id (`android:pixel_9`, `ios:<udid>`), so an AVD named like a UDID stays apart.
pub fn booted_key(platform: Platform, id: &str) -> String {
    format!("{}:{id}", platform.as_str())
}

/// The most devices `booted.json` remembers; the longest-unbooted go first.
pub const BOOTED_MAX: usize = 2000;

/// `booted.json`'s text read back: device key to unix seconds.
pub fn parse_booted(text: &str) -> Result<BTreeMap<String, u64>, String> {
    serde_json::from_str(text).map_err(|e| format!("the boot record doesn't parse: {e}"))
}

/// `booted` with `keys` booted at `now`, then cut to [`BOOTED_MAX`] by dropping the oldest.
pub fn note_booted(booted: &mut BTreeMap<String, u64>, keys: &[String], now: u64) {
    for k in keys {
        booted.insert(k.clone(), now);
    }
    while booted.len() > BOOTED_MAX {
        let Some(oldest) = booted.iter().min_by_key(|(k, t)| (**t, (*k).clone())).map(|(k, _)| k.clone()) else { break };
        booted.remove(&oldest);
    }
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(|s| s.as_str().map(str::to_owned)).collect()
}

/// Where an inventory kind goes, or `None` for the tools themselves (Xcode, platform-tools, the
/// SDK's emulator, ffmpeg), which storage doesn't offer.
fn kind_of(source: &str) -> Option<(Kind, Platform)> {
    Some(match source {
        "avd" | "orphan_avd_dir" => (Kind::Device, Platform::Android),
        "sim_device" => (Kind::Device, Platform::Ios),
        "system_image" => (Kind::Image, Platform::Android),
        "sim_runtime" => (Kind::Runtime, Platform::Ios),
        "golden" => (Kind::Snapshot, Platform::Android),
        "ios_golden" => (Kind::Snapshot, Platform::Ios),
        "renderer" | "downloads" => (Kind::Cache, Platform::Android),
        _ => return None,
    })
}

/// The storage items of `tooling_inventory`'s result: its Android `items`, and the Apple half's
/// (`apple`, or the result itself when it is the Apple one). Sorted largest first.
pub fn from_inventory(inventory: &Value, facts: &Facts) -> Vec<Item> {
    let mut raw: Vec<&Value> = Vec::new();
    for half in [Some(inventory), inventory.get("apple")].into_iter().flatten() {
        raw.extend(half.get("items").and_then(Value::as_array).into_iter().flatten());
    }
    let installed: BTreeSet<String> =
        raw.iter().filter(|i| matches!(i["kind"].as_str(), Some("system_image" | "sim_runtime"))).filter_map(|i| text(i, "id")).collect();
    let mut items: Vec<Item> = raw.into_iter().filter_map(|i| item_of(i, &installed, facts)).collect();
    apply_marks(&mut items, &facts.marks);
    sort(&mut items);
    items
}

fn item_of(i: &Value, installed: &BTreeSet<String>, facts: &Facts) -> Option<Item> {
    let source = text(i, "kind")?;
    let (kind, platform) = kind_of(&source)?;
    let id = text(i, "id")?;
    let path = text(i, "path");
    let depends_on = match source.as_str() {
        "avd" | "golden" => text(i, "image"),
        "sim_device" | "ios_golden" => text(i, "runtime"),
        _ => None,
    };
    // An AVD says whether its image is installed (`image_installed`, resolved the way it boots: an
    // image outside the scanned SDK counts); when it can't say, it is unknown, never orphaned.
    let depends_on_installed = match source.as_str() {
        "avd" => i["image_installed"].as_bool(),
        "golden" => i["image_installed"].as_bool().or_else(|| depends_on.as_ref().map(|d| installed.contains(d))),
        "sim_device" | "ios_golden" => i["runtime_installed"].as_bool().or_else(|| depends_on.as_ref().map(|d| installed.contains(d))),
        _ => None,
    };
    let used_by = i["referenced_by"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| Some(format!("{}:{}", text(r, "kind")?, text(r, "id")?)))
        .collect();
    let mut last_used_unix = i["last_used_unix"].as_u64();
    let mut last_used_from = last_used_unix.map(|_| "inventory".to_owned());
    if last_used_unix.is_none()
        && let Some(t) = path.as_ref().and_then(|p| facts.mtimes.get(p))
    {
        (last_used_unix, last_used_from) = (Some(*t), Some("mtime".to_owned()));
    }
    // A boot simee saw later than the tool's record (or the directory's time) is the last use.
    if let Some(&t) = facts.booted.get(&booted_key(platform, &id))
        && last_used_unix.is_none_or(|l| t > l)
    {
        (last_used_unix, last_used_from) = (Some(t), Some("simee".to_owned()));
    }
    let broken = path.as_ref().and_then(|p| facts.broken.get(p)).cloned();
    Some(Item {
        platform: Some(platform),
        kind: Some(kind),
        name: text(i, "name").unwrap_or_else(|| short_name(&id)),
        linked: facts.links.get(&id).cloned().unwrap_or_default(),
        kept: false,
        created_by: facts.created_by.get(&id).cloned(),
        home: text(i, "home").or_else(|| text(i, "set")),
        in_use: i["in_use"].as_bool(),
        in_use_by: strings(i, "in_use_by"),
        bytes: i["bytes"].as_u64(),
        private_bytes: None,
        source,
        id,
        path,
        last_used_unix,
        last_used_from,
        depends_on,
        depends_on_installed,
        used_by,
        broken,
    })
}

/// A readable name for an id with no name of its own: a runtime without its CoreSimulator prefix
/// (`iOS-27-2`), a system image without `system-images;` (`android-36;google_apis;arm64-v8a`).
fn short_name(id: &str) -> String {
    id.strip_prefix("com.apple.CoreSimulator.SimRuntime.").or_else(|| id.strip_prefix("system-images;")).unwrap_or(id).to_owned()
}

/// Largest first; equal sizes by kind, then id.
pub fn sort(items: &mut [Item]) {
    items.sort_by(|a, b| b.bytes.unwrap_or(0).cmp(&a.bytes.unwrap_or(0)).then(a.kind.cmp(&b.kind)).then(a.id.cmp(&b.id)));
}

/// Why a cleanup must leave `item` alone, or `None` when it may go.
pub fn protection(item: &Item) -> Option<String> {
    if item.kept {
        return Some("kept: marked with storage_mark {keep: true}".into());
    }
    match item.in_use {
        Some(true) if item.in_use_by.is_empty() => return Some("in use".into()),
        Some(true) => return Some(format!("in use by {}", item.in_use_by.join(", "))),
        None => return Some("whether it is in use can't be told (an emulator nothing accounts for may be running)".into()),
        Some(false) => {}
    }
    if !item.linked.is_empty() {
        return Some(format!("in the link {}: unlink it first", item.linked.join(", ")));
    }
    if !item.used_by.is_empty() {
        let n = item.used_by.len();
        let first: Vec<&str> = item.used_by.iter().take(3).map(String::as_str).collect();
        let more = if n > 3 { format!(" and {} more", n - 3) } else { String::new() };
        return Some(format!("used by {}{more}", first.join(", ")));
    }
    if item.source == "orphan_avd_dir" && item.broken.is_none() {
        return Some(
            "an AVD directory no .ini points at that still has a config or a disk image: `simee tooling clean --device <path>` removes it"
                .into(),
        );
    }
    None
}

/// What a reclaim selects by: named items, or rules (all those given must hold). Its JSON is
/// `reclaim`'s rule parameters, by these names only: a suggestion's `rule` is this type, and
/// `reclaim` refuses a key outside [`Rule::KEYS`], so a rule read back selects what it said.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// Ids or paths; with no other rule, exactly these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<String>,
    /// Last used at least this many days ago (an item with no last use never matches).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unused_days: Option<u64>,
    /// An image or runtime nothing uses, or a device or golden whose image or runtime is gone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub orphaned: bool,
    /// A broken stub.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub broken: bool,
    /// Created by this (`test`, `lane`, ...): an AVD's `simee.created_by` or a mark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// Only these kinds (empty: all).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<Kind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<Platform>,
    /// Trim instead of delete (#2751): the shut-down iOS simulators selected lose their
    /// regenerable data ([`crate::device_trim`]) and stay. Alone, it selects every one of them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trim: bool,
    /// Share instead of delete (#2750): files of the shut-down iOS simulators selected that are
    /// identical to another's of the same runtime become APFS clones of one copy
    /// ([`crate::device_dedupe`]), and the devices stay. Alone, it selects every one of them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dedupe: bool,
}

impl Rule {
    /// The rule's keys, as its JSON names them: the only rule parameters `reclaim` takes.
    pub const KEYS: [&'static str; 9] = ["items", "unused_days", "orphaned", "broken", "created_by", "kinds", "platform", "trim", "dedupe"];

    /// Whether it selects anything at all: named items or one rule.
    pub fn names_something(&self) -> bool {
        !self.items.is_empty()
            || self.unused_days.is_some()
            || self.orphaned
            || self.broken
            || self.created_by.is_some()
            || self.trim
            || self.dedupe
    }

    /// A canonical line naming the rule, for the plan token.
    pub fn canonical(&self) -> String {
        let mut items = self.items.clone();
        items.sort();
        let kinds: Vec<&str> = self.kinds.iter().map(|k| k.name()).collect();
        let trim = if self.trim { ";trim" } else { "" };
        let dedupe = if self.dedupe { ";dedupe" } else { "" };
        format!(
            "items={};unused_days={:?};orphaned={};broken={};created_by={:?};kinds={};platform={:?}{trim}{dedupe}",
            items.join(","),
            self.unused_days,
            self.orphaned,
            self.broken,
            self.created_by,
            kinds.join(","),
            self.platform.map(Platform::as_str)
        )
    }
}

/// Whether `item` meets `rule` (protection aside).
pub fn matches(item: &Item, rule: &Rule, now_unix: u64) -> bool {
    if rule.platform.is_some_and(|p| item.platform != Some(p)) {
        return false;
    }
    // An emulator snapshot is only ever removed by a person's explicit choice, never by a rule.
    if item.source == AVD_SNAPSHOT && rule.items.is_empty() {
        return false;
    }
    // A trim takes data off a simulator and keeps it, and a dedupe shares a simulator's files and
    // keeps it: nothing else is trimmed or deduped (#2751, #2750).
    if (rule.trim || rule.dedupe) && !is_trimmable(item) {
        return false;
    }
    if !rule.kinds.is_empty() && !item.kind.is_some_and(|k| rule.kinds.contains(&k)) {
        return false;
    }
    if !rule.items.is_empty() && !rule.items.iter().any(|n| *n == item.id || item.path.as_deref() == Some(n.as_str())) {
        return false;
    }
    if let Some(days) = rule.unused_days {
        // A broken stub is never "used": `broken` selects it, so a rule about use leaves it out.
        if item.broken.is_some() && !rule.broken {
            return false;
        }
        let Some(t) = item.last_used_unix else { return false };
        if now_unix.saturating_sub(t) < days.saturating_mul(86_400) {
            return false;
        }
    }
    if rule.orphaned {
        let orphan = match item.kind {
            Some(Kind::Image | Kind::Runtime) => item.used_by.is_empty(),
            Some(Kind::Device | Kind::Snapshot) => item.depends_on_installed == Some(false),
            // A per-device temp or log directory (#2748): its device is in no set, nothing runs it
            // (`in_use` false: sim-api read both) and its newest file is a day old.
            Some(Kind::Cache) if crate::coresim_leftovers::Place::from_source(&item.source).is_some() => {
                item.in_use == Some(false) && item.last_used_unix.is_some_and(|t| crate::coresim_leftovers::is_old(t, now_unix))
            }
            _ => false,
        };
        if !orphan {
            return false;
        }
    }
    if rule.broken && item.broken.is_none() {
        return false;
    }
    if rule.created_by.as_ref().is_some_and(|c| item.created_by.as_ref() != Some(c)) {
        return false;
    }
    true
}

/// What a rule selects among `items`: indexes of those that go, and of those it matched but must
/// keep, with why.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub selected: Vec<usize>,
    pub kept: Vec<(usize, String)>,
}

pub fn select(items: &[Item], rule: &Rule, now_unix: u64) -> Selection {
    let mut out = Selection::default();
    if !rule.names_something() {
        return out;
    }
    for (i, item) in items.iter().enumerate().filter(|(_, item)| matches(item, rule, now_unix)) {
        match protection(item) {
            Some(why) => out.kept.push((i, why)),
            None => out.selected.push(i),
        }
    }
    out
}

/// Named items no item answers to: a typo or something already gone.
pub fn unknown_names<'a>(items: &[Item], rule: &'a Rule) -> Vec<&'a str> {
    rule.items.iter().filter(|n| !items.iter().any(|i| i.id == **n || i.path.as_deref() == Some(n.as_str()))).map(String::as_str).collect()
}

/// How a selected item is removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// The `delete` method: an AVD or a simulator, unlinked and refused while running.
    Delete,
    /// Removing a broken stub directory or a dangling `.ini`.
    RemoveStub,
    /// `recording_delete`.
    RecordingDelete,
    /// Removing a CoreSimulator per-device temp or log directory whose device is gone, after
    /// checking again that it is one (#2748).
    RemoveLeftover,
    /// Removing one emulator snapshot directory of an AVD that isn't running.
    DeleteSnapshot,
    /// `tooling_cleanup`'s plan, limited to this item (images, runtimes, goldens, caches): its own
    /// checks (pins, the lock file, Xcode's pairings) still apply.
    ToolingCleanup,
    /// Removing a shut-down simulator's regenerable data and keeping the device, after checking
    /// again that it is shut down (#2751, [`crate::device_trim`]).
    Trim,
    /// Replacing a shut-down simulator's files that are identical to another's with clones of one
    /// copy and keeping the device, after checking again that it and its sources are shut down
    /// (#2750, [`crate::device_dedupe`]).
    Dedupe,
}

/// Whether a trim may select `item`: an iOS simulator (not a golden, not a stub).
pub fn is_trimmable(item: &Item) -> bool {
    item.source == "sim_device" && item.platform == Some(Platform::Ios) && item.broken.is_none()
}

/// How `rule` removes a selected `item`: [`Action::Trim`] for a trim, [`Action::Dedupe`] for a
/// dedupe, else [`action`].
pub fn action_for(item: &Item, rule: &Rule) -> Action {
    if rule.trim && is_trimmable(item) {
        Action::Trim
    } else if rule.dedupe && is_trimmable(item) {
        Action::Dedupe
    } else {
        action(item)
    }
}

pub fn action(item: &Item) -> Action {
    match item.source.as_str() {
        _ if item.broken.is_some() => Action::RemoveStub,
        "avd" | "sim_device" => Action::Delete,
        "recording" => Action::RecordingDelete,
        "coresim_tmp" | "coresim_log" => Action::RemoveLeftover,
        AVD_SNAPSHOT => Action::DeleteSnapshot,
        _ => Action::ToolingCleanup,
    }
}

/// The token of a reclaim plan: 16 hex digits of the SHA-256 of the rule and of what each selected
/// item is and where it is (not its size or last use, which drift). A run with a token that a fresh
/// selection doesn't hash to deletes nothing.
pub fn token(rule: &Rule, selected: &[&Item]) -> String {
    token_with(rule, selected, &[])
}

/// [`token`], also over `extra` lines: what a trim plan removes from each device (#2751), so a run
/// whose device would lose other pieces than the plan showed deletes nothing.
pub fn token_with(rule: &Rule, selected: &[&Item], extra: &[String]) -> String {
    let mut lines: Vec<String> =
        selected.iter().map(|i| format!("{}\t{}\t{}", i.source, i.id, i.path.as_deref().unwrap_or_default())).collect();
    lines.extend(extra.iter().cloned());
    lines.sort();
    let mut h = Sha256::new();
    h.update(rule.canonical().as_bytes());
    for l in lines {
        h.update(b"\n");
        h.update(l.as_bytes());
    }
    h.finalize().iter().take(8).fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Count and bytes of one kind: all of it, and what no protection holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Total {
    pub count: u64,
    pub bytes: u64,
    /// The items' [`Item::freed_bytes`]: their `private_bytes` where known, else their `bytes`.
    pub private_bytes: u64,
    pub reclaimable_bytes: u64,
}

/// Totals by kind name, and `avd_snapshot` apart: those bytes are inside their AVDs' already, so a
/// sum over every key counts them twice (leave that key out of a grand total).
pub fn totals(items: &[Item]) -> BTreeMap<&'static str, Total> {
    let mut out: BTreeMap<&'static str, Total> = BTreeMap::new();
    for item in items {
        let Some(kind) = item.kind else { continue };
        let t = out.entry(if item.source == AVD_SNAPSHOT { AVD_SNAPSHOT } else { kind.name() }).or_default();
        let b = item.bytes.unwrap_or(0);
        t.count += 1;
        t.bytes += b;
        t.private_bytes += item.freed_bytes();
        if protection(item).is_none() {
            t.reclaimable_bytes += item.freed_bytes();
        }
    }
    out
}

/// One suggestion a front end can offer in one click: a rule, what it selects and frees. `rule` is
/// what `count` and `bytes` were selected by, so passed to `reclaim` it selects the same.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Suggestion {
    pub title: String,
    pub rule: Rule,
    pub count: usize,
    pub bytes: u64,
}

/// The suggestions worth offering for `items`: broken stubs, devices unused for 14 days, images and
/// runtimes nothing uses, devices whose runtime or image is gone. Only those that select something.
pub fn suggestions(items: &[Item], now_unix: u64) -> Vec<Suggestion> {
    let candidates = [
        ("broken AVD stubs", Rule { broken: true, ..Rule::default() }),
        ("devices not used in 2 weeks", Rule { unused_days: Some(14), kinds: vec![Kind::Device], ..Rule::default() }),
        ("images and runtimes no device uses", Rule { orphaned: true, kinds: vec![Kind::Image, Kind::Runtime], ..Rule::default() }),
        ("devices whose runtime or image is gone", Rule { orphaned: true, kinds: vec![Kind::Device], ..Rule::default() }),
        (
            "CoreSimulator temp and log directories of devices that are gone",
            Rule { orphaned: true, kinds: vec![Kind::Cache], platform: Some(Platform::Ios), ..Rule::default() },
        ),
    ];
    candidates
        .into_iter()
        .filter_map(|(what, rule)| {
            let s = select(items, &rule, now_unix);
            let bytes: u64 = s.selected.iter().map(|&i| items[i].bytes.unwrap_or(0)).sum();
            // A listing without sizes (`storage {sizes: false}`) doesn't claim it frees nothing.
            let sized = s.selected.iter().any(|&i| items[i].bytes.is_some());
            (!s.selected.is_empty()).then(|| Suggestion {
                title: if sized {
                    format!("Remove {} {what} ({})", s.selected.len(), human_bytes(bytes))
                } else {
                    format!("Remove {} {what}", s.selected.len())
                },
                rule,
                count: s.selected.len(),
                bytes,
            })
        })
        .collect()
}

/// Bytes in decimal units, as Finder prints them.
pub fn human_bytes(b: u64) -> String {
    match b {
        b if b >= 1_000_000_000 => format!("{:.1} GB", b as f64 / 1e9),
        b if b >= 1_000_000 => format!("{:.1} MB", b as f64 / 1e6),
        b if b >= 1_000 => format!("{:.1} kB", b as f64 / 1e3),
        b => format!("{b} B"),
    }
}

/// A person's marks on items: kept (never reclaimed) and who created them. Kept in
/// `<state dir>/storage/marks.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marks {
    #[serde(default)]
    pub items: BTreeMap<String, Mark>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub kept: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
}

impl Marks {
    /// Reads a marks file's text. One that doesn't parse is an error, so nobody overwrites it.
    pub fn parse(text: &str) -> Result<Marks, String> {
        if text.trim().is_empty() {
            return Ok(Marks::default());
        }
        serde_json::from_str(text).map_err(|e| format!("the storage marks don't parse: {e}"))
    }

    pub fn to_text(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default() + "\n"
    }

    /// Sets `keep` and `created_by` (`Some("")` clears it) on each id; returns whether anything changed.
    pub fn set(&mut self, ids: &[String], keep: Option<bool>, created_by: Option<&str>) -> bool {
        let before = self.clone();
        for id in ids {
            let m = self.items.entry(id.clone()).or_default();
            if let Some(k) = keep {
                m.kept = k;
            }
            match created_by {
                Some("") => m.created_by = None,
                Some(c) => m.created_by = Some(c.to_owned()),
                None => {}
            }
            if *m == Mark::default() {
                self.items.remove(id);
            }
        }
        *self != before
    }
}

/// Whether `tag` is a usable `created_by`: lowercase letters, digits, `-` and `_`, at most 32.
pub fn valid_tag(tag: &str) -> bool {
    !tag.is_empty() && tag.len() <= 32 && tag.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// The `config.ini` key an AVD's creator is recorded under.
pub const CREATED_BY_KEY: &str = "simee.created_by";

/// An AVD config's `simee.created_by`.
pub fn created_by_of_config(config: &str) -> Option<String> {
    config.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == CREATED_BY_KEY).then(|| v.trim().to_owned()).filter(|v| valid_tag(v))
    })
}

/// One entry under an `.avd` directory, as far as being a stub goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AvdEntry {
    Dir,
    File {
        size: u64,
    },
    /// A symlink, a socket, anything else: never part of a stub.
    Other,
}

/// What an `.avd` directory holds: every entry under it, by its path relative to the directory
/// (`/` between parts), as far as the walk went.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AvdDirFacts {
    pub entries: Vec<(String, AvdEntry)>,
    /// The walk stopped early (too many entries, or one couldn't be read): never a stub.
    pub incomplete: bool,
}

/// The most entries a stub may have: past this a directory is somebody's, whatever it holds.
pub const STUB_MAX_ENTRIES: usize = 64;

/// Whether `name` is a file a stub may hold: a lock or a temp file the emulator or a failed create
/// leaves (empty ones only: see [`broken_avd_dir`]).
fn lock_or_temp(name: &str) -> bool {
    name.ends_with(".lock") || name.ends_with(".tmp") || name.ends_with(".temp")
}

/// Why an `.avd` directory is a broken stub, or `None` when it may hold something of value. A stub is
/// empty, or holds nothing but empty directories and empty lock or temp files. Anything under a
/// `snapshots/` or `data/` directory, any other file, any file with a byte in it, and any link mean
/// it isn't one (`broken` never removes it; `simee tooling clean --device <path>` can).
pub fn broken_avd_dir(f: &AvdDirFacts) -> Option<String> {
    if f.incomplete || f.entries.len() > STUB_MAX_ENTRIES {
        return None;
    }
    let stub = f.entries.iter().all(|(rel, e)| {
        let top = rel.split('/').next().unwrap_or_default();
        if top == "snapshots" || top == "data" {
            return false;
        }
        match e {
            AvdEntry::Dir => true,
            AvdEntry::File { size: 0 } => rel.rsplit('/').next().is_some_and(lock_or_temp),
            _ => false,
        }
    });
    stub.then(|| "nothing in it but empty directories and empty lock files: a stub a failed create or delete left".to_owned())
}

/// The `key=value` lines of an SDK `.ini`, read the way `emu_avd` reads them: trimmed, `#` and `;`
/// comments skipped, later keys win.
fn ini_values(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with(';'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect()
}

/// The directory AVD `name`'s `<name>.ini` resolves to, the one rule every tool boots by
/// (`emu_avd::Env::content_dir` calls this): `path=` when it is a directory, else `path.rel=`
/// (relative to the directory holding the AVD home, as the stock emulator writes it:
/// `avd/<name>.avd`), else `<home>/<name>.avd`.
pub fn avd_content_dir(path: Option<&str>, path_rel: Option<&str>, home: &Path, name: &str, is_dir: &dyn Fn(&Path) -> bool) -> PathBuf {
    path.map(PathBuf::from)
        .filter(|p| is_dir(p))
        .or_else(|| path_rel.map(|r| home.parent().unwrap_or(home).join(r)))
        .unwrap_or_else(|| home.join(format!("{name}.avd")))
}

/// Where an AVD's `<name>.ini` leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IniTarget {
    /// To a directory that exists: a device.
    Present(PathBuf),
    /// To nothing, for certain: a stub.
    Dangling(PathBuf),
    /// It can't be told (no path at all, or a `path=` on a volume that isn't there: an unmounted
    /// disk): kept.
    Unknown(String),
}

/// Where `<home>/<name>.ini` (text `ini`) leads, by [`avd_content_dir`]. A `path=` whose parent
/// directory doesn't exist (`/Volumes/Ext/avd/x.avd` with the disk unmounted) is unknown, not
/// dangling, even when `path.rel=` names a missing directory too: the disk may come back.
pub fn ini_target(ini: &str, home: &Path, name: &str, is_dir: &dyn Fn(&Path) -> bool) -> IniTarget {
    let v = ini_values(ini);
    let (path, rel) = (v.get("path").map(String::as_str), v.get("path.rel").map(String::as_str));
    if path.is_none_or(str::is_empty) && rel.is_none_or(str::is_empty) {
        return IniTarget::Unknown("it has no path= or path.rel=".into());
    }
    let dir = avd_content_dir(path, rel, home, name, is_dir);
    if is_dir(&dir) {
        return IniTarget::Present(dir);
    }
    if let Some(p) = path.filter(|p| !p.is_empty()).map(Path::new)
        && !p.parent().is_some_and(is_dir)
    {
        return IniTarget::Unknown(format!(
            "its path= {} is on a volume or in a directory that isn't there (an unmounted disk?)",
            p.display()
        ));
    }
    IniTarget::Dangling(dir)
}

/// The reason a dangling `.ini` is broken.
pub const DANGLING_INI: &str = "neither its path= nor its path.rel= leads to a directory that exists: no tool can boot it";

/// Applies `marks` to `items`: a kept mark keeps any item (an AVD, a simulator, a recording, a
/// dangling `.ini`), and a mark's `created_by` wins over the one the item records.
pub fn apply_marks(items: &mut [Item], marks: &Marks) {
    for item in items {
        if let Some(m) = marks.items.get(&item.id) {
            item.kept |= m.kept;
            if m.created_by.is_some() {
                item.created_by.clone_from(&m.created_by);
            }
        }
    }
}

/// Days in `14`, `14d` or `2w`.
pub fn parse_days(text: &str) -> Result<u64, String> {
    let t = text.trim();
    let (num, mult) = match t.char_indices().last() {
        Some((i, 'd')) => (&t[..i], 1),
        Some((i, 'w')) => (&t[..i], 7),
        _ => (t, 1),
    };
    num.parse::<u64>().map(|n| n * mult).map_err(|_| format!("'{text}' isn't a number of days (14, 14d or 2w)"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DAY: u64 = 86_400;
    const NOW: u64 = 1_800_000_000;

    /// An inventory as `tooling_inventory` returns it on a host with both platforms: a fake tree.
    fn inventory() -> Value {
        json!({
            "platform": "android",
            "items": [
                {"kind": "avd", "id": "pixel", "path": "/a/pixel.avd", "home": "/a", "bytes": 3_000_000_000u64, "image": "img36",
                    "image_installed": true, "last_used_unix": NOW - 30 * DAY, "in_use": false, "in_use_by": [], "referenced_by": []},
                {"kind": "avd", "id": "lane-1", "path": "/a/lane-1.avd", "home": "/a", "bytes": 2_000_000_000u64, "image": "img36",
                    "image_installed": true, "last_used_unix": NOW - 20 * DAY, "in_use": false, "in_use_by": [], "referenced_by": []},
                {"kind": "avd", "id": "running", "path": "/a/running.avd", "home": "/a", "bytes": 1_000, "image": "img36",
                    "last_used_unix": NOW - 40 * DAY, "in_use": true, "in_use_by": ["emulator-5554"], "referenced_by": []},
                {"kind": "avd", "id": "old-image", "path": "/a/old-image.avd", "home": "/a", "bytes": 5_000, "image": null,
                    "image_installed": false, "in_use": false, "in_use_by": [], "referenced_by": []},
                // Its image is outside the scanned SDK (an absolute `image.sysdir`) but boots: never orphaned.
                {"kind": "avd", "id": "ext-image", "path": "/a/ext-image.avd", "home": "/a", "bytes": 6_000, "image": "/opt/images/x86",
                    "image_installed": true, "in_use": false, "in_use_by": [], "referenced_by": []},
                // Nothing could tell whether its image is there: unknown, never orphaned.
                {"kind": "avd", "id": "unknown-image", "path": "/a/unknown-image.avd", "home": "/a", "bytes": 7_000, "image": "img29",
                    "in_use": false, "in_use_by": [], "referenced_by": []},
                {"kind": "orphan_avd_dir", "id": "stub.avd", "path": "/a/stub.avd", "home": "/a", "bytes": 4096, "in_use": false,
                    "in_use_by": [], "referenced_by": []},
                {"kind": "orphan_avd_dir", "id": "full.avd", "path": "/a/full.avd", "home": "/a", "bytes": 9_000, "in_use": false,
                    "in_use_by": [], "referenced_by": []},
                {"kind": "system_image", "id": "img36", "path": "/sdk/36", "bytes": 4_000_000_000u64, "in_use": true, "in_use_by": ["running"],
                    "referenced_by": [{"kind": "avd", "id": "pixel"}, {"kind": "avd", "id": "lane-1"}]},
                {"kind": "system_image", "id": "img35", "path": "/sdk/35", "bytes": 1_500_000_000u64, "in_use": false, "in_use_by": [],
                    "referenced_by": []},
                {"kind": "golden", "id": "g1", "path": "/a/.simee-golden/g1", "bytes": 700, "image": "img33", "image_installed": false,
                    "in_use": false, "in_use_by": [], "referenced_by": []},
                {"kind": "platform_tools", "id": "platform-tools", "path": "/sdk/pt", "bytes": 10, "in_use": null, "in_use_by": [], "referenced_by": []},
            ],
            "apple": {"platform": "ios", "items": [
                {"kind": "sim_device", "id": "UDID-1", "name": "iPhone 17", "path": "/d/UDID-1", "set": "/d", "bytes": 800_000_000u64,
                    "runtime": "iOS-27", "runtime_installed": true, "in_use": false, "in_use_by": [], "referenced_by": []},
                {"kind": "sim_device", "id": "UDID-W", "name": "Watch", "path": "/d/UDID-W", "set": "/d", "bytes": 100, "runtime": "watchOS-12",
                    "runtime_installed": true, "last_used_unix": NOW - 90 * DAY, "in_use": false, "in_use_by": [], "referenced_by": []},
                {"kind": "sim_runtime", "id": "iOS-27", "path": null, "bytes": 9_000_000_000u64, "in_use": false, "in_use_by": [],
                    "referenced_by": [{"kind": "sim_device", "id": "UDID-1"}]},
                {"kind": "sim_runtime", "id": "iOS-26", "path": null, "bytes": 8_000_000_000u64, "last_used_unix": NOW - 100 * DAY,
                    "in_use": false, "in_use_by": [], "referenced_by": []},
                {"kind": "xcode", "id": "Xcode 27", "path": "/Applications/Xcode.app", "bytes": 1, "in_use": true, "in_use_by": [], "referenced_by": []},
            ]}
        })
    }

    fn facts() -> Facts {
        let mut f = Facts::default();
        f.broken.insert("/a/stub.avd".into(), broken_avd_dir(&AvdDirFacts::default()).expect("stub"));
        f.links.insert("UDID-W".into(), vec!["pair-1".into()]);
        f.created_by.insert("lane-1".into(), "lane".into());
        f.mtimes.insert("/d/UDID-1".into(), NOW - 15 * DAY);
        f
    }

    fn items() -> Vec<Item> {
        from_inventory(&inventory(), &facts())
    }

    /// A boot simee recorded is the last use when it is later than the tool's record or the
    /// directory's time, and only then; keys keep platforms apart.
    #[test]
    fn a_later_boot_simee_saw_is_the_last_use() {
        let mut f = facts();
        f.booted.insert(booted_key(Platform::Ios, "UDID-1"), NOW - DAY);
        f.booted.insert(booted_key(Platform::Android, "pixel"), NOW - 400 * DAY);
        f.booted.insert(booted_key(Platform::Ios, "pixel"), NOW);
        let items = from_inventory(&inventory(), &f);
        let by = |id: &str| items.iter().find(|i| i.id == id).expect(id).clone();
        let udid = by("UDID-1");
        assert_eq!((udid.last_used_unix, udid.last_used_from.as_deref()), (Some(NOW - DAY), Some("simee")), "later than its mtime");
        let pixel = by("pixel");
        assert_eq!(pixel.last_used_from.as_deref(), Some("inventory"), "an older boot doesn't replace the AVD's own record");
        // Booted yesterday: `unused_days` no longer takes it.
        let rule = Rule { unused_days: Some(14), kinds: vec![Kind::Device], ..Rule::default() };
        assert!(!matches(&udid, &rule, NOW) && matches(&by("UDID-1"), &Rule { unused_days: Some(0), ..rule }, NOW));
    }

    #[test]
    fn an_avd_snapshot_is_only_ever_chosen_by_name() {
        let snap = Item {
            platform: Some(Platform::Android),
            kind: Some(Kind::Snapshot),
            source: AVD_SNAPSHOT.into(),
            id: avd_snapshot_id("pixel", "old"),
            bytes: Some(10),
            in_use: Some(false),
            last_used_unix: Some(NOW - 90 * DAY),
            ..Item::default()
        };
        // Each rule's own condition holds for the item, so only the snapshot gate can refuse it.
        let cases = [
            (Rule { unused_days: Some(1), ..Rule::default() }, Item { ..snap.clone() }),
            (Rule { unused_days: Some(1), kinds: vec![Kind::Snapshot], ..Rule::default() }, snap.clone()),
            (Rule { orphaned: true, ..Rule::default() }, Item { depends_on_installed: Some(false), ..snap.clone() }),
            (Rule { created_by: Some("test".into()), ..Rule::default() }, Item { created_by: Some("test".into()), ..snap.clone() }),
            (Rule { broken: true, ..Rule::default() }, Item { broken: Some("empty".into()), ..snap.clone() }),
        ];
        for (rule, item) in cases {
            assert!(!matches(&item, &rule, NOW), "{rule:?}");
            let golden = Item { source: "golden".into(), id: "g".into(), ..item };
            assert!(matches(&golden, &rule, NOW), "the same item as a golden is taken: {rule:?}");
        }
        assert!(matches(&snap, &Rule { items: vec!["pixel/old".into()], ..Rule::default() }, NOW));
        assert_eq!(action(&snap), Action::DeleteSnapshot);
        let mut running = snap.clone();
        running.in_use = Some(true);
        assert!(protection(&running).is_some());
        let t = totals(&[
            snap.clone(),
            Item { kind: Some(Kind::Snapshot), source: "golden".into(), bytes: Some(5), in_use: Some(false), ..Item::default() },
        ]);
        assert_eq!((t[AVD_SNAPSHOT].count, t["snapshot"].count), (1, 1), "apart from the goldens");
    }

    #[test]
    fn the_boot_record_keeps_the_newest_and_parses_back() {
        let mut b = BTreeMap::new();
        note_booted(&mut b, &["android:a".into(), "ios:U".into()], 100);
        note_booted(&mut b, &["android:a".into()], 200);
        assert_eq!(b, BTreeMap::from([("android:a".to_owned(), 200), ("ios:U".to_owned(), 100)]));
        let text = serde_json::to_string(&b).expect("json");
        assert_eq!(parse_booted(&text), Ok(b.clone()));
        assert!(parse_booted("{broken").is_err());
        let keys: Vec<String> = (0..BOOTED_MAX).map(|i| format!("android:d{i}")).collect();
        note_booted(&mut b, &keys, 300);
        assert_eq!(b.len(), BOOTED_MAX);
        assert!(!b.contains_key("ios:U") && !b.contains_key("android:a"), "the longest-unbooted go first");
    }

    fn ids(items: &[Item], idx: &[usize]) -> Vec<String> {
        let mut v: Vec<String> = idx.iter().map(|&i| items[i].id.clone()).collect();
        v.sort();
        v
    }

    fn picked(rule: Rule) -> (Vec<String>, Vec<String>) {
        let items = items();
        let s = select(&items, &rule, NOW);
        (ids(&items, &s.selected), ids(&items, &s.kept.iter().map(|(i, _)| *i).collect::<Vec<_>>()))
    }

    #[test]
    fn the_inventory_becomes_items_by_kind_largest_first_without_the_tools() {
        let items = items();
        assert_eq!(items[0].id, "iOS-27");
        assert!(items.windows(2).all(|w| w[0].bytes >= w[1].bytes));
        assert!(!items.iter().any(|i| i.source == "platform_tools" || i.source == "xcode"));
        let by = |id: &str| items.iter().find(|i| i.id == id).expect(id).clone();
        assert_eq!((by("pixel").kind, by("pixel").platform), (Some(Kind::Device), Some(Platform::Android)));
        assert_eq!((by("UDID-1").kind, by("UDID-1").name.as_str()), (Some(Kind::Device), "iPhone 17"));
        assert_eq!(by("iOS-26").kind, Some(Kind::Runtime));
        assert_eq!(by("g1").kind, Some(Kind::Snapshot));
        assert_eq!(by("img36").used_by, vec!["avd:pixel", "avd:lane-1"]);
        assert_eq!(by("old-image").depends_on_installed, Some(false));
        assert_eq!(by("pixel").depends_on_installed, Some(true));
        assert_eq!(by("ext-image").depends_on_installed, Some(true), "an image outside the SDK that boots is installed");
        assert_eq!(by("unknown-image").depends_on_installed, None, "img29 isn't in the SDK, but the AVD didn't say");
        assert_eq!((by("UDID-1").last_used_unix, by("UDID-1").last_used_from.as_deref()), (Some(NOW - 15 * DAY), Some("mtime")));
        assert_eq!(by("pixel").last_used_from.as_deref(), Some("inventory"));
        assert_eq!(by("lane-1").created_by.as_deref(), Some("lane"));
        assert_eq!(by("UDID-W").linked, vec!["pair-1"]);
        assert!(by("stub.avd").broken.is_some() && by("full.avd").broken.is_none());
        assert_eq!(by("UDID-1").home.as_deref(), Some("/d"));
    }

    #[test]
    fn unused_days_never_selects_running_linked_or_unknown_last_use() {
        let (selected, kept) = picked(Rule { unused_days: Some(14), kinds: vec![Kind::Device], ..Rule::default() });
        // `old-image` has no last use; `running` runs; the watch is linked.
        assert_eq!(selected, vec!["UDID-1", "lane-1", "pixel"]);
        assert_eq!(kept, vec!["UDID-W", "running"]);
        let (selected, _) = picked(Rule { unused_days: Some(25), kinds: vec![Kind::Device], ..Rule::default() });
        assert_eq!(selected, vec!["pixel"]);
        // A stub, however old, is `broken`'s to select.
        let mut f = facts();
        f.mtimes.insert("/a/stub.avd".into(), NOW - 400 * DAY);
        let items = from_inventory(&inventory(), &f);
        let s = select(&items, &Rule { unused_days: Some(14), ..Rule::default() }, NOW);
        assert!(!ids(&items, &s.selected).contains(&"stub.avd".to_owned()));
        let s = select(&items, &Rule { unused_days: Some(14), broken: true, ..Rule::default() }, NOW);
        assert_eq!(ids(&items, &s.selected), vec!["stub.avd"]);
        assert_eq!(items.iter().find(|i| i.id == "iOS-26").map(|i| i.name.as_str()), Some("iOS-26"));
    }

    #[test]
    fn orphaned_is_an_image_or_runtime_nothing_uses_or_a_device_whose_image_is_gone() {
        let (selected, kept) = picked(Rule { orphaned: true, ..Rule::default() });
        assert_eq!(selected, vec!["g1", "iOS-26", "img35", "old-image"]);
        assert!(kept.is_empty(), "{kept:?}");
        // An image a device uses is never orphaned, even when named.
        let (selected, kept) = picked(Rule { items: vec!["img36".into()], ..Rule::default() });
        assert!(selected.is_empty());
        assert_eq!(kept, vec!["img36"]);
    }

    #[test]
    fn broken_selects_stubs_and_leaves_a_directory_with_a_config() {
        let (selected, kept) = picked(Rule { broken: true, ..Rule::default() });
        assert_eq!((selected, kept), (vec!["stub.avd".to_owned()], vec![]));
        let (selected, kept) = picked(Rule { items: vec!["/a/full.avd".into()], ..Rule::default() });
        assert_eq!((selected, kept), (vec![], vec!["full.avd".to_owned()]));
    }

    #[test]
    fn created_by_and_kept_and_rules_combine() {
        let (selected, _) = picked(Rule { created_by: Some("lane".into()), ..Rule::default() });
        assert_eq!(selected, vec!["lane-1"]);
        let (selected, _) = picked(Rule { created_by: Some("lane".into()), unused_days: Some(25), ..Rule::default() });
        assert!(selected.is_empty());
        // A kept mark wins over every rule.
        let mut f = facts();
        f.marks.set(&["pixel".into()], Some(true), None);
        let items = from_inventory(&inventory(), &f);
        let s = select(&items, &Rule { unused_days: Some(14), kinds: vec![Kind::Device], ..Rule::default() }, NOW);
        assert_eq!(ids(&items, &s.selected), vec!["UDID-1", "lane-1"]);
        assert!(s.kept.iter().any(|(i, why)| items[*i].id == "pixel" && why.starts_with("kept")));
        // A mark's created_by is what cleanup reads, for iOS too.
        f.marks.set(&["UDID-1".into()], None, Some("test"));
        let items = from_inventory(&inventory(), &f);
        let s = select(&items, &Rule { created_by: Some("test".into()), ..Rule::default() }, NOW);
        assert_eq!(ids(&items, &s.selected), vec!["UDID-1"]);
    }

    #[test]
    fn no_rule_selects_nothing_and_platform_filters() {
        assert_eq!(picked(Rule::default()), (vec![], vec![]));
        let (selected, _) = picked(Rule { orphaned: true, platform: Some(Platform::Ios), ..Rule::default() });
        assert_eq!(selected, vec!["iOS-26"]);
        let items = items();
        let rule = Rule { items: vec!["pixel".into(), "nope".into()], ..Rule::default() };
        assert_eq!(unknown_names(&items, &rule), vec!["nope"]);
    }

    #[test]
    fn an_iphone_whose_use_is_unknown_is_never_selected_by_unused_days() {
        let mut items = items();
        let rule = Rule { unused_days: Some(14), ..Rule::default() };
        let udid = items.iter().position(|i| i.id == "UDID-1").expect("device");
        assert!(select(&items, &rule, NOW).selected.contains(&udid), "a plain unused device is selected");
        items[udid].in_use = None;
        let s = select(&items, &rule, NOW);
        assert!(!s.selected.contains(&udid) && s.kept.iter().any(|(i, _)| *i == udid), "unknown use keeps it");
    }

    #[test]
    fn totals_count_private_bytes_where_known_and_bytes_where_not() {
        let mut items = items();
        let udid = items.iter().position(|i| i.id == "UDID-1").expect("device");
        let before = totals(&items)["device"];
        assert_eq!(before.private_bytes, before.bytes, "no private bytes known: bytes stand");
        let bytes = items[udid].bytes.expect("sized");
        items[udid].private_bytes = Some(1_000);
        assert_eq!(items[udid].freed_bytes(), 1_000);
        let after = totals(&items)["device"];
        assert_eq!((after.bytes, after.private_bytes), (before.bytes, before.bytes - bytes + 1_000));
        let (reclaimable, whole) = (after.reclaimable_bytes, before.reclaimable_bytes);
        assert_eq!(reclaimable, whole - bytes + 1_000, "reclaimable totals count what a delete frees, as reclaim's plan does");
        items[udid].bytes = None;
        items[udid].private_bytes = None;
        assert_eq!(items[udid].freed_bytes(), 0, "unmeasured frees nothing in a total");
    }

    #[test]
    fn actions_tokens_totals_and_suggestions() {
        let items = items();
        let by = |id: &str| items.iter().find(|i| i.id == id).expect(id);
        assert_eq!(action(by("pixel")), Action::Delete);
        assert_eq!(action(by("UDID-1")), Action::Delete);
        assert_eq!(action(by("stub.avd")), Action::RemoveStub);
        assert_eq!(action(by("img35")), Action::ToolingCleanup);
        let rule = Rule { orphaned: true, ..Rule::default() };
        let (a, b) = (by("img35"), by("iOS-26"));
        assert_eq!(token(&rule, &[a, b]), token(&rule, &[b, a]));
        assert_ne!(token(&rule, &[a]), token(&rule, &[a, b]));
        assert_ne!(token(&rule, &[a]), token(&Rule { broken: true, ..Rule::default() }, &[a]));
        assert_eq!(token(&rule, &[a]).len(), 16);
        let t = totals(&items);
        assert_eq!(
            t["runtime"],
            Total { count: 2, bytes: 17_000_000_000, private_bytes: 17_000_000_000, reclaimable_bytes: 8_000_000_000 }
        );
        assert_eq!(t["device"].count, 10);
        let s = suggestions(&items, NOW);
        let titles: Vec<&str> = s.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles[0], "Remove 1 broken AVD stubs (4.1 kB)");
        assert!(titles.contains(&"Remove 3 devices not used in 2 weeks (5.8 GB)"), "{titles:?}");
        assert!(titles.contains(&"Remove 2 images and runtimes no device uses (9.5 GB)"), "{titles:?}");
        // Unmeasured (`storage {sizes: false}`): the same suggestions, no size claimed.
        let unmeasured: Vec<Item> = items.iter().cloned().map(|i| Item { bytes: None, ..i }).collect();
        let s = suggestions(&unmeasured, NOW);
        let titles: Vec<&str> = s.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles[0], "Remove 1 broken AVD stubs");
        assert!(titles.contains(&"Remove 3 devices not used in 2 weeks"), "{titles:?}");
    }

    #[test]
    fn a_rule_round_trips_by_its_keys_and_refuses_others() {
        let full = Rule {
            items: vec!["pixel".into()],
            unused_days: Some(14),
            orphaned: true,
            broken: true,
            created_by: Some("lane".into()),
            kinds: vec![Kind::Device, Kind::Image],
            platform: Some(Platform::Android),
            trim: true,
            dedupe: true,
        };
        let v = serde_json::to_value(&full).expect("json");
        let keys: Vec<&str> = v.as_object().expect("object").keys().map(String::as_str).collect();
        let mut want = Rule::KEYS.to_vec();
        want.sort_unstable();
        assert_eq!(keys, want, "KEYS names every field");
        assert_eq!(serde_json::from_value::<Rule>(v).expect("back"), full);
        assert_eq!(serde_json::to_value(Rule::default()).expect("json"), json!({}), "an absent rule key is omitted");
        assert!(serde_json::from_value::<Rule>(json!({"unused_days": 14, "kind": ["device"]})).is_err());
        for s in suggestions(&items(), NOW) {
            let back: Rule = serde_json::from_value(serde_json::to_value(&s).expect("json")["rule"].clone()).expect("rule");
            let picked = select(&items(), &back, NOW);
            assert_eq!(picked.selected.len(), s.count, "{s:?}");
        }
    }

    #[test]
    fn marks_round_trip_and_clear() {
        let mut m = Marks::default();
        assert!(m.set(&["a".into(), "b".into()], Some(true), Some("lane")));
        assert!(!m.set(&["a".into()], Some(true), None));
        let back = Marks::parse(&m.to_text()).expect("parse");
        assert_eq!(back, m);
        assert!(m.set(&["a".into()], Some(false), Some("")));
        assert!(!m.items.contains_key("a"));
        assert!(Marks::parse("{not json").is_err());
        assert_eq!(Marks::parse("").expect("empty"), Marks::default());
    }

    #[test]
    fn a_kept_mark_keeps_every_kind_of_item_recordings_and_inis_too() {
        let rec = Item {
            kind: Some(Kind::Recording),
            source: "recording".into(),
            id: "rec-1".into(),
            last_used_unix: Some(NOW - 90 * DAY),
            in_use: Some(false),
            ..Item::default()
        };
        let ini = Item {
            kind: Some(Kind::Device),
            source: "dangling_ini".into(),
            id: "gone.ini".into(),
            broken: Some("x".into()),
            ..rec.clone()
        };
        let mut items = vec![rec, ini];
        let by_use = Rule { unused_days: Some(14), ..Rule::default() };
        let broken = Rule { broken: true, ..Rule::default() };
        assert_eq!(select(&items, &by_use, NOW).selected, vec![0]);
        assert_eq!(select(&items, &broken, NOW).selected, vec![1]);
        let mut marks = Marks::default();
        marks.set(&["rec-1".into(), "gone.ini".into()], Some(true), Some("lane"));
        apply_marks(&mut items, &marks);
        for rule in [by_use, broken] {
            let s = select(&items, &rule, NOW);
            assert!(s.selected.is_empty(), "{s:?}");
            assert!(s.kept.len() == 1 && s.kept[0].1.starts_with("kept"), "{s:?}");
        }
        assert_eq!(items[0].created_by.as_deref(), Some("lane"));
    }

    /// A trim (#2751) selects only iOS simulators, every one alone and narrowed by the other keys;
    /// a booted, linked or kept one is kept, as for a delete. Its action is a trim, never a delete.
    #[test]
    fn a_trim_selects_shut_down_simulators_and_keeps_them() {
        let trim = Rule { trim: true, ..Rule::default() };
        assert!(trim.names_something(), "alone, it selects every simulator");
        let (selected, kept) = picked(trim.clone());
        assert_eq!(selected, vec!["UDID-1"], "no AVD, image, runtime, golden or stub");
        assert_eq!(kept, vec!["UDID-W"], "in a link");
        let (selected, _) = picked(Rule { unused_days: Some(30), ..trim.clone() });
        assert!(selected.is_empty(), "UDID-1 was used 15 days ago");
        let (selected, _) = picked(Rule { items: vec!["UDID-1".into(), "pixel".into()], ..trim.clone() });
        assert_eq!(selected, vec!["UDID-1"], "a named AVD isn't trimmed");
        let items = items();
        let by = |id: &str| items.iter().find(|i| i.id == id).expect(id);
        assert_eq!(action_for(by("UDID-1"), &trim), Action::Trim);
        assert_eq!(action_for(by("UDID-1"), &Rule::default()), Action::Delete);
        let booted = Item { in_use: Some(true), in_use_by: vec!["booted".into()], ..by("UDID-1").clone() };
        assert!(select(std::slice::from_ref(&booted), &trim, NOW).selected.is_empty(), "never a booted device");
        // The pieces are in the token: a run that would remove others than the plan showed doesn't.
        let a = by("UDID-1");
        assert_ne!(token(&trim, &[a]), token(&Rule::default(), &[a]));
        assert_ne!(token_with(&trim, &[a], &["UDID-1\tdiagnostics".into()]), token_with(&trim, &[a], &["UDID-1\tposter_store".into()]));
        assert_eq!(token_with(&trim, &[a], &[]), token(&trim, &[a]));
        // A rule without `trim` hashes as before, so plan tokens from before #2751 still match.
        assert!(!Rule::default().canonical().contains("trim"));
    }

    /// A dedupe (#2750) selects what a trim does, iOS simulators only, and shares their files
    /// instead of deleting them: its action is a dedupe, and it is in the token.
    #[test]
    fn a_dedupe_selects_shut_down_simulators_and_keeps_them() {
        let dedupe = Rule { dedupe: true, ..Rule::default() };
        assert!(dedupe.names_something(), "alone, it selects every simulator");
        let (selected, kept) = picked(dedupe.clone());
        assert_eq!(selected, vec!["UDID-1"], "no AVD, image, runtime, golden or stub");
        assert_eq!(kept, vec!["UDID-W"], "in a link");
        let (selected, _) = picked(Rule { items: vec!["UDID-1".into(), "pixel".into()], ..dedupe.clone() });
        assert_eq!(selected, vec!["UDID-1"], "a named AVD isn't deduped");
        let items = items();
        let a = items.iter().find(|i| i.id == "UDID-1").expect("UDID-1");
        assert_eq!(action_for(a, &dedupe), Action::Dedupe);
        let booted = Item { in_use: Some(true), in_use_by: vec!["booted".into()], ..a.clone() };
        assert!(select(std::slice::from_ref(&booted), &dedupe, NOW).selected.is_empty(), "never a booted device");
        assert_ne!(token(&dedupe, &[a]), token(&Rule { trim: true, ..Rule::default() }, &[a]));
        assert!(!Rule::default().canonical().contains("dedupe"), "tokens from before #2750 still match");
    }

    #[test]
    fn orphaned_devices_are_those_whose_image_is_known_missing() {
        let (selected, _) = picked(Rule { orphaned: true, kinds: vec![Kind::Device], ..Rule::default() });
        assert_eq!(selected, vec!["old-image"], "not ext-image (boots from outside the SDK), not unknown-image (can't be told)");
    }

    fn leftover(id: &str, in_use: Option<bool>, age_days: u64) -> Item {
        Item {
            platform: Some(Platform::Ios),
            kind: Some(Kind::Cache),
            source: "coresim_tmp".into(),
            id: id.into(),
            in_use,
            last_used_unix: Some(NOW - age_days * DAY),
            ..Item::default()
        }
    }

    #[test]
    fn orphaned_covers_an_idle_coresim_directory_a_day_old_and_never_a_live_one() {
        let items = vec![
            leftover("gone-old", Some(false), 2),
            leftover("gone-new", Some(false), 0),
            leftover("live-old", Some(true), 90),
            leftover("unknown-old", None, 90),
        ];
        let rule = Rule { orphaned: true, ..Rule::default() };
        let s = select(&items, &rule, NOW);
        assert_eq!(s.selected.iter().map(|&i| items[i].id.as_str()).collect::<Vec<_>>(), ["gone-old"]);
        assert!(s.kept.is_empty(), "a live or unknown one isn't even matched, and would be protected if it were");
        assert!(protection(&items[2]).is_some() && protection(&items[3]).is_some());
        assert_eq!(action(&items[0]), Action::RemoveLeftover);
        // Other caches are not orphans of anything.
        let mut renderer = leftover("r", Some(false), 90);
        renderer.source = "renderer".into();
        assert!(!matches(&renderer, &rule, NOW));
    }

    fn entries(list: &[(&str, AvdEntry)]) -> AvdDirFacts {
        AvdDirFacts { entries: list.iter().map(|(p, e)| ((*p).to_owned(), *e)).collect(), incomplete: false }
    }

    #[test]
    fn only_an_empty_avd_directory_is_a_stub() {
        use AvdEntry::{Dir, File, Other};
        assert!(broken_avd_dir(&entries(&[])).is_some());
        assert!(broken_avd_dir(&entries(&[("tmp", Dir), ("tmp/x", Dir), ("multiinstance.lock", File { size: 0 })])).is_some());
        for not in [
            entries(&[("snapshots", Dir)]),
            entries(&[("snapshots", Dir), ("snapshots/default_boot", Dir)]),
            entries(&[("data", Dir)]),
            entries(&[("multiinstance.lock", File { size: 12 })]),
            entries(&[("emulator-user.ini", File { size: 10 })]),
            entries(&[("notes.txt", File { size: 0 })]),
            entries(&[("config.ini", File { size: 40 })]),
            entries(&[("userdata-qemu.img", File { size: 4096 })]),
            entries(&[("link", Other)]),
            AvdDirFacts { entries: vec![], incomplete: true },
            AvdDirFacts { entries: vec![("d".into(), Dir); STUB_MAX_ENTRIES + 1], incomplete: false },
        ] {
            assert!(broken_avd_dir(&not).is_none(), "{not:?}");
        }
    }

    #[test]
    fn an_ini_resolves_as_the_emulator_boots_it() {
        let home = Path::new("/u/.android/avd");
        let dirs = |have: &'static [&'static str]| move |p: &Path| have.iter().any(|d| Path::new(d) == p);
        let both = "avd.ini.encoding=UTF-8\npath=/x/p.avd\npath.rel=avd/p.avd\n";
        // `path=` that exists wins.
        assert_eq!(ini_target(both, home, "p", &dirs(&["/x/p.avd", "/x"])), IniTarget::Present(PathBuf::from("/x/p.avd")));
        // A moved AVD home: a stale `path=` (its parent still there), a good `path.rel=`: a device.
        let moved = &dirs(&["/x", "/u/.android/avd/p.avd"]);
        assert_eq!(ini_target(both, home, "p", moved), IniTarget::Present(PathBuf::from("/u/.android/avd/p.avd")));
        assert_eq!(avd_content_dir(Some("/x/p.avd"), Some("avd/p.avd"), home, "p", moved), PathBuf::from("/u/.android/avd/p.avd"));
        // Both gone, with `path=`'s parent there: dangling.
        assert_eq!(ini_target(both, home, "p", &dirs(&["/x"])), IniTarget::Dangling(PathBuf::from("/u/.android/avd/p.avd")));
        assert_eq!(ini_target("path.rel=avd/p.avd\n", home, "p", &dirs(&[])), IniTarget::Dangling(PathBuf::from("/u/.android/avd/p.avd")));
        // `path=` on a disk that isn't mounted: unknown, kept.
        let unmounted = "path=/Volumes/Ext/avd/p.avd\npath.rel=avd/p.avd\n";
        assert!(matches!(ini_target(unmounted, home, "p", &dirs(&["/Volumes"])), IniTarget::Unknown(_)));
        assert!(matches!(ini_target("target=android-36\n", home, "p", &dirs(&[])), IniTarget::Unknown(_)));
        // Later keys win and comments are skipped, as emu_avd reads them.
        assert_eq!(
            ini_target("path=/old/p.avd\n# path=/c\npath=/x/p.avd\n", home, "p", &dirs(&["/x/p.avd"])),
            IniTarget::Present(PathBuf::from("/x/p.avd"))
        );
    }

    #[test]
    fn stubs_inis_tags_and_days() {
        assert_eq!(created_by_of_config("hw.ramSize=2048\nsimee.created_by = lane\n").as_deref(), Some("lane"));
        assert_eq!(created_by_of_config("simee.created_by=Not Valid\n"), None);
        assert!(valid_tag("test") && valid_tag("lane_2") && !valid_tag("") && !valid_tag("A"));
        assert_eq!(parse_days("14"), Ok(14));
        assert_eq!(parse_days("14d"), Ok(14));
        assert_eq!(parse_days("2w"), Ok(14));
        assert!(parse_days("soon").is_err());
        assert_eq!(Kind::parse("runtime"), Some(Kind::Runtime));
    }
}
