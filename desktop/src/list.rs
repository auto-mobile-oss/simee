//! The device list's order, groups, search and one-click boot (#565, #277), for a host with
//! dozens to hundreds of devices.
//!
//! - Booted devices, and those booting (the service says so, or a boot from here is running),
//!   come first under their own "Booted" header; the rest follow under "Not running", grouped
//!   by platform and runtime (#602). Within a group devices go by name, then UDID, so a rescan
//!   or a boot elsewhere never reshuffles the others. The sort control under the search field
//!   changes that order ([`SortKey`]): most recently focused (the default), alphabetical, OS
//!   version or platform, within Booted, within each group and within Hidden, and it is
//!   remembered in the settings. The keys are a table: [`extra_keys`] is where resource mode
//!   adds CPU, memory and energy (#701).
//! - Every group header collapses and expands (a click, Return, ← and →), and the platform and
//!   runtime headers hide their group; a device's own button hides it. A hidden device or group
//!   is out of the list and under the "Hidden (n)" header at its end, one click from being
//!   listed again. Collapsed and hidden groups and devices are kept in the settings
//!   ([`crate::settings::Settings`]), so they stay so across restarts.
//! - Only the rows in and near the viewport are built ([`view`], Rune's `virtual_rows`, as
//!   `requests.rs` does): a row's key names its device or group, never its place, so focus,
//!   the right-click menu and the keys act on the device the user meant after a rescan.
//! - The search field at the top of the sidebar (⌘K anywhere, ⌘F while the list has focus)
//!   matches fuzzily ([`sim_core::fuzzy`]) on the name, device type, runtime, platform,
//!   sub-platform, form factor and the UDID or AVD name. While a query is typed the groups
//!   collapse to the ranked matches, whether their groups are collapsed or not: booted ones
//!   first, then the rest, best first, then hidden ones last. ↑ and ↓ move through them
//!   (scrolling the row into view), Return acts on the one highlighted as a click would, Escape
//!   clears the query (and, when it is already empty, leaves the field).
//! - A click on a shut-down device, or Return on its row, selects and boots it, past admission
//!   as the Boot button is ([`crate::admission`]); ⌥ selects only, as ⌥Return does on a focused
//!   row ([`row_key`]).

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;

use rune::tok::{self, Theme, radius, type_};
use rune::{Align, El, GrowthSpec, Key, KeyEvent, ScrollSpec, Side, Tx, col, icon, row, text};
use sim_core::device::{DeviceInfo, DeviceState};
use sim_core::fuzzy::{self, Field};
use sim_core::platform::Platform;

use crate::view::row_key as part_key;
use crate::{Action, State, icons};

/// The list's own window state: its search field, the match the arrow keys are on and the sort
/// menu ([`State::list`]).
#[derive(Default)]
pub struct Ui {
    /// The search field.
    pub search: rune::TextEdit,
    /// The match the arrow keys are on, by UDID or AVD name: the highlight stays on that device
    /// when the list reorders. `None` is the first.
    pub highlight: Option<String>,
    /// Whether the sort menu is open ([`sort_menu`]).
    pub sort_menu: bool,
}

/// The search field's key (⌘K focuses it).
pub const SEARCH_KEY: &str = "device-search";

/// The search field's height: fixed, with its text centered by `El::align_y`, so a type-scale
/// change leaves the text centered (#574).
pub const SEARCH_HEIGHT: f32 = 26.0;

/// A device row's height, and what an unmeasured row of any kind is taken to be until it is
/// built.
pub const ROW_H: f32 = 30.0;

/// The group ids [`rows`] and the settings use for the sections; a platform's is
/// `platform:<id>` and a runtime's `runtime:<runtime id>`.
pub const BOOTED: &str = "booted";
pub const NOT_RUNNING: &str = "not-running";
pub const HIDDEN: &str = "hidden";

fn platform_group(p: Platform) -> String {
    format!("platform:{}", p.as_str())
}

fn runtime_group(runtime_id: &str) -> String {
    format!("runtime:{runtime_id}")
}

/// Which level of the list a header is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// "Booted", "Not running" or "Hidden".
    Section,
    /// A platform within "Not running" ("iOS").
    Platform,
    /// A runtime within its platform ("iOS 26.5").
    Runtime,
}

/// A group's header: what it is, how many devices it holds and whether they show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// The group's id, as the settings keep it.
    pub id: String,
    pub level: Level,
    pub label: String,
    /// The devices in it, shown or not.
    pub count: usize,
    pub collapsed: bool,
    /// A hidden group's line in the Hidden section: its button shows it again.
    pub hidden: bool,
}

impl Header {
    /// The key of the header's row (a press toggles it).
    pub fn key(&self) -> String {
        if self.hidden { format!("hidden-group:{}", self.id) } else { format!("group:{}", self.id) }
    }

    /// The key of the header's label: the name tests and scenes know it by.
    pub fn label_key(&self) -> String {
        match (self.id.as_str(), self.level) {
            (BOOTED, _) => "group-booted".into(),
            (NOT_RUNNING, _) => "group-not-running".into(),
            (HIDDEN, _) => "group-hidden".into(),
            (id, Level::Platform) => id.replacen(':', "-", 1),
            (id, _) => format!("label:{id}"),
        }
    }
}

/// One line of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    /// A header of a search's results: "Booted", "Not running" (the matches that aren't
    /// running) or "Hidden". It doesn't toggle.
    Section { key: String, label: String },
    /// A group's header, which collapses and expands it and, for a platform or runtime, hides it.
    Group(Header),
    /// `State::devices[i]`.
    Device(usize),
    /// The query matches no device.
    NoMatches,
}

/// Whether `d` goes in the "Booted" section: running, starting, or booting from here.
pub fn up(s: &State, d: &DeviceInfo) -> bool {
    matches!(d.state, DeviceState::Booted | DeviceState::Booting) || s.jobs.booting(&d.udid)
}

/// What the settings say of the list's organization, as sets, so a device is checked without
/// building a string.
struct Org<'a> {
    collapsed: HashSet<&'a str>,
    hidden_devices: HashSet<&'a str>,
    hidden_platforms: HashSet<&'a str>,
    hidden_runtimes: HashSet<&'a str>,
}

impl<'a> Org<'a> {
    fn of(s: &'a State) -> Org<'a> {
        let p = &s.prefs.current;
        let set = |v: &'a [String]| v.iter().map(String::as_str).collect();
        let group = |prefix: &str| p.hidden_groups.iter().filter_map(|g| g.strip_prefix(prefix)).collect();
        Org {
            collapsed: set(&p.collapsed_groups),
            hidden_devices: set(&p.hidden_devices),
            hidden_platforms: group("platform:"),
            hidden_runtimes: group("runtime:"),
        }
    }

    /// Whether the settings hide `d`: it, its platform or its runtime.
    fn flagged(&self, d: &DeviceInfo) -> bool {
        self.hidden_devices.contains(d.udid.as_str())
            || self.hidden_platforms.contains(d.platform.as_str())
            || self.hidden_runtimes.contains(d.runtime_id.as_str())
    }

    /// Whether the list leaves `d` out: flagged, and not [`pinned`].
    fn hidden(&self, s: &State, d: &DeviceInfo) -> bool {
        self.flagged(d) && !pinned(s, d)
    }

    fn collapsed(&self, id: &str) -> bool {
        self.collapsed.contains(id)
    }
}

/// Whether `d` is one the user is working with: selected, or up. Hiding never takes such a
/// device out of the list (it would be running with no row), and a collapsed group still lists
/// it under its header; once it is shut down and another device is selected, the settings apply.
pub fn pinned(s: &State, d: &DeviceInfo) -> bool {
    s.selected.as_deref() == Some(d.udid.as_str()) || up(s, d)
}

/// Whether `d` itself is hidden in the settings (its button shows it again), as against only
/// through its group.
pub fn hidden_itself(s: &State, udid: &str) -> bool {
    s.prefs.current.hidden_devices.iter().any(|u| u == udid)
}

/// How well `d` matches the query `terms`, `None` when it doesn't.
pub fn score(d: &DeviceInfo, terms: &[String]) -> Option<u32> {
    let runtime = crate::view::runtime_label(&d.runtime_id);
    let device_type = d.device_type_id.rsplit('.').next().unwrap_or(&d.device_type_id);
    let form_factor = d.form_factor.map(|f| f.as_str());
    let sub_platform = d.sub_platform.map(|p| p.label());
    let name = display_name(d);
    let mut fields = vec![Field::words(&name), Field::words(device_type), Field::words(&runtime), Field::words(d.platform.label())];
    fields.extend(form_factor.map(Field::words));
    fields.extend(sub_platform.map(Field::words));
    // An AVD's id is its name, matched as one; an iOS UDID only as a run of its characters.
    fields.push(if d.platform == Platform::Android { Field::words(&d.udid) } else { Field::id(&d.udid) });
    fuzzy::score(terms, &fields)
}

/// The name a device is listed under, from what is known of it ([`name_for`]).
pub fn display_name(d: &DeviceInfo) -> String {
    name_for(d.platform, &d.udid, &d.name, &d.device_type_id)
}

/// The name for a device of `platform` with `udid`, `name` and `device_type_id` (any may be
/// blank), shared by the list, the status lines, the device menu and the Resources panel:
///
/// - Android: the AVD's name, which is its display name when it has one and its id otherwise
///   (`pixel_9`, `lane-003`); the id if the name is blank. The hardware definition it was made
///   from is no name: every clone of one golden image has the same.
/// - iOS: CoreSimulator's name; where that is blank or only the UDID, the device type it was
///   made from ("iPhone 17 Pro"); the UDID only when nothing else is known.
pub fn name_for(platform: Platform, udid: &str, name: &str, device_type_id: &str) -> String {
    let name = name.trim();
    if platform == Platform::Android {
        return if name.is_empty() { udid.to_owned() } else { name.to_owned() };
    }
    if !name.is_empty() && !name.eq_ignore_ascii_case(udid) && !is_uuid(name) {
        return name.to_owned();
    }
    let device_type = device_type_id.rsplit('.').next().unwrap_or_default().replace(['-', '_'], " ");
    match device_type.trim() {
        "" => udid.to_owned(),
        t => t.to_owned(),
    }
}

/// A sampled device's name in resource mode: the window's own name for it where it lists the device, else
/// what the API gave through the same fallback. A device in another device set isn't listed here,
/// so its name is only what the API knows.
pub fn resource_name(s: &State, id: &str, name: &str, platform: &str) -> String {
    match s.devices.iter().find(|d| d.udid.eq_ignore_ascii_case(id)) {
        Some(d) => display_name(d),
        None => name_for(if platform == "android" { Platform::Android } else { Platform::Ios }, id, name, ""),
    }
}

/// Whether `s` is a UUID as CoreSimulator writes its UDIDs: 8-4-4-4-12 hex digits.
fn is_uuid(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 5 && groups.iter().zip([8, 4, 4, 4, 12]).all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// One part of a sort rank: parts are compared in order, numbers and text ascending (negate a
/// number to sort it descending).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    Num(i64),
    Text(String),
}

/// A way to order the devices within a group (and within "Booted" and "Hidden"). The sort
/// control offers [`keys`]; the one chosen is in the settings by `id`. Ties go to the name, then
/// the UDID, so an order is the same however the scan lists the devices.
///
/// A key ranks one device, once per list: [`sort_devices`] computes each device's rank and
/// sorts on those, so a comparison allocates nothing however long the list is. Resource mode's
/// keys read the sampler's latest values from `State` the way [`recent`] reads the focus times.
pub struct SortKey {
    /// What the settings keep, and the menu item's key (`sort-option:<id>`).
    pub id: &'static str,
    /// The menu item's words.
    pub label: &'static str,
    /// A device's rank under this key; an empty one leaves the order to the name.
    pub rank: fn(&State, &DeviceInfo) -> Vec<Part>,
    /// A runtime's rank (from its id) for the order of runtimes in "Not running"; ties by id.
    pub runtime: fn(&str) -> Vec<Part>,
}

fn no_rank(_: &State, _: &DeviceInfo) -> Vec<Part> {
    Vec::new()
}

fn runtimes_by_id(_: &str) -> Vec<Part> {
    Vec::new()
}

/// The newest OS first.
fn newest_first(runtime_id: &str) -> Vec<Part> {
    let mut version = os_version(runtime_id);
    version.resize(4, 0);
    version.into_iter().map(|n| Part::Num(-i64::from(n))).collect()
}

/// A runtime's version as numbers (`iOS-26-5` → `[26, 5]`, `system-images;android-36;…` → `[36]`).
pub fn os_version(runtime_id: &str) -> Vec<u32> {
    let part = if runtime_id.contains(';') {
        runtime_id.split(';').find(|p| p.starts_with("android-")).unwrap_or_default()
    } else {
        runtime_id.rsplit('.').next().unwrap_or_default()
    };
    part.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect()
}

/// iOS before Android: their version numbers aren't comparable.
fn platform_rank(d: &DeviceInfo) -> Part {
    Part::Num(i64::from(d.platform != Platform::Ios))
}

/// When `udid` was last focused: 0 when never.
fn focused(s: &State, udid: &str) -> u64 {
    s.prefs.current.device_focus.get(udid).copied().unwrap_or(0)
}

/// Most recently focused first; those never focused after, by name.
fn recent(s: &State, d: &DeviceInfo) -> Vec<Part> {
    vec![Part::Num(-i64::try_from(focused(s, &d.udid)).unwrap_or(i64::MAX))]
}

/// iOS before Android, the newest OS first within each.
fn os(_: &State, d: &DeviceInfo) -> Vec<Part> {
    let mut rank = vec![platform_rank(d)];
    rank.extend(newest_first(&d.runtime_id));
    rank
}

/// iOS before Android, then by the sub-platform (iPadOS, tvOS, Wear OS…).
fn platform(_: &State, d: &DeviceInfo) -> Vec<Part> {
    vec![platform_rank(d), Part::Text(d.sub_platform.map(|p| p.label()).unwrap_or_default().to_owned())]
}

/// The sorts every list has, whatever mode it is in. The first is the default.
pub static SORTS: [SortKey; 4] = [
    SortKey { id: "recent", label: "Most recently focused", rank: recent, runtime: runtimes_by_id },
    SortKey { id: "name", label: "Alphabetical", rank: no_rank, runtime: runtimes_by_id },
    SortKey { id: "os", label: "OS version", rank: os, runtime: newest_first },
    SortKey { id: "platform", label: "Platform", rank: platform, runtime: runtimes_by_id },
];

/// A resource rank: the device's mean over the last minute of `metric` as of the last ranking
/// (`Resources::reorder`: every few seconds, never under the pointer), highest first; a device
/// with no line (not running, or a series its host doesn't report) after every one with one.
fn costliest(s: &State, d: &DeviceInfo, metric: crate::resources::Metric) -> Vec<Part> {
    let mean = crate::resources::sample(s, &d.udid).and_then(|r| s.resources.mean(&r.id, metric));
    // Thousandths, so close means still order; then the name.
    vec![Part::Num(mean.map_or(1, |m| -((f64::from(m) * 1000.0).round() as i64)))]
}

fn by_cpu(s: &State, d: &DeviceInfo) -> Vec<Part> {
    costliest(s, d, crate::resources::Metric::Cpu)
}

fn by_memory(s: &State, d: &DeviceInfo) -> Vec<Part> {
    costliest(s, d, crate::resources::Metric::Memory)
}

fn by_energy(s: &State, d: &DeviceInfo) -> Vec<Part> {
    costliest(s, d, crate::resources::Metric::Energy)
}

/// The sorts resource mode adds while it is on, after [`SORTS`]: costliest first over the
/// minute its sparklines show, so a one-second spike doesn't reorder the list. Network joins them
/// once the sampler reports it per device (#666). A key saved in the settings that isn't on offer
/// (the mode is off) sorts as the default, and comes back with the mode.
pub static RESOURCE_SORTS: [SortKey; 3] = [
    SortKey { id: "cpu", label: "CPU", rank: by_cpu, runtime: runtimes_by_id },
    SortKey { id: "memory", label: "Memory", rank: by_memory, runtime: runtimes_by_id },
    SortKey { id: "energy", label: "Energy", rank: by_energy, runtime: runtimes_by_id },
];

/// The sorts resource mode adds: [`RESOURCE_SORTS`] while it is on, else none.
pub fn extra_keys(s: &State) -> &'static [SortKey] {
    if crate::resources::mode(s) { &RESOURCE_SORTS } else { &[] }
}

/// The sorts on offer now, in the menu's order.
pub fn keys(s: &State) -> Vec<&'static SortKey> {
    SORTS.iter().chain(extra_keys(s)).collect()
}

/// The sort in use: the settings' choice when it is on offer, else the default.
pub fn sort(s: &State) -> &'static SortKey {
    keys(s).into_iter().find(|k| k.id == s.prefs.current.device_sort).unwrap_or(&SORTS[0])
}

/// Chooses a sort (the default is kept as the empty id).
pub fn set_sort(s: &mut State, id: &str) {
    s.prefs.current.device_sort = if id == SORTS[0].id { String::new() } else { id.to_owned() };
    s.list.sort_menu = false;
    s.resources.rank_now();
}

/// A device's place within its group: the key's rank, then the lowercase name, then the UDID.
fn place(s: &State, key: &SortKey, i: usize) -> (Vec<Part>, String, String) {
    let d = &s.devices[i];
    ((key.rank)(s, d), display_name(d).to_lowercase(), d.udid.clone())
}

/// Orders `devices` (`State::devices` indices) by `key`, then name, then UDID; each device's
/// place is worked out once.
fn sort_devices(s: &State, key: &SortKey, devices: &mut [usize]) {
    devices.sort_by_cached_key(|&i| place(s, key, i));
}

/// Records the selected device as the most recently focused, once: a count one above the
/// latest, so the order of focus is kept without a clock. Devices the scan no longer lists are
/// forgotten as the record grows past the list, but never by a scan that failed or listed
/// nothing, which proves nothing about what exists.
pub fn note_focus(s: &mut State) {
    let Some(udid) = s.selected.clone().filter(|u| s.devices.iter().any(|d| &d.udid == u)) else { return };
    let latest = s.prefs.current.device_focus.values().copied().max().unwrap_or(0);
    if latest > 0 && focused(s, &udid) == latest {
        return;
    }
    let complete = !s.scan_error && !s.devices.is_empty();
    let listed: HashSet<&str> = s.devices.iter().map(|d| d.udid.as_str()).collect();
    let focus = &mut s.prefs.current.device_focus;
    if complete && focus.len() > s.devices.len() + 16 {
        focus.retain(|u, _| listed.contains(u.as_str()));
    }
    focus.insert(udid, latest + 1);
}

/// The device of `list` that is selected, if any: a collapsed group still shows it.
fn selected_in(s: &State, list: &[usize]) -> Option<usize> {
    list.iter().copied().find(|&i| s.selected.as_deref() == Some(s.devices[i].udid.as_str()))
}

/// The list's lines, in order: the sections, their groups and (unless collapsed) devices, then
/// "Hidden"; or, with a query, the ranked matches. A collapsed group lists its selected device
/// under its header, and a hidden device that is selected or up is listed where it belongs
/// ([`pinned`]).
pub fn rows(s: &State) -> Vec<Row> {
    let terms = fuzzy::terms(&s.list.search.text);
    let org = Org::of(s);
    if !terms.is_empty() {
        return matches(s, &org, &terms);
    }
    let mut rows = Vec::new();
    let (shown, hidden): (Vec<usize>, Vec<usize>) = (0..s.devices.len()).partition(|&i| !org.hidden(s, &s.devices[i]));
    let (mut running, mut rest): (Vec<usize>, Vec<usize>) = shown.into_iter().partition(|&i| up(s, &s.devices[i]));
    let section = |id: &str, label: &str, count: usize, collapsed: bool| {
        Row::Group(Header { id: id.into(), level: Level::Section, label: label.into(), count, collapsed, hidden: false })
    };
    let key = sort(s);
    sort_devices(s, key, &mut running);
    if !running.is_empty() {
        let collapsed = org.collapsed(BOOTED);
        rows.push(section(BOOTED, "Booted", running.len(), collapsed));
        if collapsed {
            rows.extend(selected_in(s, &running).map(Row::Device));
        } else {
            rows.extend(running.into_iter().map(Row::Device));
        }
    }
    // Platform, runtime, then the key's place, each worked out once.
    rest.sort_by_cached_key(|&i| {
        let d = &s.devices[i];
        let (rank, name, udid) = place(s, key, i);
        (d.platform != Platform::Ios, (key.runtime)(&d.runtime_id), d.runtime_id.clone(), rank, name, udid)
    });
    if !rest.is_empty() {
        let collapsed = org.collapsed(NOT_RUNNING);
        rows.push(section(NOT_RUNNING, "Not running", rest.len(), collapsed));
        if collapsed {
            rows.extend(selected_in(s, &rest).map(Row::Device));
        } else {
            not_running(s, &org, &rest, &mut rows);
        }
    }
    if !hidden.is_empty() {
        let open = s.prefs.current.hidden_open;
        rows.push(section(HIDDEN, "Hidden", hidden.len(), !open));
        if open {
            hidden_section(s, &org, hidden, &mut rows);
        }
    }
    rows
}

/// "Not running"'s platforms and runtimes, with `rest` sorted by platform, runtime, then place.
fn not_running(s: &State, org: &Org, rest: &[usize], rows: &mut Vec<Row>) {
    for platform in rest.chunk_by(|&a, &b| s.devices[a].platform == s.devices[b].platform) {
        let p = s.devices[platform[0]].platform;
        let id = platform_group(p);
        let collapsed = org.collapsed(&id);
        rows.push(Row::Group(Header {
            id,
            level: Level::Platform,
            label: p.label().into(),
            count: platform.len(),
            collapsed,
            hidden: false,
        }));
        if collapsed {
            rows.extend(selected_in(s, platform).map(Row::Device));
            continue;
        }
        for runtime in platform.chunk_by(|&a, &b| s.devices[a].runtime_id == s.devices[b].runtime_id) {
            let runtime_id = &s.devices[runtime[0]].runtime_id;
            let id = runtime_group(runtime_id);
            let collapsed = org.collapsed(&id);
            rows.push(Row::Group(Header {
                id,
                level: Level::Runtime,
                label: crate::view::runtime_label(runtime_id),
                count: runtime.len(),
                collapsed,
                hidden: false,
            }));
            if collapsed {
                rows.extend(selected_in(s, runtime).map(Row::Device));
            } else {
                rows.extend(runtime.iter().copied().map(Row::Device));
            }
        }
    }
}

/// The open "Hidden" section: a line for each hidden group that holds a device (its button
/// lists it again), then every hidden device by place.
fn hidden_section(s: &State, org: &Org, mut hidden: Vec<usize>, rows: &mut Vec<Row>) {
    sort_devices(s, sort(s), &mut hidden);
    let mut groups = BTreeSet::new();
    for &i in &hidden {
        let d = &s.devices[i];
        if org.hidden_platforms.contains(d.platform.as_str()) {
            groups.insert((Level::Platform, platform_group(d.platform), d.platform.label().to_owned()));
        }
        if org.hidden_runtimes.contains(d.runtime_id.as_str()) {
            groups.insert((Level::Runtime, runtime_group(&d.runtime_id), crate::view::runtime_label(&d.runtime_id)));
        }
    }
    for (level, id, label) in groups {
        let in_group = |d: &DeviceInfo| platform_group(d.platform) == id || runtime_group(&d.runtime_id) == id;
        let count = hidden.iter().filter(|&&i| in_group(&s.devices[i])).count();
        rows.push(Row::Group(Header { id, level, label, count, collapsed: false, hidden: true }));
    }
    rows.extend(hidden.into_iter().map(Row::Device));
}

/// A query's rows: the matches, booted ones first, then the rest, best first, then the hidden
/// ones. Collapsed groups don't hide a match.
fn matches(s: &State, org: &Org, terms: &[String]) -> Vec<Row> {
    let mut found: Vec<(usize, bool, bool, u32)> =
        s.devices.iter().enumerate().filter_map(|(i, d)| score(d, terms).map(|sc| (i, org.hidden(s, d), up(s, d), sc))).collect();
    found.sort_by_key(|&(i, hid, up, sc)| (hid, !up, std::cmp::Reverse(sc), i));
    if found.is_empty() {
        return vec![Row::NoMatches];
    }
    let mut rows = Vec::new();
    let mut section = |key: &str, label: &str, of: Vec<usize>| {
        if !of.is_empty() {
            rows.push(Row::Section { key: key.into(), label: label.into() });
            rows.extend(of.into_iter().map(Row::Device));
        }
    };
    let pick = |hid: bool, running: bool| found.iter().filter(|f| f.1 == hid && (hid || f.2 == running)).map(|f| f.0).collect();
    section("group-booted", "Booted", pick(false, true));
    section("group-matches", "Not running", pick(false, false));
    section("group-hidden-matches", "Hidden", pick(true, false));
    rows
}

/// The devices as the list shows them, top to bottom (`State::devices` indices): what ↑ and ↓
/// move through.
pub fn order(s: &State) -> Vec<usize> {
    order_in(&rows(s))
}

/// Every device the list doesn't hide, in the sort's order with no sections: the tabs layout's
/// order (#1352, [`crate::tabs`]), where Booted is a filter, not a section.
pub fn sorted(s: &State) -> Vec<usize> {
    let org = Org::of(s);
    let mut out: Vec<usize> = (0..s.devices.len()).filter(|&i| !org.hidden(s, &s.devices[i])).collect();
    sort_devices(s, sort(s), &mut out);
    out
}

/// [`order`] of rows already worked out.
fn order_in(rows: &[Row]) -> Vec<usize> {
    rows.iter().filter_map(|r| if let Row::Device(i) = r { Some(*i) } else { None }).collect()
}

/// The device ↑ and ↓ have reached (a `State::devices` index), while the search field has
/// focus or a query: the one `Ui::highlight` names wherever the list has since moved
/// it (a boot finishing, a rescan), else the first match.
pub fn highlighted(s: &State) -> Option<usize> {
    if !search_in_use(s) {
        return None;
    }
    highlighted_in(s, &rows(s))
}

/// Whether the search field has focus or a query.
fn search_in_use(s: &State) -> bool {
    s.list.search.focused || !s.list.search.text.trim().is_empty()
}

/// [`highlighted`] over rows already worked out, as the view has them.
fn highlighted_in(s: &State, rows: &[Row]) -> Option<usize> {
    if !search_in_use(s) {
        return None;
    }
    let order = order_in(rows);
    let kept = s.list.highlight.as_deref().and_then(|u| order.iter().copied().find(|&i| s.devices[i].udid == u));
    kept.or_else(|| order.first().copied())
}

/// Pins the highlight to a device while the search is in use: the first match as it's first
/// shown (a query typed, the field focused), so a rescan that lists a better match before
/// Return (a farm lane's new AVD) doesn't change what Return boots (#571). A pinned device
/// that left the list gives way to the first one shown. Out of use, nothing is pinned.
pub fn keep_highlight(s: &mut State) {
    if !s.list.search.focused && s.list.search.text.trim().is_empty() {
        s.list.highlight = None;
        return;
    }
    let order = order(s);
    let listed = |u: &str| order.iter().any(|&i| s.devices[i].udid == u);
    if !s.list.highlight.as_deref().is_some_and(listed) {
        s.list.highlight = order.first().map(|&i| s.devices[i].udid.clone());
    }
}

/// The query changed: the highlight starts again on its first match.
pub fn query_changed(s: &mut State) {
    s.list.highlight = None;
    keep_highlight(s);
}

/// Moves the highlight `by` places through the list's order, stopping at either end, and scrolls
/// its row into view (it may not be built yet).
fn step(s: &mut State, by: isize, tx: &mut Tx) {
    let order = order(s);
    let Some(last) = order.len().checked_sub(1) else { return };
    let at = highlighted(s).and_then(|i| order.iter().position(|&o| o == i)).unwrap_or(0);
    let to = at.saturating_add_signed(by).min(last);
    let udid = s.devices[order[to]].udid.clone();
    tx.scroll_into_view(part_key("device-row", &udid));
    s.list.highlight = Some(udid);
}

/// A click on a row, or Return on it: selects the device, and boots it when it is shut down
/// (past admission, by the Boot button's path); `select_only` (⌥) never boots. A device out in
/// its own window is only brought forward there, even when it has stopped: its window says so,
/// and closing it brings the device back here to boot.
pub fn activate(s: &mut State, udid: &str, select_only: bool) {
    let boots = !select_only
        && !s.popouts.is_open(udid)
        && s.jobs.label(udid).is_none()
        && s.devices.iter().any(|d| d.udid == udid && d.state == DeviceState::Shutdown);
    if !select_only && s.popouts.is_open(udid) && s.devices.iter().any(|d| d.udid == udid && d.state == DeviceState::Shutdown) {
        s.status = Some(format!("{} stopped in its own window: close it to boot it here", s.device_name(udid)));
    }
    // A device's own view replaces a page of the fleet group (`SIMEE_LAYOUT=placed`, #1348).
    s.layouts.page = None;
    s.actions.push(Action::Select(udid.to_owned()));
    if boots {
        s.actions.push(Action::Boot(udid.to_owned()));
    }
}

/// Adds `id` to `list` when `on`, removes it otherwise.
fn set_in(list: &mut Vec<String>, id: &str, on: bool) {
    match (on, list.iter().position(|g| g == id)) {
        (true, None) => list.push(id.to_owned()),
        (false, Some(at)) => {
            list.remove(at);
        }
        _ => {}
    }
}

/// Collapses group `id` (or expands it); "Hidden" is collapsed until opened.
pub fn set_collapsed(s: &mut State, id: &str, collapsed: bool) {
    if id == HIDDEN {
        s.prefs.current.hidden_open = !collapsed;
    } else {
        set_in(&mut s.prefs.current.collapsed_groups, id, collapsed);
    }
}

/// A click on a group's header, or Return on it: collapses it, or expands it when collapsed.
pub fn toggle_group(s: &mut State, id: &str) {
    let collapsed = if id == HIDDEN { !s.prefs.current.hidden_open } else { s.prefs.current.collapsed_groups.iter().any(|g| g == id) };
    set_collapsed(s, id, !collapsed);
}

/// Tells the status bar where a hidden device or group went.
fn say_hidden(s: &mut State, what: &str) {
    s.status = Some(format!("{what} hidden: \"Hidden\" at the end of the list shows it again"));
}

/// Hides a device (by UDID or AVD name), or lists it again.
pub fn hide_device(s: &mut State, udid: &str, hide: bool) {
    set_in(&mut s.prefs.current.hidden_devices, udid, hide);
    if hide {
        let name = s.device_name(udid);
        say_hidden(s, &name);
    }
}

/// Hides a platform's or runtime's group with the devices in it, those scanned later too, or
/// lists it again.
pub fn hide_group(s: &mut State, id: &str, hide: bool) {
    set_in(&mut s.prefs.current.hidden_groups, id, hide);
    if hide {
        say_hidden(s, id.split_once(':').map_or(id, |(_, name)| name));
    }
}

/// The hide button's size on a device row and on a group header.
const ROW_EYE: f32 = 22.0;
const HEADER_EYE: f32 = 16.0;

/// A small icon button at a row's end: hides what the row is, or lists it again. The hide one
/// shows while the row has the pointer or focus (`shown` keeps it always there).
fn eye_button(key: String, hide: bool, what: &str, shown: bool, size: f32, t: Theme, on: impl Fn(&mut State) + 'static) -> El {
    let (glyph, verb) = if hide { (&icons::EYE_OFF, "Hide") } else { (&icons::EYE, "Show") };
    row()
        .key(key)
        .role("button")
        .label(format!("{verb} {what}"))
        .help(format!("{verb} {what} in the device list"))
        .size(size, size)
        .center()
        .radius(radius::SM)
        .hover(t.hover)
        .group_opacity(if shown { 1.0 } else { 0.0 }, 1.0)
        .on_press(on)
        .child(icon(glyph, size - 8.0).color(t.text_secondary))
}

/// A device row's hide button: "Hide" on a listed device, "Show" on one hidden itself (always
/// there, in the Hidden section), nothing on one only its hidden group holds (the group's line
/// lists it again).
pub fn device_eye(s: &State, d: &DeviceInfo, t: Theme) -> Option<El> {
    let udid = d.udid.clone();
    if hidden_itself(s, &d.udid) {
        return Some(eye_button(part_key("device-show", &d.udid), false, &display_name(d), true, ROW_EYE, t, move |s: &mut State| {
            hide_device(s, &udid, false)
        }));
    }
    if Org::of(s).flagged(d) {
        return None;
    }
    Some(eye_button(part_key("device-hide", &d.udid), true, &display_name(d), false, ROW_EYE, t, move |s: &mut State| {
        hide_device(s, &udid, true)
    }))
}

/// What a device row gains under its name's line: nothing in the plain list; in resource mode,
/// a running device's four sparklines ([`crate::resources::row_cells`]: CPU, memory, network and
/// energy, each in a fixed-size slot so nothing moves). The row grows by that line, and the
/// virtual list measures it once built.
pub fn row_extras(s: &State, d: &DeviceInfo, t: Theme) -> Option<El> {
    crate::resources::row_cells(s, d, t)
}

/// The sort control beside the search field: an icon button whose help and label name the sort
/// in use (accent-colored when it isn't the default), and whose press opens [`sort_menu`]. It
/// is there in every mode.
pub fn sort_button(s: &State, t: Theme) -> El {
    let now = sort(s);
    let tint = if now.id == SORTS[0].id { t.text_secondary } else { tok::accent(0, s.dark) };
    row()
        .key("sort-button")
        .role("button")
        .label(format!("Sort: {}", now.label))
        .help(format!("Sort: {}. Change how the devices in each group are ordered", now.label))
        .expanded(s.list.sort_menu)
        .focusable(true)
        .press_on_return()
        .size(SEARCH_HEIGHT, SEARCH_HEIGHT)
        .center()
        .radius(radius::SM)
        .fill(t.control_off)
        .hover(t.hover)
        .on_press(|s: &mut State| s.list.sort_menu = !s.list.sort_menu)
        .child(icon(&icons::SORT, 14.0).color(tint))
}

/// The sort menu, while it is open: one line per [`keys`] entry under the sort button, a check
/// on the one in use. A pick, a press outside it or Escape closes it.
pub fn sort_menu(s: &State, t: Theme) -> Option<El> {
    if !s.list.sort_menu {
        return None;
    }
    let now = sort(s).id;
    let mut menu = col()
        .key("sort-menu")
        .role("menu")
        .label("Sort devices")
        .anchored("sort-button", Side::Bottom, Align::Start, 4.0)
        .modal(true, |s: &mut State| s.list.sort_menu = false)
        .min_w(190.0)
        .padding(4.0)
        .gap(2.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(6.0, 18.0, rune::Color::BLACK.alpha(0.45));
    for k in keys(s) {
        let id = k.id;
        menu = menu.child(
            row()
                .key(format!("sort-option:{id}"))
                .role("menuitem")
                .label(k.label)
                .checked(id == now)
                .focusable(true)
                .press_on_return()
                .h(28.0)
                .px(8.0)
                .gap(6.0)
                .center_y()
                .radius(radius::SM)
                .hover(t.hover)
                .on_press(move |s: &mut State| set_sort(s, id))
                .child(text(if id == now { "✓" } else { "" }).font(type_::LABEL).color(t.text).w(12.0))
                .child(text(k.label).font(type_::LABEL).color(t.text)),
        );
    }
    Some(menu)
}

/// A group's header line: its chevron, label and device count; a press, Return, → and ← expand
/// and collapse it, and a platform's or runtime's hide button hides the group (a hidden group's
/// line, in "Hidden", has the one that lists it again).
fn group_header(h: &Header, t: Theme) -> El {
    let (font, color, pl, top, content) = match h.level {
        Level::Section => (type_::SECTION, t.text_secondary, 4.0, 10.0, 16.0),
        Level::Platform => (type_::LABEL, t.text, 6.0, 6.0, 18.0),
        Level::Runtime => (type_::MONO_CAPTION, t.text_secondary, 8.0, 0.0, 18.0),
    };
    let chevron = if h.collapsed { &icons::CHEVRON_RIGHT } else { &icons::CHEVRON_DOWN };
    let label = text(h.label.clone()).key(h.label_key()).font(font).color(color).grow(1.0).min_w(0.0).truncate();
    let count = text(h.count.to_string()).font(type_::MONO_CAPTION).color(t.text_secondary);
    let mut line = row().key(h.key()).w_full().h(content + top).pt(top).pl(pl).pr(2.0).gap(4.0).center_y().radius(radius::SM);
    let id = h.id.clone();
    if h.hidden {
        return line.child(label).child(count).child(eye_button(
            format!("group-show:{id}"),
            false,
            &h.label,
            true,
            HEADER_EYE,
            t,
            move |s: &mut State| hide_group(s, &id, false),
        ));
    }
    let (press, keys) = (id.clone(), id.clone());
    line = line
        .role("button")
        .label(format!("{}, {} devices", h.label, h.count))
        .expanded(!h.collapsed)
        .focusable(true)
        .press_on_return()
        .hover_group()
        .hover(t.hover)
        .on_press(move |s: &mut State| toggle_group(s, &press))
        .on_key(move |s: &mut State, k: &KeyEvent, tx: &mut Tx| {
            let to = match k.key {
                Key::Left => true,
                Key::Right => false,
                _ => return false,
            };
            set_collapsed(s, &keys, to);
            tx.request_poll();
            true
        })
        .child(icon(chevron, 11.0).color(t.text_secondary))
        .child(label)
        .child(count);
    // Every count ends in the same place: a section has no hide button, only its slot.
    line = if h.level == Level::Section {
        line.child(rune::el().w(HEADER_EYE).h(HEADER_EYE))
    } else {
        line.child(eye_button(format!("group-hide:{id}"), true, &h.label, false, HEADER_EYE, t, move |s: &mut State| {
            hide_group(s, &id, true)
        }))
    };
    line
}

/// One row of the list as the view builds it, when the list's virtual rows ask for it.
fn build(s: &State, r: &Row, highlighted: Option<usize>, t: Theme, clock: Option<f32>) -> El {
    match r {
        Row::Section { key, label } => {
            text(label.clone()).key(key.clone()).font(type_::SECTION).color(t.text_secondary).px(4.0).pt(10.0).pb(2.0)
        }
        Row::Group(h) => group_header(h, t),
        Row::NoMatches => text("No matches").key("devices-no-match").font(type_::BODY).color(t.text_secondary).padding(8.0),
        Row::Device(i) => crate::view::device_row(s, *i, highlighted == Some(*i), t, clock),
    }
}

/// A row's key: its device's or group's, never its place.
fn id_of<'a>(s: &'a State, r: &Row) -> Cow<'a, str> {
    Cow::Owned(match r {
        Row::Section { key, .. } => key.clone(),
        Row::Group(h) => h.key(),
        Row::NoMatches => "devices-no-match".into(),
        Row::Device(i) => part_key("device-row", &s.devices[*i].udid),
    })
}

/// The list: the scrolling pane between the search field and the New device button, holding
/// only the rows in or near its viewport however many devices there are.
pub fn view(s: &State, t: Theme, clock: Option<f32>) -> El {
    // The pointer over the list holds a resource sort's order still (`Resources::reorder`).
    let list = col().key("device-list").w_full().on_hover_change(|s: &mut State, inside: bool, _: &mut Tx| s.resources.hover = inside);
    let list = if s.devices.is_empty() {
        list.child(crate::empty_state::view(s, t))
    } else {
        let rows: Rc<[Row]> = rows(s).into();
        let highlighted = highlighted_in(s, &rows);
        let keyed = Rc::clone(&rows);
        let list = match crate::empty_state::waiting_line(s, t) {
            Some(line) => list.child(line),
            None => list,
        };
        list.child(col().key("device-rows").w_full().gap(2.0).growth(GrowthSpec::default()).virtual_rows(
            rows.len(),
            ROW_H,
            move |s: &State, i| id_of(s, &keyed[i]),
            move |s: &State, i| build(s, &rows[i], highlighted, t, clock),
        ))
    };
    list.scroll(ScrollSpec { stick_bottom: false }).shrink().grow(1.0).min_h(0.0)
}

/// The search field's keys, before its editor: ↑ ↓ move through the matches, Return acts on
/// the highlighted one (⌥Return selects only), Escape clears the query or leaves the field.
pub fn search_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    match k.key {
        Key::Escape if s.list.search.text.is_empty() => tx.blur(),
        Key::Escape => {
            s.list.search.clear();
            s.list.highlight = None;
        }
        Key::Down => step(s, 1, tx),
        Key::Up => step(s, -1, tx),
        Key::Enter => {
            let Some(i) = highlighted(s) else { return true };
            let udid = s.devices[i].udid.clone();
            activate(s, &udid, k.mods.alt);
            tx.request_poll();
        }
        _ => return false,
    }
    true
}

/// A focused row's keys, before focus navigation and its `press_on_return`: ⌥Return selects the
/// row's device and never boots it, whatever else has focus or is highlighted (#575, #594).
/// Plain Return is left to the row's press, which selects and boots as a click does, except on
/// the row of the device the stage shows: there typing goes to the device (#1959), since a click
/// on the row picks the device and leaves focus there, and Space or Return would press the row.
pub fn row_key(s: &mut State, udid: &str, k: &KeyEvent, tx: &mut Tx) -> bool {
    if k.key != Key::Enter || !k.mods.alt {
        let shown = s.selected.as_deref() == Some(udid) && (s.screen.is_some() || s.live.is_some());
        if shown && crate::keys::reaches_device(k, crate::keys::KeyFocus::SelectedRow) && crate::view::device_key(s, k, tx) {
            tx.request_poll();
            return true;
        }
        return false;
    }
    activate(s, udid, true);
    tx.request_poll();
    true
}

/// The window's keys for the list: ⌘K focuses the search field from anywhere, ⌘F while the
/// list has focus (elsewhere ⌘F is the 3D view's flip).
pub fn on_key(_: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    let plain = !k.mods.shift && !k.mods.alt;
    let find = k.key == Key::Command('f') && tx.focus_within("device-list");
    if plain && (k.key == Key::Command('k') || find) {
        tx.focus(SEARCH_KEY, true);
        return true;
    }
    false
}

/// The headless `list-booted` scene: the demo list with a phone of each platform running and an
/// AVD booting from here, all at the top under "Booted".
pub fn booted_scene(s: &mut State) {
    crate::demo(s);
    s.devices[3].state = DeviceState::Booting;
    // A boot from here that doesn't finish while the scene draws: its row and the stage show it.
    let (never, wait) = std::sync::mpsc::channel::<()>();
    let _ = s.jobs.start(
        "pixel_fold",
        crate::jobs::BOOTING,
        Box::new(move || {
            wait.recv().ok();
            Ok(())
        }),
        None,
    );
    std::mem::forget(never);
    s.selected = Some("pixel_fold".into());
    s.offline_screen = false;
}

/// The headless `list-search` scene: "17 26.5" typed, the iPhone 17s on iOS 26.5 matched, the
/// second highlighted.
pub fn search_scene(s: &mut State) {
    crate::demo(s);
    s.list.search = rune::TextEdit::new("17 26.5");
    s.list.highlight = Some("B2".into());
}

/// A farm host's devices: `n` of them across three iOS runtimes and two Android images, one in
/// eight running. Names don't sort in scan order, so the list's own order shows.
pub fn many_devices(n: usize) -> Vec<DeviceInfo> {
    use sim_core::form_factor::FormFactor;
    const IOS: [&str; 3] = ["iOS-26-5", "iOS-27-0", "iOS-18-6"];
    const IMAGES: [&str; 2] = ["android-36;google_apis", "android-35;google_apis"];
    (0..n)
        .map(|k| {
            // A prime stride scrambles the scan order against the names.
            let k = k * 7 % n.max(1);
            let state = if k % 8 == 3 { DeviceState::Booted } else { DeviceState::Shutdown };
            if k.is_multiple_of(3) {
                let image = IMAGES[k / 3 % IMAGES.len()];
                crate::android_info(&format!("lane-{k:03}"), FormFactor::Phone, image, state)
            } else {
                crate::info(&format!("U{k:03}"), &format!("iPhone farm {k:03}"), "iPhone-17", IOS[k / 3 % IOS.len()], state)
            }
        })
        .collect()
}

/// The headless `list-many` scene: 200 devices with a runtime and the booted section collapsed,
/// two devices and a platform's runtime hidden, so the headers, their counts, the Hidden line
/// and the scrolled-to-the-top list show together.
pub fn many_scene(s: &mut State) {
    crate::demo(s);
    s.devices = many_devices(200);
    s.selected = Some("U001".into());
    s.offline_screen = false;
    set_collapsed(s, &runtime_group("com.apple.CoreSimulator.SimRuntime.iOS-27-0"), true);
    set_collapsed(s, &platform_group(Platform::Android), true);
    hide_device(s, "U004", true);
    hide_device(s, "lane-003", true);
    hide_group(s, &runtime_group("com.apple.CoreSimulator.SimRuntime.iOS-18-6"), true);
    s.status = None;
}

/// The headless `list-sort` scene: the sort menu open over the many-devices list, on OS version.
pub fn sort_scene(s: &mut State) {
    many_scene(s);
    set_sort(s, "os");
    s.list.sort_menu = true;
}

/// [`many_scene`] in the light theme.
pub fn many_light_scene(s: &mut State) {
    many_scene(s);
    s.dark = false;
}

/// The device list's headless scenes.
pub static SCENES: &[crate::Scene] = &[
    ("list-booted", booted_scene),
    ("list-many", many_scene),
    ("list-many-light", many_light_scene),
    ("list-search", search_scene),
    ("list-sort", sort_scene),
];

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::form_factor::FormFactor;

    fn state(devices: Vec<DeviceInfo>) -> State {
        let mut s = crate::init();
        s.offline = true;
        s.actions.clear();
        s.devices = devices;
        s
    }

    fn names(s: &State) -> Vec<String> {
        order(s).into_iter().map(|i| s.devices[i].name.clone()).collect()
    }

    fn demo() -> State {
        let mut s = crate::init();
        crate::demo(&mut s);
        s
    }

    /// Booted and booting devices come first, under their own header, above every platform and
    /// runtime group; the rest keep their groups.
    #[test]
    fn booted_and_booting_devices_are_listed_first() {
        let mut s = demo();
        s.devices[3].state = DeviceState::Booting; // iPhone 18 Pro, iOS 27.0
        let rows = rows(&s);
        let group = |r: &Row| match r {
            Row::Group(h) => Some((h.id.clone(), h.level, h.label.clone(), h.count)),
            _ => None,
        };
        assert_eq!(group(&rows[0]), Some((BOOTED.into(), Level::Section, "Booted".into(), 3)));
        let first: Vec<&str> = rows[1..4].iter().map(|r| if let Row::Device(i) = r { s.devices[*i].name.as_str() } else { "-" }).collect();
        assert_eq!(first, ["iPhone 17", "iPhone 18 Pro", "pixel_9"], "booted, booting, then Android's booted");
        assert_eq!(group(&rows[4]), Some((NOT_RUNNING.into(), Level::Section, "Not running".into(), s.devices.len() - 3)));
        assert_eq!(group(&rows[5]), Some(("platform:ios".into(), Level::Platform, "iOS".into(), 5)));
        assert_eq!(group(&rows[6]).map(|g| (g.1, g.2)), Some((Level::Runtime, "iOS 26.5".into())));
        let android = rows.iter().position(|r| group(r).is_some_and(|g| g.0 == "platform:android")).expect("android group");
        assert!(!rows[android..].contains(&Row::Device(0)), "a booted device isn't listed again in its group");
        // A boot from here counts before the service says so.
        let (_gate, wait) = std::sync::mpsc::channel::<()>();
        s.jobs
            .start(
                "wear_round",
                crate::jobs::BOOTING,
                Box::new(move || {
                    wait.recv().ok();
                    Ok(())
                }),
                None,
            )
            .expect("start");
        assert_eq!(names(&s)[..4], ["iPhone 17", "iPhone 18 Pro", "pixel_9", "wear_round"]);
    }

    fn avd(name: &str, form_factor: FormFactor, state: DeviceState) -> DeviceInfo {
        crate::android_info(name, form_factor, "android-36;google_apis", state)
    }

    #[test]
    fn pix9_finds_acceptance_pixel_9_first() {
        let mut s = state(vec![
            avd("pixel_fold", FormFactor::Foldable, DeviceState::Shutdown),
            avd("amslot-19-pixel", FormFactor::Phone, DeviceState::Shutdown),
            avd("acceptance-pixel-9", FormFactor::Phone, DeviceState::Shutdown),
            avd("pixel_tablet", FormFactor::Tablet, DeviceState::Shutdown),
        ]);
        s.list.search = rune::TextEdit::new("pix9");
        assert_eq!(names(&s), ["acceptance-pixel-9"]);
        s.list.search = rune::TextEdit::new("pix");
        assert_eq!(names(&s), ["pixel_fold", "pixel_tablet", "amslot-19-pixel", "acceptance-pixel-9"], "prefixes rank above word starts");
    }

    #[test]
    fn seventeen_on_26_5_finds_the_iphone_17s_on_ios_26_5() {
        let mut s = demo();
        s.list.search = rune::TextEdit::new("17 26.5");
        assert_eq!(names(&s), ["iPhone 17", "iPhone 17 Pro Max"]);
        assert_eq!(rows(&s)[0], Row::Section { key: "group-booted".into(), label: "Booted".into() }, "the booted one first");
        assert!(rows(&s).iter().all(|r| !matches!(r, Row::Group(_))), "a query lists matches, not groups");
        s.list.search = rune::TextEdit::new("watch");
        assert_eq!(names(&s), ["Apple Watch Series 10 (46mm)", "wear_round"], "a form factor matches too");
        s.list.search = rune::TextEdit::new("nothing-like-it");
        assert_eq!(rows(&s), [Row::NoMatches]);
    }

    /// Booted devices stay above better matches that aren't running.
    #[test]
    fn booted_matches_rank_above_the_rest() {
        let mut s = state(vec![
            avd("pixel", FormFactor::Phone, DeviceState::Shutdown),
            avd("old-pixel-phone", FormFactor::Phone, DeviceState::Booted),
        ]);
        s.list.search = rune::TextEdit::new("pixel");
        assert_eq!(names(&s), ["old-pixel-phone", "pixel"]);
    }

    #[test]
    fn a_shut_down_device_boots_on_click_and_option_selects_only() {
        let mut s = demo();
        activate(&mut s, "B2", false);
        assert_eq!(s.actions, [Action::Select("B2".into()), Action::Boot("B2".into())]);
        s.actions.clear();
        activate(&mut s, "B2", true);
        assert_eq!(s.actions, [Action::Select("B2".into())], "⌥ selects only");
        s.actions.clear();
        activate(&mut s, "A1", false);
        assert_eq!(s.actions, [Action::Select("A1".into())], "a booted device is only selected");
    }

    // ---- Groups, hiding and many devices (#277) ----

    fn many() -> State {
        let mut s = crate::init();
        s.offline = true;
        s.actions.clear();
        s.devices = many_devices(200);
        s
    }

    fn headers(s: &State) -> Vec<(String, usize, bool)> {
        rows(s).into_iter().filter_map(|r| if let Row::Group(h) = r { Some((h.id, h.count, h.collapsed)) } else { None }).collect()
    }

    fn udids(s: &State) -> Vec<String> {
        order(s).into_iter().map(|i| s.devices[i].udid.clone()).collect()
    }

    /// A group's devices go by name, whatever order the scan lists them in, so a rescan or a
    /// device added elsewhere moves nothing else.
    #[test]
    fn devices_keep_their_order_across_rescans() {
        let mut s = many();
        let before = udids(&s);
        assert_eq!(before.len(), 200);
        s.devices.reverse();
        assert_eq!(udids(&s), before, "scan order doesn't show");
        let new = crate::info("Z999", "iPhone farm 999", "iPhone-17", "iOS-26-5", DeviceState::Shutdown);
        s.devices.insert(40, new);
        let mut after = udids(&s);
        after.retain(|u| u != "Z999");
        assert_eq!(after, before, "a new device lands in its place and nothing else moves");
        // Within a group: by name.
        let ios_26: Vec<&str> = order(&s)
            .into_iter()
            .map(|i| &s.devices[i])
            .filter(|d| d.runtime_id.ends_with("iOS-26-5") && d.state == DeviceState::Shutdown)
            .map(|d| d.name.as_str())
            .collect();
        assert!(ios_26.windows(2).all(|w| w[0].to_lowercase() <= w[1].to_lowercase()), "{ios_26:?}");
    }

    #[test]
    fn collapsing_a_group_leaves_its_header_and_count() {
        let mut s = many();
        let all = order(&s).len();
        let ios = platform_group(Platform::Ios);
        let count = headers(&s).into_iter().find(|h| h.0 == ios).expect("iOS group").1;
        toggle_group(&mut s, &ios);
        assert_eq!(headers(&s).into_iter().find(|h| h.0 == ios), Some((ios.clone(), count, true)), "the header stays, with its count");
        assert_eq!(order(&s).len(), all - count, "its runtimes and devices are gone");
        assert!(headers(&s).iter().all(|h| !h.0.starts_with("runtime:com.apple")), "so are the runtime headers");
        toggle_group(&mut s, &ios);
        assert_eq!(order(&s).len(), all);
        // Sections collapse too.
        toggle_group(&mut s, BOOTED);
        assert!(order(&s).iter().all(|&i| !up(&s, &s.devices[i])), "Booted is collapsed");
        toggle_group(&mut s, NOT_RUNNING);
        assert!(order(&s).is_empty() && headers(&s).len() == 2);
    }

    #[test]
    fn a_hidden_device_is_under_hidden_and_one_click_from_listed() {
        let mut s = many();
        let all = order(&s).len();
        hide_device(&mut s, "U001", true);
        assert_eq!(order(&s).len(), all - 1, "out of the list");
        let hidden_header = |s: &State| headers(s).into_iter().find(|h| h.0 == HIDDEN);
        assert_eq!(hidden_header(&s), Some((HIDDEN.into(), 1, true)), "Hidden (1), closed");
        assert!(s.status.as_deref().is_some_and(|m| m.contains("hidden")), "the status says where it went");
        toggle_group(&mut s, HIDDEN);
        assert_eq!(hidden_header(&s).map(|h| h.2), Some(false));
        let rows = rows(&s);
        assert_eq!(rows.last(), Some(&Row::Device(s.devices.iter().position(|d| d.udid == "U001").unwrap())), "listed at the end");
        hide_device(&mut s, "U001", false);
        assert_eq!(order(&s).len(), all);
        assert!(hidden_header(&s).is_none(), "no Hidden header without hidden devices");
    }

    #[test]
    fn a_hidden_group_hides_the_devices_scanned_into_it_later() {
        let mut s = many();
        let runtime = "com.apple.CoreSimulator.SimRuntime.iOS-18-6";
        let id = runtime_group(runtime);
        // The runtime's booted devices stay listed (pinned); the rest are hidden.
        let in_runtime = s.devices.iter().filter(|d| d.runtime_id == runtime && d.state != DeviceState::Booted).count();
        assert!(in_runtime > 10);
        hide_group(&mut s, &id, true);
        assert_eq!(headers(&s).into_iter().find(|h| h.0 == HIDDEN).map(|h| h.1), Some(in_runtime));
        assert!(order(&s).iter().all(|&i| s.devices[i].runtime_id != runtime || s.devices[i].state == DeviceState::Booted));
        s.devices.push(crate::info("N1", "iPhone new", "iPhone-17", "iOS-18-6", DeviceState::Shutdown));
        assert_eq!(headers(&s).into_iter().find(|h| h.0 == HIDDEN).map(|h| h.1), Some(in_runtime + 1), "the new one is hidden too");
        s.prefs.current.hidden_open = true;
        let chips: Vec<Header> =
            rows(&s).into_iter().filter_map(|r| if let Row::Group(h) = r { Some(h) } else { None }).filter(|h| h.hidden).collect();
        assert_eq!(chips.len(), 1);
        assert_eq!((chips[0].id.as_str(), chips[0].count, chips[0].label.as_str()), (id.as_str(), in_runtime + 1, "iOS 18.6"));
        hide_group(&mut s, &id, false);
        assert!(headers(&s).iter().all(|h| h.0 != HIDDEN));
    }

    /// A query finds a device whichever group holds it: collapsed, or hidden (listed last, under
    /// Hidden).
    #[test]
    fn search_reaches_collapsed_and_hidden_groups() {
        let mut s = many();
        for id in [platform_group(Platform::Ios), platform_group(Platform::Android), NOT_RUNNING.to_owned(), BOOTED.to_owned()] {
            toggle_group(&mut s, &id);
        }
        assert!(order(&s).is_empty(), "everything is collapsed");
        hide_device(&mut s, "lane-006", true);
        s.list.search = rune::TextEdit::new("lane-006");
        assert_eq!(udids(&s), ["lane-006"], "a hidden device is found");
        assert!(matches!(rows(&s).as_slice(), [Row::Section { label, .. }, Row::Device(_)] if label == "Hidden"));
        s.list.search = rune::TextEdit::new("lane-01");
        let found = udids(&s);
        assert!(found.len() >= 5 && found.contains(&"lane-012".to_owned()), "{found:?}: in a collapsed group");
        s.list.search = rune::TextEdit::new("lane");
        let found = udids(&s);
        assert_eq!(found.last().map(String::as_str), Some("lane-006"), "hidden matches come last");
        assert!(found.len() > 60);
    }

    /// Collapsed and hidden groups, and hidden devices, are in the settings file: a new window
    /// lists them the same.
    #[test]
    fn collapse_and_hide_persist_across_restarts() {
        let dir = std::env::temp_dir().join(format!("simee-list-{}", std::process::id()));
        let file = dir.join("desktop.json");
        let mut s = many();
        s.prefs = crate::settings::Store::open(file.clone());
        let ios = platform_group(Platform::Ios);
        toggle_group(&mut s, &ios);
        toggle_group(&mut s, BOOTED);
        hide_device(&mut s, "lane-003", true);
        hide_group(&mut s, &runtime_group("system-images;android-35;google_apis;arm64-v8a"), true);
        toggle_group(&mut s, HIDDEN);
        let shown = rows(&s);
        s.prefs.tick(0.0);
        s.prefs.tick(10.0);
        let text = std::fs::read_to_string(&file).expect("written after the debounce");
        for want in ["platform:ios", "\"booted\"", "lane-003", "runtime:system-images;android-35", "\"hidden_open\": true"] {
            assert!(text.contains(want), "{want} in {text}");
        }
        let mut again = many();
        again.prefs = crate::settings::Store::open(file);
        assert_eq!(rows(&again), shown, "the same list after a restart");
        assert!(headers(&again).iter().any(|h| h.0 == ios && h.2));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_settings_file_from_before_the_groups_lists_everything() {
        let old =
            crate::settings::parse(r#"{"version": 1, "collapsed_groups": ["platform:ios"], "hidden_devices": ["U001"]}"#).expect("parses");
        assert!(old.hidden_groups.is_empty() && !old.hidden_open, "the new fields take their defaults");
    }

    // ---- The window ----

    use rune::{Env, Runtime};

    fn window(mut s: State) -> Runtime<State> {
        s.offline_screen = false;
        let mut rt = Runtime::new(s, crate::view::view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.on_key = Some(crate::on_key);
        rt.frame(0.0);
        rt
    }

    fn built_rows(rt: &Runtime<State>) -> Vec<String> {
        rt.elements().into_iter().filter_map(|e| e.key).filter(|k| k.starts_with("device-row:")).collect()
    }

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
    }

    /// 200 devices build a screenful of rows, not 200, and the list stays within its pane.
    #[test]
    fn two_hundred_devices_build_only_a_screenful_of_rows() {
        let rt = window(many());
        let built = built_rows(&rt);
        assert!(!built.is_empty(), "the first rows are there");
        // The window is 870 points high: about 25 rows fit; Rune builds the viewport and its
        // overscan, not the list.
        assert!(built.len() < 120, "built {} of 200 rows", built.len());
        assert!(rt.find("device-row:lane-198").is_none(), "a row far down isn't built");
        let (_, list) = (0, rt.presented("device-list").expect("the list").0);
        assert!(list[3] < 870.0, "the list fits the window: {list:?}");
        // The pinned controls stay where #602 put them.
        assert!(rt.find("new-device-button").is_some() && rt.find("resources-toggle").is_some());
    }

    /// ↓ through a long list scrolls each match into view, built on the way.
    #[test]
    fn the_arrows_scroll_rows_into_view_through_a_virtual_list() {
        let mut rt = window(many());
        rt.key(KeyEvent { key: Key::Command('k'), mods: rune::Mods { cmd: true, ..rune::Mods::default() } });
        for c in "farm".chars() {
            rt.key(KeyEvent::from(Key::Text(c.to_string())));
        }
        settle(&mut rt);
        let order = udids(&rt.state);
        assert!(order.len() > 100);
        for _ in 0..80 {
            rt.key(KeyEvent::from(Key::Down));
            settle(&mut rt);
        }
        let at = order[80].clone();
        assert_eq!(rt.state.list.highlight.as_deref(), Some(at.as_str()));
        let key = crate::view::row_key("device-row", &at);
        let ([_, y, _, h], _) = rt.presented(&key).expect("the highlighted row is built after the scroll");
        let ([_, ly, _, lh], _) = rt.presented("device-list").expect("the list");
        assert!(y >= ly && y + h <= ly + lh, "{key} at {y} in the list {ly}..{}", ly + lh);
        assert!(built_rows(&rt).len() < 120);
    }

    /// A row that scrolled into the built window is the same row as ever: right-click opens
    /// its device's menu, Return boots it and ⌥Return only selects it.
    #[test]
    fn row_keys_and_the_menu_work_on_virtualized_rows() {
        let mut rt = window(many());
        let far = "lane-150";
        let key = crate::view::row_key("device-row", far);
        assert!(rt.find(&key).is_none(), "not built at first");
        rt.update(|_, tx| tx.scroll_into_view(key.clone()));
        settle(&mut rt);
        let (x, y) = rt.find(&key).expect("scrolled to, so built");
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        settle(&mut rt);
        let open = rt.state.device_menu.open.as_ref().expect("the menu opened");
        assert_eq!((open.udid.as_str(), open.place), (far, crate::device_menu::Place::Row));
        assert!(rt.find("device-menu").is_some(), "drawn");
        rt.key(KeyEvent::from(Key::Escape));
        settle(&mut rt);
        assert!(rt.find("device-menu").is_none());
    }

    /// Return and ⌥Return on a virtualized row that has focus.
    #[test]
    fn return_and_option_return_work_on_virtualized_rows() {
        let mut rt = window(many());
        let far = "lane-150";
        let key = crate::view::row_key("device-row", far);
        rt.update(|_, tx| tx.scroll_into_view(key.clone()));
        settle(&mut rt);
        assert!(rt.find(&key).is_some(), "scrolled to, so built");
        rt.update(|_, tx| tx.focus(key.clone(), false));
        settle(&mut rt);
        rt.state.actions.clear();
        rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods { alt: true, ..rune::Mods::default() } });
        settle(&mut rt);
        assert_eq!(rt.state.actions, [Action::Select(far.into())], "⌥Return selects only");
        rt.state.actions.clear();
        rt.key(KeyEvent::from(Key::Enter));
        settle(&mut rt);
        assert_eq!(rt.state.actions, [Action::Select(far.into()), Action::Boot(far.into())], "Return selects and boots");
    }

    /// A header's press collapses its group, the hide button hides it, Hidden's header opens it
    /// and a device's show button lists it again, all through the settings.
    #[test]
    fn headers_and_buttons_drive_collapse_and_hide() {
        let mut rt = window(many());
        let booted = rt.state.devices.iter().find(|d| d.state == DeviceState::Booted).expect("a booted device").udid.clone();
        let booted_row = crate::view::row_key("device-row", &booted);
        assert!(rt.find(&booted_row).is_some());
        let pressed = |rt: &mut Runtime<State>, key: &str| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is drawn"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            settle(rt);
        };
        pressed(&mut rt, "group:booted");
        assert_eq!(rt.state.prefs.current.collapsed_groups, ["booted"]);
        assert!(rt.find(&booted_row).is_none(), "its devices left the list");
        pressed(&mut rt, "group:booted");
        assert!(rt.state.prefs.current.collapsed_groups.is_empty());
        assert!(rt.find(&booted_row).is_some(), "and are back");
        // Collapse with the keyboard: ← on a focused header.
        rt.update(|_, tx| tx.focus("group:not-running", false));
        settle(&mut rt);
        rt.key(KeyEvent::from(Key::Left));
        settle(&mut rt);
        assert_eq!(rt.state.prefs.current.collapsed_groups, ["not-running"]);
        rt.key(KeyEvent::from(Key::Right));
        settle(&mut rt);
        assert!(rt.state.prefs.current.collapsed_groups.is_empty());
        // Hide a device by its row's button, then list it again from Hidden.
        let listed = udids(&rt.state);
        let first =
            listed.iter().find(|u| rt.state.devices.iter().any(|d| &d.udid == *u && d.state == DeviceState::Shutdown)).unwrap().clone();
        rt.update(|_, tx| tx.scroll_into_view(crate::view::row_key("device-row", &first)));
        settle(&mut rt);
        pressed(&mut rt, &crate::view::row_key("device-hide", &first));
        assert_eq!(rt.state.prefs.current.hidden_devices, std::slice::from_ref(&first));
        assert!(rt.find(&crate::view::row_key("device-row", &first)).is_none(), "out of the list");
        rt.update(|_, tx| tx.scroll_into_view("group:hidden"));
        settle(&mut rt);
        pressed(&mut rt, "group:hidden");
        assert!(rt.state.prefs.current.hidden_open);
        rt.update(|_, tx| tx.scroll_into_view(crate::view::row_key("device-row", &first)));
        settle(&mut rt);
        pressed(&mut rt, &crate::view::row_key("device-show", &first));
        assert!(rt.state.prefs.current.hidden_devices.is_empty());
        assert_eq!(udids(&rt.state), listed, "listed again, where it was");
        rt.update(|_, tx| tx.scroll_into_view(crate::view::row_key("device-row", &first)));
        settle(&mut rt);
        assert!(rt.find(&crate::view::row_key("device-row", &first)).is_some(), "and drawn");
    }

    /// The list-many scene draws, and a long list's rows stay inside the sidebar.
    #[test]
    fn the_many_scene_shows_headers_counts_and_the_hidden_line() {
        let mut s = crate::init();
        many_scene(&mut s);
        let rt = window(s);
        assert!(rt.find("group:booted").is_some() && rt.find("group:not-running").is_some());
        let sidebar = rt.presented("sidebar").expect("sidebar").0;
        for key in built_rows(&rt) {
            let ([x, _, w, _], _) = rt.presented(&key).expect("built");
            assert!(x >= sidebar[0] && x + w <= sidebar[0] + sidebar[2] + 0.5, "{key} inside the sidebar");
        }
    }

    // ---- Sorting and names (#701, part 1) ----

    fn shutdown(udid: &str, name: &str, runtime: &str) -> DeviceInfo {
        crate::info(udid, name, "iPhone-17", runtime, DeviceState::Shutdown)
    }

    fn group_names(s: &State, id: &str) -> Vec<String> {
        let mut inside = false;
        let mut out = Vec::new();
        for r in rows(s) {
            match r {
                Row::Group(h) => inside = h.id == id,
                Row::Device(i) if inside => out.push(display_name(&s.devices[i])),
                _ => {}
            }
        }
        out
    }

    fn select(s: &mut State, udid: &str) {
        s.selected = Some(udid.into());
        note_focus(s);
    }

    fn five() -> State {
        state(vec![
            shutdown("1", "Charlie", "iOS-26-5"),
            shutdown("2", "alpha", "iOS-26-5"),
            shutdown("3", "Bravo", "iOS-26-5"),
            shutdown("4", "Delta", "iOS-27-0"),
            shutdown("5", "Echo", "iOS-18-6"),
        ])
    }

    #[test]
    fn the_default_sort_is_most_recently_focused() {
        let mut s = five();
        assert_eq!(sort(&s).id, "recent");
        assert_eq!(s.prefs.current.device_sort, "", "the default is the empty setting");
        let g = runtime_group("com.apple.CoreSimulator.SimRuntime.iOS-26-5");
        assert_eq!(group_names(&s, &g), ["alpha", "Bravo", "Charlie"], "nothing focused yet: by name");
        select(&mut s, "3");
        select(&mut s, "1");
        assert_eq!(group_names(&s, &g), ["Charlie", "Bravo", "alpha"], "the last focused first, then the one before; the rest by name");
        select(&mut s, "3");
        assert_eq!(group_names(&s, &g), ["Bravo", "Charlie", "alpha"]);
        // Selecting what is already the latest records nothing new.
        let before = s.prefs.current.device_focus.clone();
        note_focus(&mut s);
        assert_eq!(s.prefs.current.device_focus, before);
    }

    #[test]
    fn focus_is_noted_for_listed_devices_only_and_pruned() {
        let mut s = five();
        s.selected = Some("gone".into());
        note_focus(&mut s);
        assert!(s.prefs.current.device_focus.is_empty(), "a device that isn't listed isn't recorded");
        s.prefs.current.device_focus = (0..40).map(|n| (format!("old-{n}"), n + 1)).collect();
        select(&mut s, "2");
        assert_eq!(s.prefs.current.device_focus.keys().collect::<Vec<_>>(), ["2"], "the record forgets devices that left");
        assert_eq!(s.prefs.current.device_focus["2"], 41, "one above the latest");
    }

    #[test]
    fn alphabetical_ignores_case_and_focus() {
        let mut s = five();
        select(&mut s, "1");
        set_sort(&mut s, "name");
        let g = runtime_group("com.apple.CoreSimulator.SimRuntime.iOS-26-5");
        assert_eq!(group_names(&s, &g), ["alpha", "Bravo", "Charlie"]);
        // Booted devices sort across platforms.
        s.devices.push(avd("zulu", FormFactor::Phone, DeviceState::Booted));
        s.devices.push(crate::info("6", "Yankee", "iPhone-17", "iOS-26-5", DeviceState::Booted));
        s.devices.push(avd("ace", FormFactor::Phone, DeviceState::Booted));
        assert_eq!(group_names(&s, BOOTED), ["ace", "Yankee", "zulu"]);
    }

    #[test]
    fn os_version_puts_the_newest_runtime_first() {
        let mut s = five();
        s.devices.push(avd("a-34", FormFactor::Phone, DeviceState::Shutdown));
        s.devices.last_mut().unwrap().runtime_id = "system-images;android-34;google_apis;arm64-v8a".into();
        s.devices.push(avd("b-36", FormFactor::Phone, DeviceState::Shutdown));
        s.devices.last_mut().unwrap().runtime_id = "system-images;android-36;google_apis;arm64-v8a".into();
        let runtimes = |s: &State| -> Vec<String> {
            rows(s)
                .into_iter()
                .filter_map(|r| if let Row::Group(h) = r { Some(h) } else { None })
                .filter(|h| h.level == Level::Runtime)
                .map(|h| h.label)
                .collect()
        };
        assert_eq!(runtimes(&s), ["iOS 18.6", "iOS 26.5", "iOS 27.0", "Android 34 · google_apis", "Android 36 · google_apis"], "by id");
        set_sort(&mut s, "os");
        assert_eq!(
            runtimes(&s),
            ["iOS 27.0", "iOS 26.5", "iOS 18.6", "Android 36 · google_apis", "Android 34 · google_apis"],
            "newest first; iOS above Android still"
        );
        // In Booted, where runtimes mix.
        for d in &mut s.devices {
            d.state = DeviceState::Booted;
        }
        assert_eq!(group_names(&s, BOOTED)[..3], ["Delta", "alpha", "Bravo"], "27.0, then 26.5 by name");
        assert_eq!(os_version("com.apple.CoreSimulator.SimRuntime.iOS-26-5"), [26, 5]);
        assert_eq!(os_version("system-images;android-36;google_apis;arm64-v8a"), [36]);
        assert!(os_version("x").is_empty());
    }

    #[test]
    fn platform_groups_ios_before_android_then_sub_platform() {
        let mut s = state(vec![
            avd("aaa", FormFactor::Phone, DeviceState::Booted),
            avd("wear", FormFactor::Watch, DeviceState::Booted),
            crate::info("1", "zzz", "iPhone-17", "iOS-26-5", DeviceState::Booted),
            crate::info("2", "ipad", "iPad-Pro-11-inch-M4", "iOS-26-5", DeviceState::Booted),
        ]);
        set_sort(&mut s, "name");
        assert_eq!(group_names(&s, BOOTED), ["aaa", "ipad", "wear", "zzz"]);
        set_sort(&mut s, "platform");
        let sub: Vec<String> =
            order(&s).iter().map(|&i| format!("{}:{}", s.devices[i].platform.label(), display_name(&s.devices[i]))).collect();
        assert_eq!(
            sub,
            ["iOS:zzz", "iOS:ipad", "Android:aaa", "Android:wear"].map(String::from),
            "iPadOS after plain iOS, Wear OS after Android's own"
        );
    }

    /// Whatever the key, equal devices fall to the name and UDID: a rescan in another order
    /// changes nothing.
    #[test]
    fn every_sort_is_stable_under_rescans() {
        let mut s = many();
        for k in keys(&s) {
            set_sort(&mut s, k.id);
            select(&mut s, "U004");
            let before = udids(&s);
            s.devices.reverse();
            assert_eq!(udids(&s), before, "{} sorts the same after a rescan", k.id);
        }
    }

    /// A key that resource mode would add: any function over the state and two devices.
    #[test]
    fn a_new_key_sorts_through_the_same_path() {
        fn by_udid_length(_: &State, d: &DeviceInfo) -> Vec<Part> {
            vec![Part::Num(-i64::try_from(d.udid.len()).unwrap())]
        }
        static KEY: SortKey = SortKey { id: "length", label: "Length", rank: by_udid_length, runtime: runtimes_by_id };
        let s = state(vec![shutdown("a", "A", "iOS-26-5"), shutdown("ccc", "C", "iOS-26-5"), shutdown("bb", "B", "iOS-26-5")]);
        let mut all = vec![0, 1, 2];
        sort_devices(&s, &KEY, &mut all);
        assert_eq!(all, [1, 2, 0]);
        // Until a mode offers the key, a saved id sorts as the default, and is kept.
        let mut s = s;
        s.prefs.current.device_sort = "cpu".into();
        assert_eq!(sort(&s).id, "recent");
        assert_eq!(s.prefs.current.device_sort, "cpu");
    }

    #[test]
    fn rows_show_names_and_fall_back_to_the_device_type_then_the_udid() {
        let uuid = "68223C58-1A2B-4C3D-8E4F-0123456789AB";
        let mut d = crate::info(uuid, uuid, "iPhone-17-Pro", "iOS-26-5", DeviceState::Shutdown);
        assert_eq!(display_name(&d), "iPhone 17 Pro", "a UDID as the name");
        d.name = "  ".into();
        assert_eq!(display_name(&d), "iPhone 17 Pro", "no name");
        d.name = "Build phone".into();
        assert_eq!(display_name(&d), "Build phone", "a name is kept");
        d.name = String::new();
        d.device_type_id = String::new();
        assert_eq!(display_name(&d), uuid, "the UDID when nothing else is known");
        let mut avd = avd("lane-1", FormFactor::Phone, DeviceState::Shutdown);
        avd.name = String::new();
        assert_eq!(display_name(&avd), "lane-1", "an AVD with no name is its id");
    }

    #[test]
    fn the_list_draws_names_for_unnamed_devices_and_finds_them() {
        let uuid = "68223C58-1A2B-4C3D-8E4F-0123456789AB";
        let mut s = state(vec![crate::info(uuid, uuid, "iPhone-17-Pro", "iOS-26-5", DeviceState::Shutdown)]);
        s.list.search = rune::TextEdit::new("17 pro");
        assert_eq!(order(&s), [0], "found by the name it is shown under");
        s.list.search = rune::TextEdit::default();
        let rt = window(s);
        let row = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(&format!("device-row:{uuid}"))).expect("row");
        assert_eq!(row.label.as_deref().map(|l| l.starts_with("iPhone 17 Pro,")), Some(true), "{:?}", row.label);
    }

    #[test]
    fn sort_and_focus_persist_across_restarts() {
        let dir = std::env::temp_dir().join(format!("simee-sort-{}", std::process::id()));
        let file = dir.join("desktop.json");
        let mut s = five();
        s.prefs = crate::settings::Store::open(file.clone());
        select(&mut s, "3");
        select(&mut s, "1");
        set_sort(&mut s, "os");
        s.prefs.tick(0.0);
        s.prefs.tick(10.0);
        let mut again = five();
        again.prefs = crate::settings::Store::open(file.clone());
        assert_eq!(sort(&again).id, "os");
        assert_eq!(again.prefs.current.device_focus, s.prefs.current.device_focus);
        set_sort(&mut again, "recent");
        let g = runtime_group("com.apple.CoreSimulator.SimRuntime.iOS-26-5");
        assert_eq!(group_names(&again, &g), ["Charlie", "Bravo", "alpha"], "the focus order came back");
        again.prefs.flush();
        assert!(!std::fs::read_to_string(&file).unwrap().contains("\"os\""), "the default is the empty setting");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn the_sort_control_is_always_there_and_its_menu_picks() {
        let mut rt = window(many());
        assert!(rt.find("sort-button").is_some(), "under the search field");
        let ([sx, sy, sw, sh], _) = rt.presented(SEARCH_KEY).expect("search");
        let ([bx, by, _, bh], _) = rt.presented("sort-button").expect("button");
        let ([_, ly, ..], _) = rt.presented("device-list").expect("list");
        assert!(bx >= sx + sw && (by - sy).abs() < 1.0 && bh == sh, "beside the search field, as tall");
        assert!(by + bh < ly, "above the list");
        let press = |rt: &mut Runtime<State>, key: &str| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is drawn"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            settle(rt);
        };
        assert!(rt.find("sort-menu").is_none());
        press(&mut rt, "sort-button");
        assert!(rt.find("sort-menu").is_some());
        for id in ["recent", "name", "os", "platform"] {
            assert!(rt.find(&format!("sort-option:{id}")).is_some(), "{id} is offered");
        }
        press(&mut rt, "sort-option:name");
        assert!(rt.find("sort-menu").is_none(), "a pick closes it");
        assert_eq!(rt.state.prefs.current.device_sort, "name");
        let label = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("sort-button")).and_then(|e| e.label);
        assert_eq!(label.as_deref(), Some("Sort: Alphabetical"), "the button names the sort in use");
        press(&mut rt, "sort-button");
        rt.key(KeyEvent::from(Key::Escape));
        settle(&mut rt);
        assert!(rt.find("sort-menu").is_none(), "Escape closes it");
        // The rows follow: alphabetical in the first group.
        let first = udids(&rt.state);
        assert_eq!(first[0], "U011", "the booted iPhone farm 011 first by name");
    }

    /// Clicking a row focuses it: it goes first in its group by recency.
    #[test]
    fn selecting_a_device_moves_it_to_the_top_of_its_group() {
        let mut s = five();
        let g = runtime_group("com.apple.CoreSimulator.SimRuntime.iOS-26-5");
        s.prefs.current.device_focus.clear();
        let mut rt = window(s);
        rt.poll = Some(crate::poll);
        rt.state.actions.push(Action::Select("1".into()));
        rt.state.actions.push(Action::Select("3".into()));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.selected.as_deref(), Some("3"));
        assert_eq!(group_names(&rt.state, &g)[0], "Bravo");
    }

    // ---- Review fixes ----

    /// simee names every AVD by its id, and keeps the hardware definition it was made from in
    /// its config: that is no name, so every clone of one golden image would share it.
    #[test]
    fn an_avd_is_listed_under_its_name_or_id_never_its_hardware_definition() {
        let mut golden = crate::android_info("pixel_9", FormFactor::Phone, "android-36;google_apis", DeviceState::Shutdown);
        assert_eq!((golden.name.as_str(), golden.device_type_id.as_str()), ("pixel_9", "pixel_9"));
        assert_eq!(display_name(&golden), "pixel_9", "not \"pixel 9\"");
        let clones: Vec<String> = (1..=3)
            .map(|n| {
                let mut c = golden.clone();
                (c.udid, c.name) = (format!("lane-{n:03}"), format!("lane-{n:03}"));
                display_name(&c)
            })
            .collect();
        assert_eq!(clones, ["lane-001", "lane-002", "lane-003"], "each clone under its own name");
        // A display name set by rename (avd.ini.displayname) is what the service reports.
        golden.name = "Build phone".into();
        assert_eq!(display_name(&golden), "Build phone");
        golden.name = "  ".into();
        assert_eq!(display_name(&golden), "pixel_9", "the id when the name is blank");
        // iOS: the name, and the device type only where there is none.
        let mut ios = crate::info("U", "My phone", "iPhone-17-Pro", "iOS-26-5", DeviceState::Shutdown);
        assert_eq!(display_name(&ios), "My phone");
        ios.name = "u".into();
        assert_eq!(display_name(&ios), "iPhone 17 Pro", "a name that is only the UDID, whatever its case");
        // The same facts through the shared helper, for rows with no DeviceInfo.
        assert_eq!(name_for(Platform::Android, "lane-9", "", ""), "lane-9");
        assert_eq!(
            name_for(Platform::Ios, "68223C58-1A2B-4C3D-8E4F-0123456789AB", "68223C58-1A2B-4C3D-8E4F-0123456789AB", ""),
            "68223C58-1A2B-4C3D-8E4F-0123456789AB"
        );
    }

    #[test]
    fn avd_rows_keep_their_names_and_are_found_by_them() {
        let mut s = state((1..=3).map(|n| avd(&format!("lane-{n:03}"), FormFactor::Phone, DeviceState::Shutdown)).collect());
        for d in &mut s.devices {
            d.device_type_id = "pixel_9".into();
        }
        s.list.search = rune::TextEdit::new("lane-002");
        assert_eq!(names(&s), ["lane-002"]);
        s.list.search = rune::TextEdit::default();
        let rt = window(s);
        for n in 1..=3 {
            let row = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(&format!("device-row:lane-{n:03}"))).expect("row");
            assert!(row.label.as_deref().is_some_and(|l| l.starts_with(&format!("lane-{n:03},"))), "{:?}", row.label);
        }
    }

    /// The Resources panel names a device through the same fallback: the window's name where it
    /// lists the device, else what the API gave, never a bare hardware name.
    #[test]
    fn the_resources_panel_names_devices_as_the_list_does() {
        let uuid = "68223C58-1A2B-4C3D-8E4F-0123456789AB";
        let s = state(vec![
            crate::info(uuid, uuid, "iPhone-17-Pro", "iOS-26-5", DeviceState::Booted),
            crate::android_info("lane-003", FormFactor::Phone, "android-36;google_apis", DeviceState::Booted),
        ]);
        assert_eq!(resource_name(&s, uuid, uuid, "ios"), "iPhone 17 Pro", "a listed device: the list's name for it");
        assert_eq!(resource_name(&s, &uuid.to_lowercase(), uuid, "ios"), "iPhone 17 Pro", "matched without case");
        assert_eq!(resource_name(&s, "lane-003", "lane-003", "android"), "lane-003");
        assert_eq!(resource_name(&s, "x", "Build phone", "ios"), "Build phone", "a name the API knows is kept");
        let other = "AAAAAAAA-1A2B-4C3D-8E4F-0123456789AB";
        assert_eq!(resource_name(&s, other, other, "ios"), other, "another device set's: its UDID only because nothing else is known");
        assert_eq!(resource_name(&s, "stock", "stock", "android"), "stock");
    }

    #[test]
    fn the_resources_view_draws_the_shared_name() {
        let uuid = "68223C58-1A2B-4C3D-8E4F-0123456789AB";
        let mut s = state(vec![crate::info(uuid, uuid, "iPhone-17-Pro", "iOS-26-5", DeviceState::Booted)]);
        s.devices[0].name = uuid.into();
        s.prefs.current.resources.visible = true;
        let rows = vec![crate::resources::Row { id: uuid.into(), name: uuid.into(), platform: "ios".into(), ..Default::default() }];
        s.resources.reading = Some(crate::resources::Reading { host: Default::default(), rows, unavailable: None });
        let rt = window(s);
        let text = rt.elements().into_iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("resource-cells:"))).count();
        assert_eq!(text, 1, "the row has its sparklines");
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("iPhone 17 Pro")), "under its name, not its UDID");
        assert!(rt.elements().iter().all(|e| e.text.as_deref() != Some(uuid)));
    }

    #[test]
    fn status_lines_and_the_menu_use_the_shown_name() {
        let uuid = "68223C58-1A2B-4C3D-8E4F-0123456789AB";
        let mut s = state(vec![crate::info(uuid, uuid, "iPhone-17-Pro", "iOS-26-5", DeviceState::Shutdown)]);
        assert_eq!(s.device_name(uuid), "iPhone 17 Pro");
        hide_device(&mut s, uuid, true);
        assert_eq!(s.status.as_deref(), Some("iPhone 17 Pro hidden: \"Hidden\" at the end of the list shows it again"));
        s.selected = Some(uuid.into());
        assert_eq!(crate::device_menu::details(&s).as_deref().map(|d| d.starts_with("iPhone 17 Pro · ")), Some(true));
    }

    // ---- A device the user is working with stays visible ----

    fn rows_of(s: &State, udid: &str) -> usize {
        rows(s).iter().filter(|r| matches!(r, Row::Device(i) if s.devices[*i].udid == udid)).count()
    }

    #[test]
    fn a_hidden_device_that_is_up_or_selected_stays_listed() {
        let mut s = five();
        hide_device(&mut s, "1", true);
        assert_eq!(rows_of(&s, "1"), 0, "hidden at rest");
        assert_eq!(headers(&s).into_iter().find(|h| h.0 == HIDDEN).map(|h| h.1), Some(1));
        // Selected (a search's Return selects and boots it): listed in its group.
        s.selected = Some("1".into());
        assert_eq!(rows_of(&s, "1"), 1, "selected");
        assert!(headers(&s).iter().all(|h| h.0 != HIDDEN), "and not counted as hidden");
        // Booting or booted: under Booted, with another device selected.
        s.selected = Some("2".into());
        assert_eq!(rows_of(&s, "1"), 0);
        s.devices[0].state = DeviceState::Booting;
        assert_eq!(group_names(&s, BOOTED), ["Charlie"], "up, so under Booted");
        s.devices[0].state = DeviceState::Booted;
        assert_eq!(rows_of(&s, "1"), 1);
        // Shut down and deselected: hidden again; the settings never changed.
        s.devices[0].state = DeviceState::Shutdown;
        assert_eq!(rows_of(&s, "1"), 0);
        assert_eq!(s.prefs.current.hidden_devices, ["1"]);
        // A hidden group's booted device too.
        hide_group(&mut s, &runtime_group("com.apple.CoreSimulator.SimRuntime.iOS-18-6"), true);
        assert_eq!(rows_of(&s, "5"), 0);
        s.devices[4].state = DeviceState::Booted;
        assert_eq!(rows_of(&s, "5"), 1);
    }

    #[test]
    fn the_search_to_boot_path_leaves_the_booting_device_listed() {
        let mut s = five();
        hide_device(&mut s, "4", true);
        s.list.search = rune::TextEdit::new("delta");
        assert_eq!(udids(&s), ["4"], "search finds it, under Hidden");
        assert!(matches!(rows(&s).first(), Some(Row::Section { label, .. }) if label == "Hidden"));
        activate(&mut s, "4", false);
        s.selected = Some("4".into());
        s.devices[3].state = DeviceState::Booting;
        s.list.search = rune::TextEdit::default();
        assert_eq!(group_names(&s, BOOTED), ["Delta"], "after the query is cleared it is still on screen");
        assert!(matches!(rows(&s).first(), Some(Row::Group(h)) if h.id == BOOTED));
    }

    #[test]
    fn a_collapsed_group_lists_its_selected_device_under_its_header() {
        let mut s = five();
        let g26 = runtime_group("com.apple.CoreSimulator.SimRuntime.iOS-26-5");
        set_collapsed(&mut s, &g26, true);
        assert_eq!(group_names(&s, &g26), Vec::<String>::new(), "collapsed: no devices");
        s.selected = Some("3".into());
        assert_eq!(group_names(&s, &g26), ["Bravo"], "only the selected one");
        let header = headers(&s).into_iter().find(|h| h.0 == g26).unwrap();
        assert_eq!((header.1, header.2), (3, true), "still collapsed, still counting all three");
        // The platform's, "Not running" and Booted likewise.
        let ios = platform_group(Platform::Ios);
        set_collapsed(&mut s, &ios, true);
        assert_eq!(group_names(&s, &ios), ["Bravo"]);
        set_collapsed(&mut s, NOT_RUNNING, true);
        assert_eq!(group_names(&s, NOT_RUNNING), ["Bravo"]);
        s.devices[2].state = DeviceState::Booted;
        set_collapsed(&mut s, BOOTED, true);
        assert_eq!(group_names(&s, BOOTED), ["Bravo"]);
        s.selected = Some("2".into());
        assert!(group_names(&s, BOOTED).is_empty(), "another device selected: Booted shows none");
    }

    #[test]
    fn a_selected_device_in_a_collapsed_group_keeps_its_row_and_focus_target() {
        let mut s = many();
        let runtime = "com.apple.CoreSimulator.SimRuntime.iOS-27-0";
        s.selected =
            Some(s.devices.iter().find(|d| d.runtime_id == runtime && d.state == DeviceState::Shutdown).map(|d| d.udid.clone()).unwrap());
        set_collapsed(&mut s, &runtime_group(runtime), true);
        let selected = s.selected.clone().unwrap();
        let mut rt = window(s);
        let key = crate::view::row_key("device-row", &selected);
        rt.update(|_, tx| tx.scroll_into_view(key.clone()));
        settle(&mut rt);
        assert!(rt.find(&key).is_some(), "drawn under the closed header");
    }

    // ---- Focus history and scans ----

    #[test]
    fn a_failed_or_empty_scan_never_prunes_the_focus_history() {
        let mut s = five();
        s.prefs.current.device_focus = (0..40).map(|n| (format!("old-{n}"), n + 1)).collect();
        s.scan_error = true;
        select(&mut s, "2");
        assert_eq!(s.prefs.current.device_focus.len(), 41, "an errored scan: all kept, one added");
        s.scan_error = false;
        let devices = std::mem::take(&mut s.devices);
        s.selected = Some("2".into());
        note_focus(&mut s);
        s.devices = devices;
        assert_eq!(s.prefs.current.device_focus.len(), 41, "an empty scan selects nothing and prunes nothing");
        select(&mut s, "3");
        assert_eq!(s.prefs.current.device_focus.keys().collect::<Vec<_>>(), ["2", "3"], "a complete scan prunes");
    }

    // ---- The cost of a list ----

    /// A big list's rows are the same however it is worked out, and a comparison allocates
    /// nothing: the places are made once per device.
    #[test]
    fn a_large_list_is_ranked_once_per_device() {
        let mut s = state(many_devices(2000));
        s.prefs.current.device_sort = "os".into();
        let first = rows(&s);
        assert_eq!(first.len(), rows(&s).len());
        assert_eq!(first.iter().filter(|r| matches!(r, Row::Device(_))).count(), 2000);
        s.devices.reverse();
        assert_eq!(
            order(&s).iter().map(|&i| s.devices[i].udid.clone()).collect::<Vec<_>>(),
            {
                s.devices.reverse();
                order(&s).iter().map(|&i| s.devices[i].udid.clone()).collect::<Vec<_>>()
            },
            "the same order from either scan"
        );
    }
}
