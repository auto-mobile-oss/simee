//! The Snapshots pane's view model (#3492): the manifests saved under
//! `<state dir>/snapshots/<platform>/<device>/<name>/manifest.json` (`sim_guest::device_snapshot`,
//! what the API's `device_snapshot` writes), listed per device newest first, with a restore preview and a retention plan. Pure but for [`scan`], which
//! reads the manifests; no Rune, no device, no clock (retention takes `now`). The view that draws
//! [`SnapshotsPane::rows`] and [`SnapshotsPane::text`] sits beside it.
//!
//! - **Rows** carry name, OS, time, app count and the settings namespaces captured, or that it
//!   holds the whole machine.
//! - **Preview** is `Manifest::restore_plan`, the plan a restore carries out, against the device's
//!   current settings: puts and deletes per namespace, never a denied key.
//! - **Retention** names the snapshots to delete (keep the newest N per device and/or drop those
//!   older than an age). It never deletes.
//! - **Selection** is by device and name, so it survives a rescan.

#![cfg_attr(not(test), allow(dead_code))]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use sim_guest::device_baseline::State;
use sim_guest::device_snapshot::{Kind, Manifest, is_denied};

/// A saved snapshot: its manifest and where it was read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub manifest: Manifest,
    pub path: PathBuf,
}

/// A manifest the scan couldn't use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub path: PathBuf,
    pub reason: String,
}

/// What [`scan`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scan {
    pub snapshots: Vec<Saved>,
    pub skipped: Vec<Skipped>,
}

/// Read every `<dir>/<platform>/<device>/<name>/manifest.json`. A directory without a manifest isn't a
/// snapshot and is passed over; an unreadable or malformed manifest is reported in `skipped`. A
/// missing `dir` is an empty scan.
pub fn scan(dir: &Path) -> Scan {
    let mut out = Scan::default();
    let devices = sorted_dirs(dir).into_iter().flat_map(|platform| sorted_dirs(&platform));
    for snap in devices.flat_map(|device| sorted_dirs(&device)) {
        let path = snap.join("manifest.json");
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                out.skipped.push(Skipped { path, reason: format!("can't read manifest: {e}") });
                continue;
            }
        };
        match Manifest::parse(&text) {
            Ok(manifest) => out.snapshots.push(Saved { manifest, path }),
            Err(reason) => out.skipped.push(Skipped { path, reason }),
        }
    }
    out
}

fn sorted_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    v.sort();
    v
}

/// One snapshot's row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub device: String,
    pub name: String,
    pub platform: String,
    pub os: String,
    /// Unix milliseconds the snapshot was taken.
    pub time_ms: u64,
    pub apps: usize,
    /// The settings namespaces captured, or `whole machine`.
    pub scopes: Vec<String>,
    pub selected: bool,
}

/// One namespace's share of a restore.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamespaceChange {
    pub namespace: String,
    pub puts: Vec<String>,
    pub deletes: Vec<String>,
}

/// What restoring a snapshot would do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preview {
    /// The snapshot replaces the whole machine, so it has no list of changes.
    pub whole_machine: bool,
    /// Namespaces with at least one change, by name.
    pub namespaces: Vec<NamespaceChange>,
    /// Saved keys the restore leaves alone because they identify or guard the device.
    pub denied: usize,
}

impl Preview {
    pub fn puts(&self) -> usize {
        self.namespaces.iter().map(|n| n.puts.len()).sum()
    }

    pub fn deletes(&self) -> usize {
        self.namespaces.iter().map(|n| n.deletes.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.namespaces.is_empty() && !self.whole_machine
    }
}

/// Which snapshots to delete: those beyond the newest `keep` per device, and/or those older than
/// `older_than_ms` at `now_ms`. With neither set nothing is dropped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Retention {
    pub keep: Option<usize>,
    pub older_than_ms: Option<u64>,
}

#[derive(Default)]
pub struct SnapshotsPane {
    snapshots: Vec<Saved>,
    skipped: Vec<Skipped>,
    selected: Option<(String, String)>,
}

impl SnapshotsPane {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the pane's snapshots with a scan's. The selection stays when its snapshot is still
    /// there and clears when it isn't.
    pub fn set(&mut self, scan: Scan) {
        self.snapshots = scan.snapshots;
        self.skipped = scan.skipped;
        if let Some((d, n)) = &self.selected
            && self.find(d, n).is_none()
        {
            self.selected = None;
        }
    }

    /// Scan `dir` and [`set`](Self::set) the result.
    pub fn rescan(&mut self, dir: &Path) {
        self.set(scan(dir));
    }

    pub fn is_empty(&self) -> bool {
        self.snapshots.is_empty()
    }

    /// What the pane says when there is nothing to list.
    pub fn empty_message(&self) -> Option<&'static str> {
        self.is_empty().then_some("No snapshots yet. Saved device snapshots appear here, newest first.")
    }

    /// Manifests the last scan couldn't use, with the path and the reason.
    pub fn skipped(&self) -> &[Skipped] {
        &self.skipped
    }

    pub fn selected(&self) -> Option<(&str, &str)> {
        self.selected.as_ref().map(|(d, n)| (d.as_str(), n.as_str()))
    }

    /// Select a snapshot; one the pane doesn't have clears the selection.
    pub fn select(&mut self, device: &str, name: &str) {
        self.selected = self.find(device, name).map(|s| (s.manifest.device.clone(), s.manifest.name.clone()));
    }

    pub fn clear_selection(&mut self) {
        self.selected = None;
    }

    /// Rows by device name, newest first within a device (ties by name).
    pub fn rows(&self) -> Vec<Row> {
        let mut all: Vec<&Saved> = self.snapshots.iter().collect();
        all.sort_by(|a, b| {
            let (a, b) = (&a.manifest, &b.manifest);
            a.device.cmp(&b.device).then(b.time_ms.cmp(&a.time_ms)).then(a.name.cmp(&b.name))
        });
        all.into_iter()
            .map(|s| {
                let m = &s.manifest;
                let scopes = match m.kind {
                    Kind::Data => m.settings.keys().cloned().collect(),
                    Kind::Vm => vec!["whole machine".to_owned()],
                };
                Row {
                    device: m.device.clone(),
                    name: m.name.clone(),
                    platform: m.platform.clone(),
                    os: m.os.clone(),
                    time_ms: m.time_ms,
                    apps: m.apps.len(),
                    scopes,
                    selected: self.selected() == Some((m.device.as_str(), m.name.as_str())),
                }
            })
            .collect()
    }

    /// What restoring the selected snapshot would do to a device that holds `now`. `None` with
    /// nothing selected.
    pub fn preview(&self, now: &State) -> Option<Preview> {
        let (d, n) = self.selected()?;
        let m = &self.find(d, n)?.manifest;
        if m.kind == Kind::Vm {
            return Some(Preview { whole_machine: true, ..Preview::default() });
        }
        let plan = m.restore_plan(now);
        let mut by_ns: BTreeMap<String, NamespaceChange> = BTreeMap::new();
        let mut change = |namespace: String, key: String, put: bool| {
            let c = by_ns.entry(namespace).or_insert_with_key(|ns| NamespaceChange {
                namespace: ns.clone(),
                puts: Vec::new(),
                deletes: Vec::new(),
            });
            if put { c.puts.push(key) } else { c.deletes.push(key) }
        };
        plan.put.into_iter().for_each(|r| change(r.namespace, r.key, true));
        plan.delete.into_iter().for_each(|r| change(r.namespace, r.key, false));
        let denied = m.settings.values().flat_map(|ns| ns.keys()).filter(|k| is_denied(k)).count();
        Some(Preview { whole_machine: false, namespaces: by_ns.into_values().collect(), denied })
    }

    /// The snapshots `rule` would delete as `(device, name)`, devices in name order, the oldest
    /// first within a device. Nothing is deleted here.
    pub fn retention_plan(&self, rule: Retention, now_ms: u64) -> Vec<(String, String)> {
        let mut per_device: BTreeMap<&str, Vec<&Manifest>> = BTreeMap::new();
        for s in &self.snapshots {
            per_device.entry(&s.manifest.device).or_default().push(&s.manifest);
        }
        let mut out = Vec::new();
        for (device, mut list) in per_device {
            list.sort_by(|a, b| b.time_ms.cmp(&a.time_ms).then(a.name.cmp(&b.name)));
            let mut drop: Vec<&Manifest> = Vec::new();
            for (i, m) in list.iter().enumerate() {
                let beyond = rule.keep.is_some_and(|k| i >= k);
                let old = rule.older_than_ms.is_some_and(|age| now_ms.saturating_sub(m.time_ms) > age);
                if beyond || old {
                    drop.push(m);
                }
            }
            drop.reverse();
            out.extend(drop.into_iter().map(|m| (device.to_owned(), m.name.clone())));
        }
        out
    }

    /// The pane as text: the empty message, else a header a device and a line a snapshot (the
    /// selection `>`, name, OS, time, apps, scopes), then any skipped manifests.
    pub fn text(&self) -> String {
        let mut out = String::new();
        if let Some(m) = self.empty_message() {
            let _ = writeln!(out, "{m}");
        }
        let mut device = None;
        for r in self.rows() {
            if device.as_deref() != Some(r.device.as_str()) {
                let _ = writeln!(out, "{}", r.device);
                device = Some(r.device.clone());
            }
            let _ = writeln!(
                out,
                "{} {} {} {} {} apps [{}]",
                if r.selected { '>' } else { ' ' },
                r.name,
                r.os,
                r.time_ms,
                r.apps,
                r.scopes.join(", ")
            );
        }
        for s in &self.skipped {
            let _ = writeln!(out, "skipped {}: {}", s.path.display(), s.reason);
        }
        out
    }

    fn find(&self, device: &str, name: &str) -> Option<&Saved> {
        self.snapshots.iter().find(|s| s.manifest.device == device && s.manifest.name == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_guest::device_baseline::Rows;
    use sim_guest::device_snapshot::MANIFEST_VERSION;

    const SYSTEM: &str = include_str!("../../crates/sim-guest/testdata/settings-list-system-api36.txt");
    const SECURE: &str = include_str!("../../crates/sim-guest/testdata/settings-list-secure-api36.txt");
    const GLOBAL: &str = include_str!("../../crates/sim-guest/testdata/settings-list-global-api36.txt");

    fn manifest(name: &str, device: &str, platform: &str, os: &str, time_ms: u64) -> Manifest {
        Manifest {
            v: MANIFEST_VERSION,
            name: name.into(),
            device: device.into(),
            platform: platform.into(),
            os: os.into(),
            kind: Kind::Data,
            time_ms,
            apps: Vec::new(),
            installed: Vec::new(),
            settings: BTreeMap::new(),
            foreground: None,
        }
    }

    fn api36(name: &str, device: &str, time_ms: u64) -> Manifest {
        let mut m = manifest(name, device, "android", "36", time_ms);
        for (namespace, listed) in [("system", SYSTEM), ("secure", SECURE), ("global", GLOBAL)] {
            let rows: Rows = listed.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_owned(), Some(v.to_owned()))).collect();
            m.settings.insert(namespace.into(), rows);
        }
        m
    }

    fn save(root: &Path, m: &Manifest) {
        let dir = root.join(&m.platform).join(&m.device).join(&m.name);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("manifest.json"), m.to_json()).expect("write");
    }

    fn tempdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("simee-snapshots-pane-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn pane_with(tag: &str, snaps: &[(&str, &str, u64)]) -> (SnapshotsPane, PathBuf) {
        let dir = tempdir(tag);
        for (name, device, t) in snaps {
            save(&dir, &api36(name, device, *t));
        }
        let mut pane = SnapshotsPane::new();
        pane.rescan(&dir);
        (pane, dir)
    }

    #[test]
    fn lists_devices_newest_first_and_skips_a_malformed_manifest() {
        let (mut pane, dir) =
            pane_with("list", &[("old", "emulator-5554", 100), ("new", "emulator-5554", 300), ("mid", "emulator-5556", 200)]);
        let bad = dir.join("android").join("emulator-5556").join("broken");
        std::fs::create_dir_all(&bad).expect("mkdir");
        std::fs::write(bad.join("manifest.json"), "{nope").expect("write");
        std::fs::create_dir_all(dir.join("android").join("emulator-5556").join("no-manifest")).expect("mkdir");
        pane.rescan(&dir);

        let rows: Vec<(String, String)> = pane.rows().into_iter().map(|r| (r.device, r.name)).collect();
        let want = [("emulator-5554", "new"), ("emulator-5554", "old"), ("emulator-5556", "mid")];
        assert_eq!(rows, want.map(|(d, n)| (d.to_owned(), n.to_owned())));
        assert_eq!(pane.skipped().len(), 1);
        assert_eq!(pane.skipped()[0].path, bad.join("manifest.json"));
        assert!(pane.skipped()[0].reason.contains("isn't JSON"));
        let r = &pane.rows()[0];
        assert_eq!((r.os.as_str(), r.apps, r.scopes.clone()), ("36", 0, vec!["global".to_owned(), "secure".into(), "system".into()]));
        assert!(pane.text().contains("emulator-5554\n  new 36 300 0 apps [global, secure, system]\n"));
        assert!(pane.text().contains("skipped "));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn empty_state_and_missing_dir() {
        let mut pane = SnapshotsPane::new();
        pane.rescan(Path::new("/nonexistent/simee/snapshots"));
        assert!(pane.empty_message().is_some());
        assert!(pane.text().starts_with("No snapshots yet"));
        assert!(pane.preview(&State::default()).is_none());
    }

    #[test]
    fn preview_counts_puts_and_deletes_and_leaves_denied_keys_out() {
        let (mut pane, dir) = pane_with("preview", &[("clean", "emulator-5554", 100)]);
        pane.select("emulator-5554", "clean");
        let saved = api36("clean", "emulator-5554", 100).settings;
        let mut now = State { settings: saved, ..State::default() };
        let current = &mut now.settings;
        let system = current.get_mut("system").expect("system");
        let managed = |k: &&String| !sim_guest::device_baseline::system_managed("system", k);
        let changed = system.keys().find(managed).cloned().expect("a key");
        system.insert(changed.clone(), Some("edited".into()));
        let removed = system.keys().filter(managed).nth(1).cloned().expect("a second key");
        system.remove(&removed);
        system.insert("added_since".into(), Some("1".into()));
        // Denied keys that differ or are new never show up in the plan.
        let secure = current.get_mut("secure").expect("secure");
        secure.insert("adb_enabled".into(), Some("1".into()));
        secure.insert("lockscreen.disabled".into(), Some("1".into()));
        secure.insert("android_id".into(), Some("different".into()));

        let p = pane.preview(&now).expect("preview");
        assert_eq!((p.puts(), p.deletes()), (2, 1));
        assert_eq!(p.namespaces.len(), 1);
        let n = &p.namespaces[0];
        assert_eq!(n.namespace, "system");
        assert!(n.puts.contains(&changed) && n.puts.contains(&removed), "{n:?}");
        assert_eq!(n.deletes, vec!["added_since".to_owned()]);
        let keys: Vec<&String> = p.namespaces.iter().flat_map(|n| n.puts.iter().chain(&n.deletes)).collect();
        assert!(keys.iter().all(|k| !k.starts_with("adb_") && !k.starts_with("lockscreen.") && *k != "android_id"), "{keys:?}");
        assert!(p.denied > 0, "the captures hold denied keys");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn preview_of_an_ios_snapshot_and_of_a_whole_machine() {
        let dir = tempdir("ios");
        let mut m = manifest("fresh", "UDID-1", "ios", "27.2", 5);
        m.settings.insert("ui".into(), Rows::from([("appearance".into(), Some("light".into()))]));
        save(&dir, &m);
        let mut vm = manifest("vm", "phone", "android", "36", 6);
        vm.kind = Kind::Vm;
        save(&dir, &vm);
        let mut pane = SnapshotsPane::new();
        pane.rescan(&dir);
        assert_eq!(pane.rows().iter().map(|r| r.scopes[0].as_str()).collect::<Vec<_>>(), ["ui", "whole machine"]);
        pane.select("UDID-1", "fresh");
        let dark = BTreeMap::from([("ui".to_owned(), Rows::from([("appearance".into(), Some("dark".into()))]))]);
        let p = pane.preview(&State { settings: dark, ..State::default() }).expect("preview");
        assert_eq!((p.namespaces[0].namespace.as_str(), p.puts(), p.deletes()), ("ui", 1, 0));
        pane.select("phone", "vm");
        let p = pane.preview(&State::default()).expect("preview");
        assert!(p.whole_machine && !p.is_empty() && p.namespaces.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn retention_names_the_oldest_beyond_keep_and_those_past_the_age() {
        let (pane, dir) = pane_with("keep", &[("a", "d1", 100), ("b", "d1", 200), ("c", "d1", 300), ("x", "d2", 50)]);
        let keep2 = pane.retention_plan(Retention { keep: Some(2), older_than_ms: None }, 1000);
        assert_eq!(keep2, [("d1".to_owned(), "a".to_owned())]);
        let aged = pane.retention_plan(Retention { keep: None, older_than_ms: Some(750) }, 1000);
        assert_eq!(aged, [("d1".to_owned(), "a".to_owned()), ("d1".to_owned(), "b".to_owned()), ("d2".to_owned(), "x".to_owned())]);
        let both = pane.retention_plan(Retention { keep: Some(2), older_than_ms: Some(850) }, 1000);
        assert_eq!(both, [("d1".to_owned(), "a".to_owned()), ("d2".to_owned(), "x".to_owned())]);
        assert!(pane.retention_plan(Retention::default(), 1000).is_empty());
        assert!(dir.join("android").join("d1").join("a").join("manifest.json").exists(), "planning deletes nothing");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn selection_survives_a_rescan_and_clears_when_the_snapshot_goes() {
        let (mut pane, dir) = pane_with("select", &[("a", "d1", 100), ("b", "d1", 200)]);
        pane.select("d1", "a");
        assert_eq!(pane.selected(), Some(("d1", "a")));
        save(&dir, &api36("c", "d1", 300));
        pane.rescan(&dir);
        assert_eq!(pane.selected(), Some(("d1", "a")));
        assert_eq!(pane.rows().iter().filter(|r| r.selected).map(|r| r.name.as_str()).collect::<Vec<_>>(), ["a"]);
        assert!(pane.text().contains("> a "));
        std::fs::remove_dir_all(dir.join("android").join("d1").join("a")).expect("rm");
        pane.rescan(&dir);
        assert_eq!(pane.selected(), None);
        pane.select("d1", "nope");
        assert_eq!(pane.selected(), None);
        pane.select("d1", "b");
        pane.clear_selection();
        assert_eq!(pane.selected(), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
