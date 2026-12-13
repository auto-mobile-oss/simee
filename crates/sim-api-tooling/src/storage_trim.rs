//! `reclaim {trim: true}` (#2751): a shut-down iOS simulator's regenerable data removed and the
//! device kept. Which pieces a device may lose is `sim_core::device_trim`; this module finds them
//! under the device's `data` directory, measures them for the plan, and removes what a reviewed
//! plan named after checking again, right before it deletes, that the device is shut down (its
//! `device.plist` and no `launchd_sim` for it) and still may lose each piece (the `slim` profile in
//! simee's launchd ledger for the device).
//!
//! Only entries of a piece's directory go: the directory stays, a symlink is removed as itself
//! (never followed), and a piece whose directory isn't a plain directory inside the device's data
//! directory is skipped.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_core::device_trim::{self as trim, Piece};
use sim_core::storage::Item;

/// One piece found on a device: its entries and their allocated bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub piece: &'static Piece,
    pub entries: Vec<PathBuf>,
    pub bytes: u64,
}

/// What a trim of one device removes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    pub slim: bool,
    /// The pieces with at least one entry, in [`trim::PIECES`]' order.
    pub found: Vec<Found>,
}

impl Plan {
    pub fn bytes(&self) -> u64 {
        self.found.iter().map(|f| f.bytes).sum()
    }

    pub fn names(&self) -> Vec<String> {
        self.found.iter().map(|f| f.piece.name.to_owned()).collect()
    }

    /// The plan's lines for the token: the device and each piece it loses.
    pub fn token_lines(&self, id: &str) -> Vec<String> {
        self.found.iter().map(|f| format!("trim\t{id}\t{}", f.piece.name)).collect()
    }

    pub fn to_json(&self) -> Value {
        json!({
            "profile": if self.slim { Value::from(trim::SLIM) } else { Value::Null },
            "bytes": self.bytes(),
            "pieces": self.found.iter().map(|f| json!({
                "name": f.piece.name,
                "path": f.piece.dir,
                "entries": f.entries.len(),
                "bytes": f.bytes,
                "comes_back": f.piece.comes_back,
            })).collect::<Vec<_>>(),
        })
    }
}

/// Where a device's facts are read: the live host, or a fake tree in tests.
pub(crate) trait Facts {
    /// The text of simee's launchd ledger for `udid`; `None` when there is none.
    fn ledger(&self, udid: &str) -> Result<Option<String>, String>;
    /// Whether a `launchd_sim` runs for `udid`.
    fn running(&self, udid: &str) -> Result<bool, String>;
}

/// The live host: the ledger beside the device's launchd overrides, and `ps`.
pub(crate) struct LiveFacts;

impl Facts for LiveFacts {
    fn ledger(&self, udid: &str) -> Result<Option<String>, String> {
        let path = sim_core::launchd::ledger_path(udid);
        match std::fs::read_to_string(&path) {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    fn running(&self, udid: &str) -> Result<bool, String> {
        let o = std::process::Command::new("ps").args(["-axww", "-o", "command="]).output().map_err(|e| format!("ps: {e}"))?;
        if !o.status.success() {
            return Err(format!("ps exited with {}", o.status));
        }
        Ok(sim_core::coresim_leftovers::running_udids(&String::from_utf8_lossy(&o.stdout)).contains(&udid.to_ascii_uppercase()))
    }
}

/// The device directory of `item`, checked to be a simulator's (named for its UDID).
pub(crate) fn device_dir(item: &Item) -> Result<PathBuf, String> {
    let dir = PathBuf::from(item.path.as_deref().ok_or("it has no path")?);
    if dir.file_name().and_then(|n| n.to_str()) != Some(item.id.as_str()) {
        return Err(format!("{} isn't the directory of {}", dir.display(), item.id));
    }
    Ok(dir)
}

/// Checks that the device in `dir` is shut down now: its `device.plist` says so and no
/// `launchd_sim` runs for it.
pub(crate) fn check_shut_down(dir: &Path, udid: &str, facts: &dyn Facts) -> Result<(), String> {
    check_state(dir, udid)?;
    check_not_running(udid, facts)
}

/// Checks that the `device.plist` in `dir` says the device is shut down.
pub(crate) fn check_state(dir: &Path, udid: &str) -> Result<(), String> {
    let state = sim_prefs_links::prefs::ios::state(dir);
    if !trim::is_shut_down(state) {
        let what = state.map_or_else(|| "can't be read".to_owned(), |n| sim_core::device::DeviceState::from_raw(n).as_str().to_owned());
        return Err(format!("device {udid} isn't shut down (its state {what}): kept"));
    }
    Ok(())
}

/// Checks that no `launchd_sim` runs for `udid`.
pub(crate) fn check_not_running(udid: &str, facts: &dyn Facts) -> Result<(), String> {
    if facts.running(udid)? {
        return Err(format!("device {udid} has a launchd_sim running: kept"));
    }
    Ok(())
}

/// Refuses `dir` unless lstat says it is a plain directory: a symlink is never followed.
pub(crate) fn require_plain_dir(dir: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() => Ok(()),
        Ok(_) => Err(format!("{} is a symlink or not a directory: device kept", dir.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", dir.display())),
    }
}

/// The entries of `piece` under `data`, when its directory is a plain directory inside `data`.
fn entries(data: &Path, piece: &'static Piece) -> Result<Vec<PathBuf>, String> {
    // A symlinked component on the way (`Library` pointing elsewhere) would take the trim out of
    // the device: the device is refused. Nothing is canonicalized; each component is lstat'ed.
    let mut dir = data.to_path_buf();
    let parts: Vec<_> = Path::new(piece.dir).components().collect();
    for (i, part) in parts.iter().enumerate() {
        dir.push(part);
        match std::fs::symlink_metadata(&dir) {
            Ok(m) if m.is_dir() => {}
            // The piece directory itself, a symlink or a file: that piece is skipped.
            Ok(_) if i + 1 == parts.len() => return Ok(Vec::new()),
            Ok(_) => return Err(format!("{} is a symlink or not a directory: device kept", dir.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        }
    }
    let mut out: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_str().is_some_and(|n| trim::is_entry(piece, n)))
        .map(|e| e.path())
        .collect();
    out.sort();
    Ok(out)
}

/// The trim of `item`: the pieces it may lose and their sizes (`sizes: false` counts none).
pub(crate) fn plan(item: &Item, facts: &dyn Facts, sizes: bool) -> Result<Plan, String> {
    let dir = device_dir(item)?;
    let slim = trim::runs_slim(facts.ledger(&item.id)?.as_deref());
    let data = dir.join("data");
    require_plain_dir(&dir)?;
    require_plain_dir(&data)?;
    let mut found = Vec::new();
    for piece in trim::pieces(slim) {
        let entries = entries(&data, piece)?;
        if entries.is_empty() {
            continue;
        }
        let bytes = if sizes {
            crate::sizer::sizes(&entries, crate::sizer::workers(), &mut |_, _, _| {}, &|| false).map_or(0, |b| b.iter().sum())
        } else {
            0
        };
        found.push(Found { piece, entries, bytes });
    }
    Ok(Plan { slim, found })
}

/// Removes from `item` the pieces `planned` names that it still may lose, after checking that it
/// is shut down. The bytes freed (as measured right before), or what failed.
pub(crate) fn run(item: &Item, planned: &[String], facts: &dyn Facts) -> Result<u64, String> {
    let dir = device_dir(item)?;
    check_shut_down(&dir, &item.id, facts)?;
    let now = plan(item, facts, true)?;
    let allowed = trim::still_allowed(planned, now.slim);
    let mut freed = 0u64;
    let mut failed: Vec<String> = Vec::new();
    for f in now.found.iter().filter(|f| allowed.contains(&f.piece.name)) {
        // Right before each piece: a boot started since the last one stops the rest.
        check_shut_down(&dir, &item.id, facts)?;
        for entry in &f.entries {
            let bytes = crate::tooling::allocated(entry);
            match remove(entry) {
                Ok(()) => freed += bytes,
                Err(e) => failed.push(e),
            }
        }
    }
    match failed.first() {
        None => Ok(freed),
        Some(first) => Err(format!(
            "{} of its entries couldn't be removed (first: {first}); {} freed",
            failed.len(),
            sim_core::storage::human_bytes(freed)
        )),
    }
}

/// Removes one entry: a directory with what it holds, anything else (a file, a symlink) as itself.
fn remove(entry: &Path) -> Result<(), String> {
    let m = std::fs::symlink_metadata(entry).map_err(|e| format!("{}: {e}", entry.display()))?;
    let r = if m.is_dir() { std::fs::remove_dir_all(entry) } else { std::fs::remove_file(entry) };
    r.map_err(|e| format!("{}: {e}", entry.display()))
}

#[cfg(test)]
#[path = "storage_trim_tests.rs"]
mod tests;
