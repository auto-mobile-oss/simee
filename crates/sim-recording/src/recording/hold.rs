//! Holds: a client says it is copying a recording, and until it releases the hold or the hold ends, nothing
//! simee does on its own takes files away from under it (#6298).
//!
//! A hold is a random id with an optional label and a length, in `hold.json` beside the manifest: a hold or a
//! release changes no sealed byte. Several clients can hold one recording, each releasing its own. It isn't a
//! way to keep a recording: it ends by itself, after [`MAX_TTL_S`] at the latest.
//!
//! - **What it stops:** pruning, [`RecordingStore::delete`] (not [`RecordingStore::delete_held`]) and the removal
//!   of what the WebM replaced. A transcode under a hold runs and commits; `video/` and `audio/` stay until
//!   [`RecordingStore::clear_superseded`] finds no hold: at the release, or at the next
//!   [`RecordingStore::sweep`] (every prune and every start of the transcode worker).
//! - **What it doesn't stop:** a newer version of a file in the old one's place, which the listing gives another
//!   [`version`](super::files::Listed::version): the WebM when a retry gets its sound in, and a client's track that
//!   is imported again.
//! - **Its time** is wall time. On a recording that is still being made it counts from the end, so a long take
//!   doesn't outlive it. A start in the future means that the clock was set back: the hold then starts now, so it
//!   never lasts longer than its length from when it is looked at. One that ended stays ended.
//! - **A full disk** stops no release, since a release may be what makes room: where
//!   no new `hold.json` can be written, one byte of the old one is changed in place. A hold that runs out
//!   meanwhile is marked the same way: it holds nothing back, and the file stays until a look at the holds can
//!   write it and log the end.
//! - **Races.** `hold.json` changes only under `manifest.lock`, and whoever removes something looks at the
//!   holds under the same hold of that lock as it takes the files away. So a hold that was granted either finds
//!   everything there, or a recording whose manifest already names the WebM. What is removed is first renamed
//!   to a hidden `.gone-*` name under the lock, and deleted after it is let go: a crash in between leaves only
//!   that, for the next sweep.
//!
//! **Locks.** Only `manifest.lock` is taken here, never while holding it already, and never `seal.lock`: the
//! order `seal.lock`, then `manifest.lock` ([`super::files`]) stands.

use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use sim_core::cert::datetime_ms;
use sim_core::entropy;
use sim_core::hostfs::FileExt;
use sim_core::perf::{private_file, replace_file};
use sim_core::serve_log;

use super::files::{lock_present, open_own, superseded_dirs};
use super::manifest::Extra;
use super::store::{MANIFEST, RecordingStore, read_manifest, read_settled};

/// The holds, in the recording's directory.
pub const HOLDS: &str = "hold.json";
/// How long a hold lasts when its client doesn't say.
pub const DEFAULT_TTL_S: u64 = 3600;
/// The longest a hold can last without being renewed: 7 days.
pub const MAX_TTL_S: u64 = 7 * 24 * 3600;
/// Holds on one recording at a time.
pub const MAX_HOLDS: usize = 16;
/// The longest label, in bytes.
pub const MAX_LABEL: usize = 128;
/// Ended holds that are remembered, so that a client can be told what became of its own.
const MAX_ENDED: usize = 16;
/// More than a file of [`MAX_HOLDS`] can have.
const MAX_FILE: u64 = 256 * 1024;
/// What a directory is called between being taken out of the recording and being deleted.
const GONE: &str = ".gone-";
/// What every id begins with.
const ID: &str = "hold-";
/// What [`mark`] puts in place of the first letter of a released hold's id.
const RELEASED: u8 = b'-';
/// The same for one that ran out, until its end is logged. An older simee takes the id for another one, and the
/// hold still ends by its time.
const ENDED: u8 = b'+';

/// One client's hold on a recording.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub id: String,
    /// What the client calls it, for whoever finds the recording held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// How long it lasts from its start.
    pub ttl_ms: u64,
    /// `None` while the recording is still being made: the time counts from its end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_unix_ms: Option<u64>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Hold {
    /// When it ends; `None` while its time hasn't begun.
    pub fn until_unix_ms(&self) -> Option<u64> {
        self.start_unix_ms.map(|s| s.saturating_add(self.ttl_ms))
    }

    fn is_over(&self, now: u64) -> bool {
        self.until_unix_ms().is_some_and(|until| until <= now)
    }
}

/// `` `web player` until 2026-12-30 19:00:00 UTC ``, as a refusal names it. Its id stays with who took it:
/// it is what lets go of the hold.
impl std::fmt::Display for Hold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.label {
            Some(label) => write!(f, "`{label}`")?,
            None => write!(f, "a program that gave no label")?,
        }
        match self.until_unix_ms() {
            Some(until) => write!(f, " until {} UTC", datetime_ms(i64::try_from(until).unwrap_or(i64::MAX))),
            None => write!(f, " until {} s after the recording ends", self.ttl_ms / 1000),
        }
    }
}

/// A hold whose time ran out before it was released.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub ended_unix_ms: u64,
    #[serde(flatten)]
    pub extra: Extra,
}

/// A recording's holds, as `hold.json` has them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holds {
    /// The ones that count now.
    #[serde(default)]
    pub active: Vec<Hold>,
    /// The last that ran out, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ended: Vec<Ended>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// What a look at the holds under `manifest.lock` found.
struct Look {
    holds: Holds,
    /// Those that ran out and whose end isn't logged: `hold.json` still has them among the active ones.
    unlogged: Vec<Hold>,
}

impl Look {
    /// Writes the holds, and once that is done logs what ran out: so each end is logged once.
    fn save(&mut self, dir: &Path) -> io::Result<()> {
        write(dir, &self.holds)?;
        self.log(dir);
        Ok(())
    }

    fn log(&mut self, dir: &Path) {
        for h in self.unlogged.drain(..) {
            serve_log::warn("sim_recording", &format!("simee: {}: the hold of {h} ended without a release", dir.display()));
        }
    }
}

/// What [`RecordingStore::clear_superseded`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cleared {
    /// Nothing that the WebM replaced is left in the recording.
    Done,
    /// A hold keeps it there.
    Held,
}

/// Where [`clear`] is, for a test that puts something between two steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// No hold was found, and nothing is renamed yet; the lock is held.
    Unheld,
    /// Everything is renamed and the lock let go; nothing is deleted yet.
    Renamed,
}

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

/// The host's wall clock.
pub(super) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The length a client asks for, in ms.
fn check_ttl(ttl_s: Option<u64>) -> io::Result<u64> {
    match ttl_s.unwrap_or(DEFAULT_TTL_S) {
        s @ 1..=MAX_TTL_S => Ok(s * 1000),
        s => Err(invalid(format!("a hold lasts 1 to {MAX_TTL_S} seconds (7 days), not {s}: renew it to hold on for longer"))),
    }
}

/// A client's label; an empty one is none.
fn check_label(label: &str) -> io::Result<Option<String>> {
    if label.len() > MAX_LABEL || label.chars().any(char::is_control) {
        return Err(invalid(format!("a hold's label is at most {MAX_LABEL} bytes without control characters")));
    }
    Ok((!label.is_empty()).then(|| label.to_owned()))
}

/// When `path` itself (not what a link names) last changed.
fn modified_ms(path: &Path) -> Option<u64> {
    let changed = fs::symlink_metadata(path).ok()?.modified().ok()?;
    Some(changed.duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)))
}

/// Stands for the holds of a file that doesn't say them: as long as any of them can last.
fn unknown(id: String, start_unix_ms: Option<u64>) -> Hold {
    Hold { id, label: Some(format!("{HOLDS} was damaged")), ttl_ms: MAX_TTL_S * 1000, start_unix_ms, extra: Extra::new() }
}

fn new_id() -> io::Result<String> {
    Ok(format!("{ID}{}", entropy::hex(8)?))
}

fn damaged(why: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{HOLDS}: {why}"))
}

/// The bytes of `hold.json`; `None` when there is none.
fn read_bytes(dir: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    match open_own(dir, HOLDS) {
        Ok(f) => drop(f.take(MAX_FILE + 1).read_to_end(&mut bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        // A link, or no file at all.
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => return Err(damaged(e)),
        Err(e) => return Err(e),
    }
    if bytes.len() as u64 > MAX_FILE { Err(damaged("too long")) } else { Ok(Some(bytes)) }
}

/// `hold.json` as it is, empty when there is none, and the holds that ran out without a line in the log.
/// `InvalidData` when it is damaged.
fn read_all(dir: &Path) -> io::Result<(Holds, Vec<Hold>)> {
    let Some(bytes) = read_bytes(dir)? else { return Ok((Holds::default(), Vec::new())) };
    let mut holds: Holds = serde_json::from_slice(&bytes).map_err(damaged)?;
    let marked = |h: &Hold, with: u8| h.id.as_bytes().first() == Some(&with);
    holds.active.retain(|h| !marked(h, RELEASED));
    for h in &mut holds.active {
        h.ttl_ms = h.ttl_ms.min(MAX_TTL_S * 1000);
    }
    let (mut over, active): (Vec<Hold>, Vec<Hold>) = holds.active.into_iter().partition(|h| marked(h, ENDED));
    for h in &mut over {
        h.id.replace_range(..1, &ID[..1]);
    }
    holds.active = active;
    Ok((holds, over))
}

/// [`read_all`]'s first half.
fn read(dir: &Path) -> io::Result<Holds> {
    read_all(dir).map(|(holds, _)| holds)
}

fn remove(dir: &Path) -> io::Result<()> {
    match fs::remove_file(dir.join(HOLDS)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn write(dir: &Path, holds: &Holds) -> io::Result<()> {
    if holds.active.is_empty() && holds.ended.is_empty() && holds.extra.is_empty() {
        return remove(dir);
    }
    replace_file(&dir.join(HOLDS), &serde_json::to_vec(holds)?)
}

/// Records in the `hold.json` that is there that the hold `id` is [`RELEASED`] or [`ENDED`], for when no new one can
/// be written: one byte of it changes in place. That takes no new space (but on a file system that never writes in
/// place), and it can't be cut off half way. [`read_all`] tells it from the others, and the next [`write()`] drops it.
fn mark(dir: &Path, id: &str, with: u8) -> io::Result<()> {
    let bytes = read_bytes(dir)?.unwrap_or_default();
    // No label can look like this: its quotes are escaped.
    let field = format!("\"id\":\"{id}\"");
    let at = bytes.windows(field.len()).position(|w| w == field.as_bytes()).ok_or(io::ErrorKind::NotFound)?;
    let file = private_file().write(true).open(dir.join(HOLDS))?;
    file.write_all_at(&[with], (at + field.len() - id.len() - 1) as u64)?;
    file.sync_all()
}

/// How a hold that ran out is remembered.
fn ended(h: &Hold, now: u64) -> Ended {
    // The clock may have been set back since.
    let at = h.until_unix_ms().map_or(now, |until| until.min(now));
    Ended { id: h.id.clone(), label: h.label.clone(), ended_unix_ms: at, extra: Extra::new() }
}

/// Brings `dir`'s holds up to `now` and returns them: a recording that isn't `live` any more starts the
/// time of those that waited for its end, a start in the future becomes now, and those that ran out are ended.
/// The caller holds `manifest.lock`. That the file can't be written changes nothing in the answer, nor in the next
/// one: a time that begins here begins at the last change of a file, not at this look, and a hold that ran out
/// is marked so in place, to be logged by the first look that can write.
fn refresh(dir: &Path, live: bool, now: u64) -> io::Result<Look> {
    let (was, mut holds, mut unlogged) = match read_all(dir) {
        Ok((holds, over)) => (Some(holds.clone()), holds, over),
        // Somebody may be copying: it is held as long as they could have asked for.
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            serve_log::warn("sim_recording", &format!("simee: {}: {e}; it counts as a hold of 7 days from its last change", dir.display()));
            let start = if live { None } else { modified_ms(&dir.join(HOLDS)) };
            (None, Holds { active: vec![unknown(new_id()?, start)], ..Holds::default() }, Vec::new())
        }
        Err(e) => return Err(e),
    };
    for h in holds.active.iter_mut().chain(&mut unlogged) {
        h.start_unix_ms = match h.start_unix_ms {
            None if live => None,
            // The manifest that says the recording has ended.
            None => Some(modified_ms(&dir.join(MANIFEST)).map_or(now, |s| s.min(now))),
            Some(start) => Some(start.min(now)),
        };
    }
    let (over, active): (Vec<Hold>, Vec<Hold>) = std::mem::take(&mut holds.active).into_iter().partition(|h| h.is_over(now));
    holds.active = active;
    unlogged.extend(over.iter().cloned());
    holds.ended.extend(unlogged.iter().map(|h| ended(h, now)));
    holds.ended.drain(..holds.ended.len().saturating_sub(MAX_ENDED));
    let changed = was.as_ref() != Some(&holds);
    let mut look = Look { holds, unlogged };
    if changed && look.save(dir).is_err() {
        for h in &over {
            // Not marked, it still ends by its time, but for a clock that is set back.
            let _ = mark(dir, &h.id, ENDED);
        }
    }
    Ok(look)
}

/// A recording's manifest just said it has ended: the holds that waited for that begin. The caller holds
/// `manifest.lock`. When this fails or a crash comes first, the next look at the holds makes up for it.
pub(super) fn recording_ended(dir: &Path) {
    let _ = refresh(dir, false, now_ms());
}

/// The holds that count at `now`, read without the lock; one that can't be read is held.
pub(super) fn active(dir: &Path, now: u64) -> Vec<Hold> {
    let mut holds = match read(dir) {
        Ok(holds) => holds.active,
        // As `refresh` counts it.
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            vec![unknown("hold-unknown".into(), modified_ms(&dir.join(HOLDS)).map(|s| s.min(now)))]
        }
        Err(_) => vec![unknown("hold-unknown".into(), None)],
    };
    holds.retain(|h| !h.is_over(now));
    holds
}

/// Whether nobody holds the recording, or why it can't go. The caller holds `manifest.lock` until the
/// files are gone, `hold.json` among them: what ran out is logged here, written or not.
pub(super) fn check_unheld(dir: &Path, live: bool, now: u64) -> io::Result<()> {
    let mut look = refresh(dir, live, now)?;
    let holds = &look.holds.active;
    if holds.is_empty() {
        look.log(dir);
        return Ok(());
    }
    let names: Vec<String> = holds.iter().map(Hold::to_string).collect();
    let why = format!("the recording is held for a copy by {}: release the hold or wait for its end", names.join(", "));
    Err(io::Error::new(io::ErrorKind::ResourceBusy, why))
}

/// The directories an earlier [`clear`] renamed and didn't get to delete.
fn gone_dirs(dir: &Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    entries.flatten().filter(|e| e.file_name().to_string_lossy().starts_with(GONE)).map(|e| e.path()).collect()
}

/// Takes what the WebM replaced out of the recording at `dir`, unless it is held.
fn clear(dir: &Path, now: u64, at: &dyn Fn(Step)) -> io::Result<Cleared> {
    let lock = lock_present(dir)?;
    let m = read_manifest(dir)?;
    let held = !refresh(dir, m.state.is_live(), now)?.holds.active.is_empty();
    let left = superseded_dirs(dir, &m);
    let mut renamed = Ok(());
    if !held && !left.is_empty() {
        at(Step::Unheld);
        for name in &left {
            let to = format!("{GONE}{name}-{}", entropy::hex(4)?);
            // On Windows an open file in it refuses this: the next sweep tries again.
            renamed = renamed.and(fs::rename(dir.join(name), dir.join(to)));
        }
    }
    drop(lock);
    at(Step::Renamed);
    for path in gone_dirs(dir) {
        // Another process may be at the same.
        let _ = fs::remove_dir_all(path);
    }
    renamed?;
    Ok(if held && !left.is_empty() { Cleared::Held } else { Cleared::Done })
}

/// Whether a [`clear`] at `now` would change something, read without the lock.
fn has_leftovers(dir: &Path, now: u64) -> bool {
    let Ok(m) = read_settled(dir) else { return false };
    let stale = match read_all(dir) {
        Ok((holds, unlogged)) => {
            let live = m.state.is_live();
            !unlogged.is_empty()
                || holds.active.iter().any(|h| h.is_over(now) || h.start_unix_ms.map_or(!live, |s| s > now))
                || (holds.active.is_empty() && !superseded_dirs(dir, &m).is_empty())
        }
        Err(e) => e.kind() == io::ErrorKind::InvalidData,
    };
    stale || !gone_dirs(dir).is_empty()
}

impl RecordingStore {
    /// Holds the recording for `ttl_s` seconds ([`DEFAULT_TTL_S`] when not said): from now, or from the
    /// recording's end while it is still being made. No file that is there when this returns is removed until
    /// [`Self::release`] or the end of the hold. A newer version can still replace one: the WebM when a retry gets
    /// its sound in, a client's track that is imported again. The listing then gives it another version.
    pub fn hold(&self, device: &str, id: &str, ttl_s: Option<u64>, label: Option<&str>) -> io::Result<Hold> {
        self.hold_at(device, id, ttl_s, label, now_ms())
    }

    pub(super) fn hold_at(&self, device: &str, id: &str, ttl_s: Option<u64>, label: Option<&str>, now: u64) -> io::Result<Hold> {
        let (ttl_ms, label) = (check_ttl(ttl_s)?, check_label(label.unwrap_or(""))?);
        let dir = self.dir(device, id)?;
        let _lock = lock_present(&dir)?;
        let live = read_manifest(&dir)?.state.is_live();
        let mut look = refresh(&dir, live, now)?;
        let holds = &mut look.holds;
        if holds.active.len() >= MAX_HOLDS {
            return Err(invalid(format!("the recording has {MAX_HOLDS} holds already: release one, or renew yours")));
        }
        let hold = Hold { id: new_id()?, label, ttl_ms, start_unix_ms: (!live).then_some(now), extra: Extra::new() };
        holds.active.push(hold.clone());
        look.save(&dir)?;
        Ok(hold)
    }

    /// Starts the time of the hold `hold` again, `ttl_s` seconds long; `label` is changed when given. One that
    /// was released or has ended is an error: files may have gone since, so the client takes a new hold and
    /// lists the files again.
    pub fn renew_hold(&self, device: &str, id: &str, hold: &str, ttl_s: Option<u64>, label: Option<&str>) -> io::Result<Hold> {
        self.renew_hold_at(device, id, hold, ttl_s, label, now_ms())
    }

    fn renew_hold_at(&self, device: &str, id: &str, hold: &str, ttl_s: Option<u64>, label: Option<&str>, now: u64) -> io::Result<Hold> {
        let (ttl_ms, label) = (check_ttl(ttl_s)?, label.map(check_label).transpose()?);
        let dir = self.dir(device, id)?;
        let _lock = lock_present(&dir)?;
        let live = read_manifest(&dir)?.state.is_live();
        let mut look = refresh(&dir, live, now)?;
        let holds = &mut look.holds;
        let Some(found) = holds.active.iter_mut().find(|h| h.id == hold) else {
            let why = match holds.ended.iter().find(|e| e.id == hold) {
                Some(e) => format!("ended at {} UTC", datetime_ms(i64::try_from(e.ended_unix_ms).unwrap_or(i64::MAX))),
                None => "isn't one of this recording, or was released".into(),
            };
            return Err(invalid(format!("the hold {hold:?} {why}: take a new one and list the files again")));
        };
        found.ttl_ms = ttl_ms;
        found.start_unix_ms = (!live).then_some(now);
        if let Some(label) = label {
            found.label = label;
        }
        let renewed = found.clone();
        look.save(&dir)?;
        Ok(renewed)
    }

    /// Lets go of the hold `hold`; whether it was still there. With the last one go the files that only the
    /// holds kept.
    pub fn release(&self, device: &str, id: &str, hold: &str) -> io::Result<bool> {
        self.release_at(device, id, hold, now_ms())
    }

    fn release_at(&self, device: &str, id: &str, hold: &str, now: u64) -> io::Result<bool> {
        let dir = self.dir(device, id)?;
        let released = {
            let _lock = lock_present(&dir)?;
            let mut look = refresh(&dir, read_manifest(&dir)?.state.is_live(), now)?;
            let had = look.holds.active.len();
            look.holds.active.retain(|h| h.id != hold);
            let released = look.holds.active.len() < had;
            if released && let Err(e) = look.save(&dir) {
                let last = look.holds.active.is_empty();
                // The file goes with the last hold, but not before what ran out is logged.
                let gone = last && look.unlogged.is_empty() && remove(&dir).is_ok();
                if !gone && mark(&dir, hold, RELEASED).is_err() {
                    // Not even a byte in place. The last hold must still be able to go: that is what makes room.
                    if !last || remove(&dir).is_err() {
                        return Err(e);
                    }
                    look.log(&dir);
                }
            }
            released
        };
        // The hold is gone either way: what stays now goes with the next sweep.
        let _ = clear(&dir, now, &|_| {});
        Ok(released)
    }

    /// The recording's holds, without waiting for anybody: those that count now, and the last that ran out.
    /// `InvalidData` when `hold.json` is damaged: the recording is held for 7 days from the file's last change.
    pub fn holds(&self, device: &str, id: &str) -> io::Result<Holds> {
        self.holds_at(device, id, now_ms())
    }

    fn holds_at(&self, device: &str, id: &str, now: u64) -> io::Result<Holds> {
        let dir = self.dir(device, id)?;
        read_settled(&dir)?;
        let (mut holds, unlogged) = read_all(&dir)?;
        let (over, active): (Vec<Hold>, Vec<Hold>) = holds.active.into_iter().partition(|h| h.is_over(now));
        holds.active = active;
        holds.ended.extend(unlogged.iter().chain(&over).map(|h| ended(h, now)));
        Ok(holds)
    }

    /// Removes `video/` and `audio/` where the WebM took their place, unless the recording is held. For
    /// whoever committed a WebM: the manifest names it by now.
    pub fn clear_superseded(&self, device: &str, id: &str) -> io::Result<Cleared> {
        clear(&self.dir(device, id)?, now_ms(), &|_| {})
    }

    /// [`Self::clear_superseded`] for every recording that needs it: after a hold that ran out, or a crash
    /// between a transcode's commit and its removals.
    pub fn sweep(&self) -> io::Result<()> {
        self.sweep_at(now_ms())
    }

    fn sweep_at(&self, now: u64) -> io::Result<()> {
        for (_, _, dir) in self.entries(None)? {
            if has_leftovers(&dir, now) {
                // One that can't be cleared holds up no other.
                let _ = clear(&dir, now, &|_| {});
            }
        }
        Ok(())
    }

    /// Whether [`Self::sweep`] has something to do.
    pub fn needs_sweep(&self) -> io::Result<bool> {
        let now = now_ms();
        Ok(self.entries(None)?.iter().any(|(_, _, dir)| has_leftovers(dir, now)))
    }
}

#[cfg(test)]
mod tests;
