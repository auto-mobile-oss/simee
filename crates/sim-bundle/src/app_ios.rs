//! One iOS app as a bundle (#174): the app's bundle container (the signed `.app`), its data
//! container, its preferences and the group containers it is entitled to, read from the
//! simulator's data directory and put into another device's own containers.
//!
//! The bundle keeps the containers' device layout (`data/Containers/Data/Application/<UUID>/...`)
//! so the whole-device export's tree rules apply as they are: the same symlinks are refused, the
//! same directories (`Library/Caches`, `tmp`) stay empty. What differs is the receiving side: a
//! container's UUID belongs to its device, so an import finds the destination's own container
//! for the app (by the identifier in its metadata file, never trusting a path from the bundle)
//! and replaces what is in it, keeping its metadata file.
//!
//! The simulator service is [`ios::Service`](crate::ios::Service) and what only the host
//! knows (reading a plist, installing, launching) is [`Host`]; tests fake both.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use sim_core::platform::Platform;

use crate::app::{self, AppInfo, Include, Layout, Part, PartKind};
use crate::ios::{DATA, Service, Simulator, Walk, apply_tree, io, link_refusal, mode, refused_links, walk_dir};
use crate::{
    Contents, Device, Entry, EntryKind, Error, Extracted, Identity, IosSimulator, Manifest, Options, Reader, Result, Summary, safe_path,
};

/// The file in each container that names it. A container's UUID is its directory's name and its
/// metadata is the device's own: an import never writes one.
pub const METADATA: &str = ".com.apple.mobile_container_manager.metadata.plist";

/// What only the host can do for a simulator's app.
pub trait Host {
    /// The identifier a container's metadata names.
    fn container_id(&self, dir: &Path) -> Option<String>;
    /// The app groups the app bundle (`<Bundle container>/<Name>.app`'s parent) is entitled to.
    fn entitled_groups(&self, bundle: &Path) -> Vec<String>;
    /// The app's version and build, from its `Info.plist`.
    fn version(&self, app: &Path) -> (Option<String>, Option<String>);
    /// Installs the `.app` at `app` on the booted device.
    fn install(&self, udid: &str, app: &Path) -> std::result::Result<(), String>;
    /// Starts the app once and stops it, so iOS makes its data container.
    fn ensure_data(&self, udid: &str, bundle_id: &str) -> std::result::Result<(), String>;
    /// Stops the app (not running is fine).
    fn terminate(&self, udid: &str, bundle_id: &str) -> std::result::Result<(), String>;
}

/// Where an app's containers are on a device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub bundle: Option<PathBuf>,
    pub data: Option<PathBuf>,
    /// (group identifier, container) for each group the app is entitled to that has one.
    pub groups: Vec<(String, PathBuf)>,
}

fn under(base: &Path, host: &dyn Host) -> Vec<(String, PathBuf)> {
    let Ok(read) = fs::read_dir(base) else { return Vec::new() };
    let mut dirs: Vec<PathBuf> = read.flatten().map(|e| e.path()).collect();
    dirs.sort();
    dirs.into_iter().filter_map(|d| Some((host.container_id(&d)?, d))).collect()
}

/// The containers on the device whose data directory is `data_dir` that belong to `id`.
pub fn find(host: &dyn Host, data_dir: &Path, id: &str) -> Found {
    let at = |kind: &str, what: &str| data_dir.join("Containers").join(kind).join(what);
    let pick = |kind: &str| under(&at(kind, "Application"), host).into_iter().find(|(i, _)| i == id).map(|p| p.1);
    let bundle = pick("Bundle");
    let wanted: BTreeSet<String> = bundle.as_deref().map(|b| host.entitled_groups(b)).unwrap_or_default().into_iter().collect();
    let groups = under(&at("Shared", "AppGroup"), host).into_iter().filter(|(g, _)| wanted.contains(g)).collect();
    Found { bundle, data: pick("Data"), groups }
}

/// What an export wrote.
#[derive(Clone, Debug)]
pub struct Exported {
    pub manifest: Manifest,
    pub summary: Summary,
    /// The directories whose contents stayed out, at their paths in the bundle.
    pub left_out: Vec<String>,
}

fn rel_in(data_dir: &Path, dir: &Path) -> Result<String> {
    dir.strip_prefix(data_dir)
        .ok()
        .and_then(|p| p.to_str())
        .map(str::to_owned)
        .ok_or_else(|| Error::Refused(format!("{} isn't in the device's data directory", dir.display())))
}

/// `container` of the device at `data_dir` as bundle contents: its walk, less its metadata file.
fn walk_container(data_dir: &Path, container: &Path) -> Result<(Walk, String)> {
    let rel = rel_in(data_dir, container)?;
    let at = format!("{DATA}/{rel}");
    let meta = fs::symlink_metadata(container).map_err(io(container))?;
    let mut w = Walk::default();
    w.tree.push(Entry { path: at.clone(), kind: EntryKind::Dir, mode: mode(&meta), target: None });
    walk_dir(data_dir, container, &rel, &mut w)?;
    let skip = format!("{at}/{METADATA}");
    w.tree.retain(|e| e.path != skip);
    w.disks.retain(|d| d.0 != skip);
    Ok((w, at))
}

/// Keeps of `w` (a container at `at`) only the preferences.
fn only_prefs(w: &mut Walk, at: &str) {
    let keep = |p: &str| {
        p == at
            || p == format!("{at}/Library")
            || p == format!("{at}/Library/Preferences")
            || p.starts_with(&format!("{at}/Library/Preferences/"))
    };
    w.tree.retain(|e| keep(&e.path));
    w.disks.retain(|d| keep(&d.0));
    w.left_out.retain(|p| keep(p));
}

fn part_of(kind: PartKind, at: &str, name: Option<String>, w: &Walk) -> Part {
    let files = w.disks.len() as u64;
    let bytes = w.disks.iter().map(|d| fs::metadata(&d.1).map_or(0, |m| m.len())).sum();
    Part { kind, path: at.to_owned(), layout: Layout::Tree, name, files, bytes }
}

fn merge(into: &mut Walk, from: Walk) {
    into.disks.extend(from.disks);
    into.tree.extend(from.tree);
    into.dropped.extend(from.dropped);
    into.left_out.extend(from.left_out);
}

/// Exports app `id` of simulator `udid` to `to` (a `.tar` file, else a new directory): the parts
/// `include` names that the app has. The device may be running; an app that writes while it is
/// read fails the export (`Changed`), so stop it first for a consistent copy.
pub fn export(svc: &dyn Service, host: &dyn Host, udid: &str, id: &str, include: Include, to: &Path, opts: &Options) -> Result<Exported> {
    let d = svc.device(udid).map_err(Error::Refused)?;
    if !d.data_dir.is_dir() {
        return Err(Error::Refused(format!("{} has no data directory yet (boot it once)", d.name)));
    }
    let runtimes = svc.runtimes().map_err(Error::Refused)?;
    let rt = runtimes.iter().find(|r| r.identifier.eq_ignore_ascii_case(&d.runtime)).ok_or_else(|| {
        Error::Refused(format!("{}'s runtime {} isn't installed here, so the bundle can't name its build", d.name, d.runtime))
    })?;
    let found = find(host, &d.data_dir, id);
    if found.data.is_none() && found.bundle.is_none() {
        return Err(Error::Refused(format!("{id} isn't installed on {} (`apps` lists what is)", d.name)));
    }
    let mut all = Walk::default();
    let mut parts = Vec::new();
    let mut skipped = Vec::new();
    let mut version = (None, None);
    if include.binary {
        match &found.bundle {
            Some(b) => {
                let (w, at) = walk_container(&d.data_dir, b)?;
                parts.push(part_of(PartKind::Binary, &at, None, &w));
                if let Some(app) =
                    fs::read_dir(b).ok().and_then(|r| r.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "app")))
                {
                    version = host.version(&app);
                }
                merge(&mut all, w);
            }
            None => skipped.push(
                "binary: the app has no bundle container here (it is part of the runtime), so there is no binary to export".to_owned(),
            ),
        }
    }
    if include.data || include.prefs {
        match &found.data {
            Some(c) => {
                let (mut w, at) = walk_container(&d.data_dir, c)?;
                let kind = if include.data { PartKind::Data } else { PartKind::Prefs };
                if !include.data {
                    only_prefs(&mut w, &at);
                }
                parts.push(part_of(kind, &at, None, &w));
                merge(&mut all, w);
            }
            None => skipped.push("data: the app has no data container yet (it has never run on this device)".to_owned()),
        }
    }
    if include.data {
        for (group, dir) in &found.groups {
            let (w, at) = walk_container(&d.data_dir, dir)?;
            parts.push(part_of(PartKind::Group, &at, Some(group.clone()), &w));
            merge(&mut all, w);
        }
    }
    if parts.is_empty() {
        return Err(Error::Refused(format!("nothing to export of {id}: {}", skipped.join("; "))));
    }
    // Drop what an import would refuse; dropping a link changes where others lead, so again
    // until none is left.
    loop {
        let refused: BTreeSet<String> = refused_links(&all.tree).into_iter().map(|e| e.path.clone()).collect();
        if refused.is_empty() {
            break;
        }
        all.tree.retain(|e| !refused.contains(&e.path));
        all.dropped.extend(refused.into_iter().map(|p| format!("{p} (a symlink to a host path)")));
    }
    let info = AppInfo { id: id.to_owned(), version: version.0, build: version.1, parts, access: "host files".into(), uid: None };
    let identity = Identity::Ios(IosSimulator {
        device_type: d.device_type.clone(),
        runtime: rt.identifier.clone(),
        build: rt.build.clone(),
        version: rt.version.clone(),
        runtime_name: rt.name.clone(),
    });
    let mut dropped = all.dropped;
    dropped.extend(skipped);
    let header = app::manifest(
        Platform::Ios,
        Device { name: d.name.clone(), form_factor: d.form_factor.clone() },
        identity,
        info,
        dropped,
        all.tree,
    );
    let contents = Contents { disks: all.disks, files: Vec::new() };
    let (manifest, summary) = app::export(header, &contents, to, opts)?;
    Ok(Exported { manifest, summary, left_out: all.left_out })
}

/// What an import did.
#[derive(Clone, Debug)]
pub struct Imported {
    pub id: String,
    /// The parts put in, by kind (an iOS group by its identifier).
    pub applied: Vec<String>,
    /// What wasn't, with why.
    pub skipped: Vec<String>,
    pub installed: bool,
    pub extracted: Extracted,
    pub manifest: Manifest,
}

/// The `.app` in `dir` (a bundle container).
fn app_in(dir: &Path) -> Option<PathBuf> {
    fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "app"))
}

fn remove(p: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(p).map_err(io(p))?;
    if meta.is_dir() { fs::remove_dir_all(p) } else { fs::remove_file(p) }.map_err(io(p))
}

/// Moves the children of `src` into `dst`, a file over a file; a directory both have is entered.
fn move_into(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst).map_err(io(dst))?;
    for e in fs::read_dir(src).map_err(io(src))? {
        let from = e.map_err(io(src))?.path();
        let to = dst.join(from.file_name().unwrap_or_default());
        let (a, b) = (fs::symlink_metadata(&from).map_err(io(&from))?, fs::symlink_metadata(&to).ok());
        match b {
            Some(b) if a.is_dir() && b.is_dir() => move_into(&from, &to)?,
            Some(_) => {
                remove(&to)?;
                fs::rename(&from, &to).map_err(io(&to))?;
            }
            None => fs::rename(&from, &to).map_err(io(&to))?,
        }
    }
    Ok(())
}

/// Empties container `dest` but for its own metadata file, then moves `src`'s contents in.
fn replace_container(src: &Path, dest: &Path) -> Result<()> {
    for e in fs::read_dir(dest).map_err(io(dest))? {
        let p = e.map_err(io(dest))?.path();
        if p.file_name().is_some_and(|n| n != METADATA) {
            remove(&p)?;
        }
    }
    move_into(src, dest)
}

fn major(version: &str) -> Option<u32> {
    version.split('.').next()?.parse().ok()
}

/// Refuses a part whose path isn't a plain container directory of the bundle: a path with `..`, a
/// root, a backslash or an empty or `.` component, one outside `data/Containers/`, one that isn't a
/// directory entry of the tree, or one that is or lies under a symlink of the tree. The path is
/// joined to the staging directory and its contents moved into a container, so it must never
/// lead anywhere else.
fn check_part(part: &Part, tree: &[Entry]) -> Result<()> {
    let bad = |why: &str| Error::Refused(format!("the bundle's {:?} part is at `{}`, which {why}", part.kind, part.path));
    let path = part.path.as_str();
    if !safe_path(path) {
        return Err(bad("isn't a normal relative path (no `..`, root, `.` or empty component)"));
    }
    if part.layout != Layout::Tree || !path.starts_with(&format!("{DATA}/Containers/")) {
        return Err(bad("isn't a container in a data directory"));
    }
    if !tree.iter().any(|e| e.path == path && e.kind == EntryKind::Dir) {
        return Err(bad("isn't a directory the bundle holds"));
    }
    let under_link = |e: &&Entry| {
        e.kind == EntryKind::Symlink && (path == e.path || path.strip_prefix(e.path.as_str()).is_some_and(|r| r.starts_with('/')))
    };
    if tree.iter().any(|e| under_link(&e)) {
        return Err(bad("is, or lies under, a symlink"));
    }
    Ok(())
}

/// Puts the app bundle `reader` holds into simulator `udid`: the binary installed (when the bundle
/// has it), the data container replaced, the preferences laid over, the groups replaced. The device
/// must be booted to install; the app is stopped first.
pub fn import(svc: &dyn Service, host: &dyn Host, reader: Reader, udid: &str) -> Result<Imported> {
    let m = reader.manifest().clone();
    let info = app::app_of(&m, Platform::Ios)?.clone();
    let Identity::Ios(src) = &m.identity else {
        return Err(Error::Refused("the bundle's manifest names no iOS runtime".into()));
    };
    let d: Simulator = svc.device(udid).map_err(Error::Refused)?;
    let runtimes = svc.runtimes().map_err(Error::Refused)?;
    if let (Some(have), Some(want)) = (runtimes.iter().find(|r| r.identifier.eq_ignore_ascii_case(&d.runtime)), major(&src.version))
        && major(&have.version).is_some_and(|h| h < want)
    {
        return Err(Error::Refused(format!(
            "the app was exported on iOS {} and {} runs {}: an older iOS may not read its data; import into iOS {} or newer",
            src.version, d.name, have.version, src.version
        )));
    }
    let containers = format!("{DATA}/Containers/");
    for part in &info.parts {
        check_part(part, &m.tree)?;
    }
    if let Some(p) = m.tree.iter().map(|e| &e.path).chain(m.disks.iter().map(|d| &d.path)).find(|p| !p.starts_with(&containers)) {
        return Err(Error::Refused(format!("the bundle holds `{p}`, which isn't in a container")));
    }
    if let Some(why) = link_refusal(&m.tree) {
        return Err(Error::Refused(why));
    }
    let wants_install = info.part(PartKind::Binary).is_some();
    if wants_install && d.shut_down {
        return Err(Error::Refused(format!("{} must be booted to install the app (it is {}); boot it and import again", d.name, d.state)));
    }
    let device_dir = d.data_dir.parent().ok_or_else(|| Error::Refused(format!("{} has no parent", d.data_dir.display())))?;
    let staging = device_dir.join(".simee-app-import.partial");
    if staging.exists() {
        fs::remove_dir_all(&staging).map_err(io(&staging))?;
    }
    fs::create_dir(&staging).map_err(io(&staging))?;
    let done = (|| {
        let extracted = reader.extract(&staging)?;
        apply_tree(&staging, &m.tree)?;
        let mut applied = Vec::new();
        let mut skipped = Vec::new();
        let mut installed = false;
        if let Some(part) = info.part(PartKind::Binary) {
            let app = app_in(&staging.join(&part.path)).ok_or_else(|| Error::Refused("the bundle's binary part holds no .app".into()))?;
            host.install(udid, &app).map_err(|e| Error::Refused(format!("installing the app: {e}")))?;
            installed = true;
            applied.push("binary".to_owned());
        }
        let mut found = find(host, &d.data_dir, &info.id);
        if found.bundle.is_none() && found.data.is_none() && !installed {
            return Err(Error::Refused(format!(
                "{} isn't installed on {} and the bundle has no binary: install it, or export with `include: [\"binary\", ...]`",
                info.id, d.name
            )));
        }
        let wants_data = info.parts.iter().any(|p| matches!(p.kind, PartKind::Data | PartKind::Prefs));
        if wants_data {
            let _ = host.terminate(udid, &info.id);
            if found.data.is_none() {
                host.ensure_data(udid, &info.id)
                    .map_err(|e| Error::Refused(format!("starting the app once to make its data container: {e}")))?;
                found = find(host, &d.data_dir, &info.id);
            }
        }
        for part in &info.parts {
            let src = staging.join(&part.path);
            // Whatever the tree said, what was extracted must be a real directory, not a link.
            if fs::symlink_metadata(&src).is_ok_and(|m| !m.is_dir()) {
                return Err(Error::Refused(format!("the bundle's {:?} part at `{}` isn't a directory", part.kind, part.path)));
            }
            match part.kind {
                PartKind::Binary | PartKind::External => {}
                PartKind::Data | PartKind::Prefs => {
                    let Some(dest) = &found.data else {
                        return Err(Error::Refused(format!("{} has no data container for {} after starting it", d.name, info.id)));
                    };
                    if part.kind == PartKind::Data {
                        replace_container(&src, dest)?;
                    } else {
                        move_into(&src, dest)?;
                    }
                    applied.push(format!("{:?}", part.kind).to_lowercase());
                }
                PartKind::Group => {
                    let name = part.name.clone().unwrap_or_default();
                    match found.groups.iter().find(|(g, _)| *g == name) {
                        Some((_, dest)) => {
                            replace_container(&src, dest)?;
                            applied.push(format!("group {name}"));
                        }
                        None => skipped.push(format!(
                            "group {name}: this device has no container for it yet (the app makes it when it first needs it), so its files weren't put in"
                        )),
                    }
                }
            }
        }
        Ok((extracted, applied, skipped, installed))
    })();
    let _ = fs::remove_dir_all(&staging);
    let (extracted, applied, skipped, installed) = done?;
    Ok(Imported { id: info.id, applied, skipped, installed, extracted, manifest: m })
}

#[cfg(all(test, unix))]
#[path = "app_ios_tests.rs"]
mod tests;
