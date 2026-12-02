//! The desktop's tabs layout (#1352): which tab each device is in, the tabs' order, the Booted
//! filter, the user's own groups and which tabs fit the strip.
//!
//! Every device is in exactly one tab: its user group when it is in one (a farm, a project, a
//! test run), else its runtime's. Booted is a filter over those tabs, never a tab that repeats
//! devices. User groups come first, in the order they were made; runtime tabs follow, the most
//! devices first. A tab strip too narrow for every tab keeps the open one and sends the rest,
//! from the end, to a More menu ([`fit`]).

use serde::{Deserialize, Serialize};

/// The prefix of a user group's id: `group:3`. A runtime tab's id is [`RUNTIME_PREFIX`] and the
/// runtime's id, so neither can be the other's.
pub const GROUP_PREFIX: &str = "group:";
/// The prefix of a runtime tab's id: `runtime:com.apple.CoreSimulator.SimRuntime.iOS-26-5`.
pub const RUNTIME_PREFIX: &str = "runtime:";

/// A group the user made: its id ([`GROUP_PREFIX`] and a number), its name and its devices by
/// UDID or AVD name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub devices: Vec<String>,
}

/// One device as the tabs see it: its id, its runtime's id and label, and whether it is up
/// (booted, or booting from here).
#[derive(Clone, Copy, Debug)]
pub struct Member<'a> {
    pub id: &'a str,
    pub runtime: &'a str,
    pub runtime_label: &'a str,
    pub up: bool,
}

/// What a tab holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A group the user made.
    User,
    /// The devices of one runtime that are in no user group.
    Runtime,
}

/// A tab: its id, label, kind and devices (indices into the members, in their order).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tab {
    pub id: String,
    pub label: String,
    pub kind: Kind,
    pub devices: Vec<usize>,
}

/// A runtime tab's id.
pub fn runtime_tab(runtime: &str) -> String {
    format!("{RUNTIME_PREFIX}{runtime}")
}

/// The tabs for `members` (in the list's order) and the user's `groups`. With `booted_only` each
/// tab keeps only the devices that are up, and a runtime tab with none goes; a user group stays,
/// empty, so it is still there to drag devices into.
pub fn tabs(members: &[Member], groups: &[Group], booted_only: bool) -> Vec<Tab> {
    let keep = |i: usize| !booted_only || members[i].up;
    let mut grouped = vec![false; members.len()];
    let mut out: Vec<Tab> = Vec::new();
    for g in groups {
        let mut devices = Vec::new();
        for (i, m) in members.iter().enumerate() {
            // A device a hand-edited file puts in two groups is in the first.
            if !grouped[i] && g.devices.iter().any(|d| d == m.id) {
                grouped[i] = true;
                if keep(i) {
                    devices.push(i);
                }
            }
        }
        out.push(Tab { id: g.id.clone(), label: g.name.clone(), kind: Kind::User, devices });
    }
    let mut runtimes: Vec<Tab> = Vec::new();
    for (i, m) in members.iter().enumerate() {
        if grouped[i] || !keep(i) {
            continue;
        }
        let id = runtime_tab(m.runtime);
        match runtimes.iter_mut().find(|t| t.id == id) {
            Some(t) => t.devices.push(i),
            None => runtimes.push(Tab { id, label: m.runtime_label.to_owned(), kind: Kind::Runtime, devices: vec![i] }),
        }
    }
    runtimes.sort_by(|a, b| b.devices.len().cmp(&a.devices.len()).then_with(|| a.label.cmp(&b.label)).then_with(|| a.id.cmp(&b.id)));
    out.extend(runtimes);
    out
}

/// The open tab's index: the one `chosen` names, else the first.
pub fn open(tabs: &[Tab], chosen: Option<&str>) -> Option<usize> {
    chosen.and_then(|id| tabs.iter().position(|t| t.id == id)).or(if tabs.is_empty() { None } else { Some(0) })
}

/// Which tabs show in the strip and which go to its More menu, both in the tabs' order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fit {
    pub shown: Vec<usize>,
    pub more: Vec<usize>,
}

/// The tabs of `widths` (each with its gap) that fit `room`, the rest for the More menu. All of
/// them when they fit; otherwise the More button takes `more_w` and tabs go from the end. The
/// open tab is never in the menu: when it would be, the shown tabs before it go, the nearest
/// first, until it fits (the overflow pattern the Chrome and Lightning design guides describe).
pub fn fit(widths: &[f32], room: f32, more_w: f32, open: Option<usize>) -> Fit {
    if widths.iter().sum::<f32>() <= room {
        return Fit { shown: (0..widths.len()).collect(), more: Vec::new() };
    }
    let room = room - more_w;
    let mut shown: Vec<usize> = Vec::new();
    let mut used = 0.0;
    for (i, w) in widths.iter().enumerate() {
        if used + w > room {
            break;
        }
        used += w;
        shown.push(i);
    }
    if let Some(o) = open.filter(|o| *o < widths.len() && !shown.contains(o)) {
        while !shown.is_empty() && used + widths[o] > room {
            let gone = shown.pop().expect("not empty");
            used -= widths[gone];
        }
        // However narrow the strip, the open tab shows.
        shown.push(o);
    }
    let more = (0..widths.len()).filter(|i| !shown.contains(i)).collect();
    Fit { shown, more }
}

/// The user group `device` is in.
pub fn group_of<'a>(groups: &'a [Group], device: &str) -> Option<&'a Group> {
    groups.iter().find(|g| g.devices.iter().any(|d| d == device))
}

/// The name a new group gets: "Group 1", "Group 2"… the first no group has.
pub fn next_name(groups: &[Group]) -> String {
    (1..).map(|n| format!("Group {n}")).find(|name| groups.iter().all(|g| &g.name != name)).expect("a free name")
}

/// Makes a group named `name` (trimmed; [`next_name`] when blank) after the others, with a fresh
/// id, and returns that id.
pub fn create(groups: &mut Vec<Group>, name: &str) -> String {
    let n = groups.iter().filter_map(|g| g.id.strip_prefix(GROUP_PREFIX)?.parse::<u64>().ok()).max().map_or(1, |n| n + 1);
    let id = format!("{GROUP_PREFIX}{n}");
    let name = match name.trim() {
        "" => next_name(groups),
        name => name.to_owned(),
    };
    groups.push(Group { id: id.clone(), name, devices: Vec::new() });
    id
}

/// Renames group `id`. A blank name changes nothing; returns whether it changed.
pub fn rename(groups: &mut [Group], id: &str, name: &str) -> bool {
    let name = name.trim();
    match groups.iter_mut().find(|g| g.id == id) {
        Some(g) if !name.is_empty() && g.name != name => {
            g.name = name.to_owned();
            true
        }
        _ => false,
    }
}

/// Deletes group `id`; its devices go back to their runtimes' tabs. Returns whether it was there.
pub fn remove(groups: &mut Vec<Group>, id: &str) -> bool {
    let before = groups.len();
    groups.retain(|g| g.id != id);
    groups.len() != before
}

/// Puts `device` in group `to`, out of any other; `None` takes it out of its group, back to its
/// runtime's tab. Returns whether anything changed (an unknown group changes nothing).
pub fn assign(groups: &mut [Group], device: &str, to: Option<&str>) -> bool {
    if to.is_some_and(|id| !groups.iter().any(|g| g.id == id)) {
        return false;
    }
    let mut changed = false;
    for g in groups.iter_mut() {
        let here = to == Some(g.id.as_str());
        let has = g.devices.iter().any(|d| d == device);
        if here && !has {
            g.devices.push(device.to_owned());
            changed = true;
        } else if !here && has {
            g.devices.retain(|d| d != device);
            changed = true;
        }
    }
    changed
}

/// Forgets the devices `exists` says are gone. Groups stay, empty or not: the user made them.
pub fn prune(groups: &mut [Group], exists: impl Fn(&str) -> bool) {
    for g in groups {
        g.devices.retain(|d| exists(d));
    }
}

/// Repairs a hand-edited list: a group with a repeated or malformed id gets a fresh one, a
/// blank name gets [`next_name`], and a device in two groups stays only in the first.
pub fn tidy(groups: &mut Vec<Group>) {
    let mut seen_ids: Vec<String> = Vec::new();
    let mut seen_devices: Vec<String> = Vec::new();
    let mut out: Vec<Group> = Vec::new();
    for mut g in std::mem::take(groups) {
        let valid = g.id.strip_prefix(GROUP_PREFIX).is_some_and(|n| n.parse::<u64>().is_ok());
        if !valid || seen_ids.contains(&g.id) {
            g.id = String::new();
        }
        g.devices.retain(|d| {
            let fresh = !seen_devices.contains(d);
            if fresh {
                seen_devices.push(d.clone());
            }
            fresh
        });
        if g.name.trim().is_empty() {
            g.name = next_name(&out);
        }
        seen_ids.push(g.id.clone());
        out.push(g);
    }
    for i in 0..out.len() {
        if out[i].id.is_empty() {
            let n = out.iter().filter_map(|g| g.id.strip_prefix(GROUP_PREFIX)?.parse::<u64>().ok()).max().map_or(1, |n| n + 1);
            out[i].id = format!("{GROUP_PREFIX}{n}");
        }
    }
    *groups = out;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m<'a>(id: &'a str, runtime: &'a str, up: bool) -> Member<'a> {
        Member { id, runtime, runtime_label: runtime, up }
    }

    fn ids(tabs: &[Tab]) -> Vec<&str> {
        tabs.iter().map(|t| t.id.as_str()).collect()
    }

    fn fleet() -> Vec<Member<'static>> {
        vec![
            m("a", "ios-26", true),
            m("b", "ios-26", false),
            m("c", "android-36", false),
            m("d", "ios-26", false),
            m("e", "android-36", true),
        ]
    }

    #[test]
    fn every_device_is_in_one_tab_and_runtimes_go_by_size() {
        let t = tabs(&fleet(), &[], false);
        assert_eq!(ids(&t), ["runtime:ios-26", "runtime:android-36"]);
        assert_eq!(t[0].devices, [0, 1, 3]);
        assert_eq!(t[1].devices, [2, 4]);
        assert!(t.iter().all(|t| t.kind == Kind::Runtime));
    }

    #[test]
    fn a_tie_goes_by_label() {
        let ms = [m("a", "zeta", false), m("b", "alpha", false)];
        assert_eq!(ids(&tabs(&ms, &[], false)), ["runtime:alpha", "runtime:zeta"]);
    }

    #[test]
    fn user_groups_come_first_and_take_their_devices_out_of_runtime_tabs() {
        let groups = vec![Group { id: "group:1".into(), name: "Farm".into(), devices: vec!["d".into(), "a".into(), "gone".into()] }];
        let t = tabs(&fleet(), &groups, false);
        assert_eq!(ids(&t), ["group:1", "runtime:android-36", "runtime:ios-26"]);
        assert_eq!(t[0].label, "Farm");
        assert_eq!(t[0].devices, [0, 3], "in the list's order, not the group's");
        assert_eq!(t[2].devices, [1]);
        let total: usize = t.iter().map(|t| t.devices.len()).sum();
        assert_eq!(total, 5, "a booted device appears once");
    }

    #[test]
    fn booted_filters_and_drops_empty_runtime_tabs_but_keeps_user_groups() {
        let groups = vec![
            Group { id: "group:1".into(), name: "Off".into(), devices: vec!["b".into()] },
            Group { id: "group:2".into(), name: "Up".into(), devices: vec!["a".into()] },
        ];
        let ms = [m("a", "ios", true), m("b", "ios", false), m("c", "tv", false), m("e", "android", true)];
        let t = tabs(&ms, &groups, true);
        assert_eq!(ids(&t), ["group:1", "group:2", "runtime:android"]);
        assert!(t[0].devices.is_empty());
        assert_eq!(t[1].devices, [0]);
    }

    #[test]
    fn a_device_in_two_groups_is_in_the_first() {
        let groups = vec![
            Group { id: "group:1".into(), name: "A".into(), devices: vec!["a".into()] },
            Group { id: "group:2".into(), name: "B".into(), devices: vec!["a".into()] },
        ];
        let t = tabs(&fleet(), &groups, false);
        assert_eq!((t[0].devices.as_slice(), t[1].devices.as_slice()), (&[0][..], &[][..]));
    }

    #[test]
    fn the_open_tab_is_the_chosen_one_or_the_first() {
        let t = tabs(&fleet(), &[], false);
        assert_eq!(open(&t, Some("runtime:android-36")), Some(1));
        assert_eq!(open(&t, Some("group:9")), Some(0));
        assert_eq!(open(&t, None), Some(0));
        assert_eq!(open(&[], None), None);
    }

    #[test]
    fn everything_fits_without_a_more_button() {
        assert_eq!(fit(&[50.0, 50.0], 100.0, 40.0, Some(1)), Fit { shown: vec![0, 1], more: vec![] });
        assert_eq!(fit(&[], 10.0, 40.0, None), Fit::default());
    }

    #[test]
    fn tabs_overflow_from_the_end_into_more() {
        let f = fit(&[50.0; 6], 200.0, 40.0, Some(0));
        assert_eq!(f, Fit { shown: vec![0, 1, 2], more: vec![3, 4, 5] });
    }

    #[test]
    fn the_open_tab_never_goes_to_more() {
        // The open tab is the fifth: the third goes to make room, order kept.
        let f = fit(&[50.0; 6], 200.0, 40.0, Some(4));
        assert_eq!(f, Fit { shown: vec![0, 1, 4], more: vec![2, 3, 5] });
        // A wide open tab pushes out more than one.
        let f = fit(&[50.0, 50.0, 50.0, 120.0], 200.0, 40.0, Some(3));
        assert_eq!(f, Fit { shown: vec![3], more: vec![0, 1, 2] });
        // Too narrow for anything: the open tab still shows.
        let f = fit(&[50.0, 50.0], 30.0, 40.0, Some(1));
        assert_eq!(f, Fit { shown: vec![1], more: vec![0] });
    }

    #[test]
    fn at_a_hundred_devices_the_strip_keeps_its_room() {
        // Six runtimes and four groups at about 110 points a tab in 800 points: six show.
        let f = fit(&[110.0; 10], 800.0, 70.0, Some(9));
        assert_eq!(f.shown.len(), 6);
        assert!(f.shown.contains(&9) && f.more.len() == 4);
        assert!(f.shown.windows(2).all(|w| w[0] < w[1]) && f.more.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn groups_are_made_named_renamed_and_removed() {
        let mut g = Vec::new();
        assert_eq!(create(&mut g, "  "), "group:1");
        assert_eq!(create(&mut g, " Nightly "), "group:2");
        assert_eq!((g[0].name.as_str(), g[1].name.as_str()), ("Group 1", "Nightly"));
        assert_eq!(next_name(&g), "Group 2");
        assert!(rename(&mut g, "group:1", "Farm"));
        assert!(!rename(&mut g, "group:1", " "), "a blank name is refused");
        assert!(!rename(&mut g, "group:1", "Farm"), "the same name changes nothing");
        assert!(!rename(&mut g, "group:7", "X"));
        assert!(remove(&mut g, "group:1"));
        assert!(!remove(&mut g, "group:1"));
        // Ids are never reused while a later one is there.
        assert_eq!(create(&mut g, "Again"), "group:3");
    }

    #[test]
    fn a_device_moves_between_groups_and_back_to_its_runtime() {
        let mut g = Vec::new();
        let (a, b) = (create(&mut g, "A"), create(&mut g, "B"));
        assert!(assign(&mut g, "pixel", Some(&a)));
        assert!(!assign(&mut g, "pixel", Some(&a)), "already there");
        assert!(assign(&mut g, "pixel", Some(&b)));
        assert_eq!(group_of(&g, "pixel").map(|g| g.id.as_str()), Some(b.as_str()));
        assert!(g[0].devices.is_empty(), "moved, not copied");
        assert!(!assign(&mut g, "pixel", Some("group:9")), "an unknown group changes nothing");
        assert_eq!(group_of(&g, "pixel").map(|g| g.id.as_str()), Some(b.as_str()));
        assert!(assign(&mut g, "pixel", None));
        assert_eq!(group_of(&g, "pixel"), None);
    }

    #[test]
    fn deleted_devices_are_pruned_and_groups_stay() {
        let mut g = vec![Group { id: "group:1".into(), name: "A".into(), devices: vec!["x".into(), "y".into()] }];
        prune(&mut g, |d| d == "y");
        assert_eq!(g[0].devices, ["y"]);
        prune(&mut g, |_| false);
        assert_eq!(g.len(), 1, "the empty group stays");
    }

    #[test]
    fn tidy_repairs_a_hand_edited_list() {
        let mut g = vec![
            Group { id: "group:2".into(), name: "A".into(), devices: vec!["x".into(), "x".into()] },
            Group { id: "group:2".into(), name: " ".into(), devices: vec!["x".into(), "y".into()] },
            Group { id: "nonsense".into(), name: "C".into(), devices: vec![] },
        ];
        tidy(&mut g);
        assert_eq!(ids_of(&g), ["group:2", "group:3", "group:4"]);
        assert_eq!(g[0].devices, ["x"]);
        assert_eq!(g[1].devices, ["y"]);
        assert_eq!(g[1].name, "Group 1");
    }

    fn ids_of(g: &[Group]) -> Vec<&str> {
        g.iter().map(|g| g.id.as_str()).collect()
    }

    #[test]
    fn groups_read_back_from_json() {
        let g: Vec<Group> =
            serde_json::from_str(r#"[{"id": "group:1", "name": "Farm", "devices": ["a"]}, {"id": "group:2"}]"#).expect("groups");
        assert_eq!(g[0].devices, ["a"]);
        assert_eq!(g[1].name, "");
        assert_eq!(serde_json::to_string(&g[0]).expect("json"), r#"{"id":"group:1","name":"Farm","devices":["a"]}"#);
    }
}
