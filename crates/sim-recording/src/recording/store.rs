//! The recordings directory: [`RecordingStore`] over `recordings/<device>/<id>/`.
//!
//! Every write of a `manifest.json` goes through [`RecordingStore::update`] (or `create` and
//! `recover`, which hold the same lock): take `manifest.lock`, read the manifest as it is now,
//! apply the caller's closure to that copy, write it atomically, release. Nobody holds a copy
//! across a slow step, so a writer can't revert a change made since it started. The OS drops the
//! lock when its holder dies, so a crash never leaves a recording locked.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde_json::Value;

use sim_core::cert::datetime_ms;
use sim_core::entropy;
use sim_core::perf::record::valid_path;
use sim_core::perf::{private_dir, private_file, replace_file, valid_device};

use super::files::{self, Sealed, superseded_dirs};
use super::hold::{self, Hold};
use super::manifest::{
    Attachment, Audio, ClientTrack, Clock, Device, DeviceStateTrack, EventsTrack, LogTrack, Manifest, NetworkTrack, Origin, OriginKind,
    PerfTrack, State, Video, VideoState, is_torn, valid_relative_path,
};

pub(super) const MANIFEST: &str = "manifest.json";
const LOCK: &str = "manifest.lock";
/// The device's recorder owner holds this for as long as it records (design: Ownership).
const OWNER_LOCK: &str = "owner.lock";

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

/// Whether `id` names a recording (and so a directory): `rec-` and letters, digits, `-` and `_`,
/// at most 64 bytes.
pub fn valid_id(id: &str) -> bool {
    id.len() <= 64
        && id
            .strip_prefix("rec-")
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
}

/// Whether `name` is an attachment's file name: one plain name in `attachments/` (letters, digits,
/// `.`, `_`, `-`, not starting with `.`, at most 128 bytes).
pub fn valid_attachment_name(name: &str) -> bool {
    valid_path(name)
}

/// A recording on disk.
#[derive(Clone, Debug)]
pub struct Recording {
    pub manifest: Manifest,
    pub dir: PathBuf,
}

impl Recording {
    /// Where the attachment `name` lives (`attachments/<name>`); an error for a name that could
    /// leave the directory.
    pub fn attachment_path(&self, name: &str) -> io::Result<PathBuf> {
        if !valid_attachment_name(name) {
            return Err(invalid(format!("{name:?} isn't an attachment file name")));
        }
        Ok(self.dir.join("attachments").join(name))
    }
}

/// One recording's size and the facts quota pruning needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Usage {
    pub device: String,
    pub id: String,
    /// Bytes under the recording's directory.
    pub bytes: u64,
    /// `None` when the manifest can't be read.
    pub state: Option<State>,
    pub keep: bool,
    pub video: Option<VideoState>,
    /// The recording keeps its segments for good (`transcode: "off"`).
    pub transcode_off: bool,
    /// No readable manifest and nothing in the directory but its lock: what a `delete` racing a
    /// `recover` leaves. Pruning collects it.
    pub empty: bool,
    /// Who holds it ([`super::hold`]): pruning passes it over.
    pub holds: Vec<Hold>,
    /// The bytes that only the holds keep: all of a recording that could be pruned, else what its WebM replaced.
    pub held_bytes: u64,
}

/// A recording the owner may delete to get under the quota.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub device: String,
    pub id: String,
    pub bytes: u64,
}

/// What [`RecordingStore::recover`] did to one device's recordings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recovery {
    /// Recordings found live and now `partial`.
    pub partial: Vec<String>,
    /// Recordings whose manifest was missing or torn and was rebuilt from the files present.
    pub rebuilt: Vec<String>,
    /// Recordings left alone, with why (a manifest from a newer simee, or one this simee can't understand).
    pub unreadable: Vec<(String, String)>,
    /// A recorder owner holds the device's `owner.lock`: nothing was touched.
    pub owner_live: bool,
}

/// The recordings directory, `recordings/` beside the perf store's `records/` and `series/`.
#[derive(Clone, Debug)]
pub struct RecordingStore {
    root: PathBuf,
}

impl RecordingStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `recordings/<device>/`.
    pub fn device_dir(&self, device: &str) -> io::Result<PathBuf> {
        if !valid_device(device) {
            return Err(invalid(format!("{device:?} isn't a device id")));
        }
        Ok(self.root.join(device))
    }

    /// `recordings/<device>/<id>/`, for names that can't leave the store.
    pub fn dir(&self, device: &str, id: &str) -> io::Result<PathBuf> {
        if !valid_id(id) {
            return Err(invalid(format!("{id:?} isn't a recording id")));
        }
        Ok(self.device_dir(device)?.join(id))
    }

    /// Makes a recording: a fresh `rec-<UTC yyyymmddThhmmss>-<4 hex>` directory (0700) named from
    /// the clock's wall origin, its lock, and the first manifest in state `recording`.
    pub fn create(&self, device: Device, origin: Origin, clock: Clock) -> io::Result<Recording> {
        self.create_with(device, origin, clock, |_| Ok(())).map(|(recording, ())| recording)
    }

    /// [`Self::create`], running `claim` on the new directory before its manifest exists, and
    /// returning what it made. A recorder takes its `live.lock` there: a reader that finds the
    /// manifest finds the lock held, never a take that looks dead. When `claim` fails the directory
    /// is removed.
    pub fn create_with<T>(
        &self,
        device: Device,
        origin: Origin,
        clock: Clock,
        claim: impl FnOnce(&Path) -> io::Result<T>,
    ) -> io::Result<(Recording, T)> {
        let device_dir = self.device_dir(&device.id)?;
        private_dir(&device_dir)?;
        let stamp: String = datetime_ms(i64::try_from(clock.origin_unix_ns / 1_000_000).unwrap_or(i64::MAX))
            .chars()
            .filter_map(|c| match c {
                '-' | ':' => None,
                ' ' => Some('T'),
                c => Some(c),
            })
            .collect();
        for _ in 0..8 {
            let id = format!("rec-{stamp}-{}", entropy::hex(2)?);
            let dir = device_dir.join(&id);
            match fs::create_dir(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
            let made = (|| {
                private_dir(&dir)?;
                let claimed = claim(&dir)?;
                let manifest = Manifest::new(id, device, origin, clock);
                let _lock = open_lock(&dir, true)?;
                write_manifest(&dir, &manifest)?;
                Ok((Recording { manifest, dir: dir.clone() }, claimed))
            })();
            if made.is_err() {
                let _ = fs::remove_dir_all(&dir);
            }
            return made;
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free recording id after 8 tries"))
    }

    /// The device whose directory holds recording `id`, if any.
    pub fn locate(&self, id: &str) -> io::Result<Option<String>> {
        Ok(self.entries(None)?.into_iter().find(|(_, i, _)| i == id).map(|(d, _, _)| d))
    }

    /// Reads one recording's manifest. A manifest from a newer simee is `Unsupported`, naming it.
    /// The caller must not hold `manifest.lock` ([`Self::open_held`]).
    pub fn open(&self, device: &str, id: &str) -> io::Result<Recording> {
        let dir = self.dir(device, id)?;
        let manifest = read_settled(&dir)?;
        Ok(Recording { manifest, dir })
    }

    /// [`Self::open`] for a caller that holds the recording's `manifest.lock`.
    pub fn open_held(&self, device: &str, id: &str) -> io::Result<Recording> {
        let dir = self.dir(device, id)?;
        let manifest = read_manifest(&dir)?;
        Ok(Recording { manifest, dir })
    }

    /// Every readable recording (of `device`, or all), newest first. A directory with no readable
    /// manifest is skipped here; [`Self::recover`] rebuilds it.
    pub fn list(&self, device: Option<&str>) -> io::Result<Vec<Manifest>> {
        let mut out: Vec<Manifest> = self.entries(device)?.into_iter().filter_map(|(_, _, dir)| read_settled(&dir).ok()).collect();
        out.sort_by(|a, b| b.id.cmp(&a.id));
        Ok(out)
    }

    /// One page of a [`Self::list`]: up to `limit` recordings older than the cursor (the last id of
    /// the previous page; ids sort by creation time), and the cursor for the next page when more
    /// remain.
    pub fn page<'a>(list: &'a [Manifest], after: Option<&str>, limit: usize) -> (&'a [Manifest], Option<String>) {
        let start = after.map_or(0, |c| list.partition_point(|m| m.id.as_str() >= c));
        let rest = &list[start..];
        let page = &rest[..rest.len().min(limit)];
        let next = (page.len() < rest.len()).then(|| page.last().map(|m| m.id.clone())).flatten();
        (page, next)
    }

    /// Changes one recording's manifest: holds `manifest.lock`, re-reads the manifest, applies
    /// `change` to that copy, writes it atomically and releases. The only way to rewrite a
    /// manifest that exists; a recording that was deleted is `NotFound`. A panic in `change`
    /// writes nothing and releases the lock.
    pub fn update<R>(&self, device: &str, id: &str, change: impl FnOnce(&mut Manifest) -> R) -> io::Result<R> {
        self.update_sealing(device, id, |m| (change(m), Some(Vec::new())))
    }

    /// [`Self::update`] by a change that also puts files in place: their seals go in the journal
    /// ([`super::files`]) under the same lock, right after the manifest that names them. A crash in
    /// between leaves them to the next [`Self::settle`], as does `None`: a file that couldn't be read to seal it.
    pub fn update_sealing<R>(
        &self,
        device: &str,
        id: &str,
        change: impl FnOnce(&mut Manifest) -> (R, Option<Vec<Sealed>>),
    ) -> io::Result<R> {
        let dir = self.dir(device, id)?;
        let _lock = open_lock(&dir, false)?;
        let mut manifest = read_manifest(&dir)?;
        let was_live = manifest.state.is_live();
        let (out, sealed) = change(&mut manifest);
        manifest.schema_version = super::manifest::SCHEMA_VERSION;
        write_manifest(&dir, &manifest)?;
        files::after_update(&dir, &manifest, sealed);
        if was_live && !manifest.state.is_live() {
            hold::recording_ended(&dir);
        }
        Ok(out)
    }

    /// Deletes a recording and everything in it. It waits for a writer holding the manifest lock,
    /// and a later `update` of it is `NotFound`. Whether an owner still writes it is the caller's
    /// to check ([`State::is_live`]). One that a client holds is `ResourceBusy`, naming the holds.
    pub fn delete(&self, device: &str, id: &str) -> io::Result<()> {
        let mut unheld = Ok(());
        self.delete_if(device, id, |m, dir| {
            unheld = hold::check_unheld(dir, m.is_some_and(|m| m.state.is_live()), hold::now_ms());
            unheld.is_ok()
        })?;
        unheld
    }

    /// [`Self::delete`] whether or not somebody holds it.
    pub fn delete_held(&self, device: &str, id: &str) -> io::Result<()> {
        self.delete_if(device, id, |m, dir| {
            // Only for the log: who holds it doesn't matter.
            let _ = hold::check_unheld(dir, m.is_some_and(|m| m.state.is_live()), hold::now_ms());
            true
        })
        .map(|_| ())
    }

    /// [`Self::delete`] when `allow` says so, decided under `manifest.lock` from the manifest as
    /// it is now (`None` when it can't be read) and the files present; `Ok(false)` leaves the
    /// recording alone. A recording pinned or restarted after a caller's own check is kept.
    pub(super) fn delete_if(&self, device: &str, id: &str, allow: impl FnOnce(Option<&Manifest>, &Path) -> bool) -> io::Result<bool> {
        let dir = self.dir(device, id)?;
        let lock = open_lock(&dir, false)?;
        if !allow(read_manifest(&dir).ok().as_ref(), &dir) {
            return Ok(false);
        }
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.file_name() == LOCK {
                continue;
            }
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(&path)?;
            } else {
                fs::remove_file(&path)?;
            }
        }
        // Windows can't remove a file that is open.
        drop(lock);
        fs::remove_dir_all(&dir)?;
        Ok(true)
    }

    /// Deletes [`Self::prune_candidates`] for `quota`, re-checking each under its manifest lock
    /// so one pinned, held, restarted or deleted since the scan is skipped. Returns what was deleted.
    /// What only an ended hold or a crash left goes first ([`Self::sweep`]): it may be enough.
    pub fn prune(&self, quota: u64) -> io::Result<Vec<Candidate>> {
        self.sweep()?;
        self.prune_these(self.prune_candidates(quota)?)
    }

    /// The delete step of [`Self::prune`] for a scan's `candidates`, each re-checked under its
    /// lock.
    pub fn prune_these(&self, candidates: Vec<Candidate>) -> io::Result<Vec<Candidate>> {
        let mut done = Vec::new();
        for c in candidates {
            match self.delete_if(&c.device, &c.id, |m, dir| match m {
                // Not when the holds can't be read either.
                Some(m) => prunable(m) && hold::check_unheld(dir, false, hold::now_ms()).is_ok(),
                None => is_empty_husk(dir),
            }) {
                Ok(true) => done.push(c),
                Ok(false) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(done)
    }

    /// What each recording takes (of `device`, or all).
    pub fn usage(&self, device: Option<&str>) -> io::Result<Vec<Usage>> {
        Ok(self
            .entries(device)?
            .into_iter()
            .map(|(device, id, dir)| {
                let manifest = read_settled(&dir).ok();
                let bytes = dir_bytes(&dir);
                let holds = hold::active(&dir, hold::now_ms());
                let held_bytes = match &manifest {
                    Some(m) if holds.is_empty() || m.state.is_live() => 0,
                    Some(m) if prunable(m) => bytes,
                    Some(m) => superseded_dirs(&dir, m).iter().map(|name| dir_bytes(&dir.join(name))).sum(),
                    None => 0,
                };
                Usage {
                    device,
                    id,
                    bytes,
                    state: manifest.as_ref().map(|m| m.state),
                    keep: manifest.as_ref().is_none_or(|m| m.keep),
                    video: manifest.as_ref().and_then(|m| m.video.as_ref().map(|v| v.state)),
                    transcode_off: manifest.as_ref().is_some_and(|m| m.transcode_off),
                    empty: manifest.is_none() && is_empty_husk(&dir),
                    holds,
                    held_bytes,
                }
            })
            .collect())
    }

    /// The recordings to delete, oldest first, to bring the host's recordings under `quota` bytes:
    /// only unkept ones, never one that is held, `recording` or `finalizing` or whose video is
    /// `transcoding`, and none when already under. Stops once enough would be freed, so the
    /// result can still leave the store over quota when only kept recordings remain. An empty
    /// husk ([`Usage::empty`]) is always a candidate: it frees nothing and is never wanted.
    /// This is a scan: [`Self::prune`] re-checks each under its lock.
    pub fn prune_candidates(&self, quota: u64) -> io::Result<Vec<Candidate>> {
        let usage = self.usage(None)?;
        let mut out: Vec<Candidate> =
            usage.iter().filter(|u| u.empty).map(|u| Candidate { device: u.device.clone(), id: u.id.clone(), bytes: u.bytes }).collect();
        let mut over = usage.iter().map(|u| u.bytes).sum::<u64>().saturating_sub(quota);
        let mut eligible: Vec<&Usage> = usage
            .iter()
            .filter(|u| !u.keep && u.holds.is_empty() && u.state.is_some_and(|s| !s.is_live()) && u.video != Some(VideoState::Transcoding))
            .collect();
        eligible.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.device.cmp(&b.device)));
        for u in eligible {
            if over == 0 {
                break;
            }
            over = over.saturating_sub(u.bytes);
            out.push(Candidate { device: u.device.clone(), id: u.id.clone(), bytes: u.bytes });
        }
        Ok(out)
    }

    /// Repairs `device`'s recordings after a crash: one whose manifest says `recording` or
    /// `finalizing` becomes `partial`, one whose manifest is missing or torn is rebuilt from the
    /// files present (counts by scan, with `manifest_rebuilt` in `warnings`), and one whose
    /// manifest is whole but not understood is left as it is ([`Recovery::unreadable`]): another
    /// simee wrote it, and a rebuilt one would lose what it says. It first takes the
    /// device's `owner.lock`, so it leaves a live recorder's recordings alone
    /// ([`Recovery::owner_live`]).
    pub fn recover(&self, device: &str) -> io::Result<Recovery> {
        let device_dir = self.device_dir(device)?;
        let mut report = Recovery::default();
        if !device_dir.is_dir() {
            return Ok(report);
        }
        let Some(_owner) = OwnerLock::try_take(&device_dir)? else {
            report.owner_live = true;
            return Ok(report);
        };
        for (_, id, dir) in self.entries(Some(device))? {
            let _lock = open_lock(&dir, true)?;
            let _ = fs::remove_file(dir.join(format!(".{MANIFEST}.tmp")));
            match read_manifest(&dir) {
                Ok(mut m) if m.state.is_live() => {
                    m.state = State::Partial;
                    write_manifest(&dir, &m)?;
                    hold::recording_ended(&dir);
                    report.partial.push(id);
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Unsupported => report.unreadable.push((id, e.to_string())),
                Err(e) if e.kind() == io::ErrorKind::InvalidData && !is_torn(&fs::read(dir.join(MANIFEST))?) => {
                    report.unreadable.push((id, e.to_string()));
                }
                // Only a manifest that is missing or torn is rebuilt; any other read error
                // (EMFILE, EIO) says nothing about the manifest and must not replace it.
                Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidData) => {
                    write_manifest(&dir, &rebuild(&dir, device, &id))?;
                    report.rebuilt.push(id);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(report)
    }

    /// `(device, id, dir)` of every recording directory, oldest first within a device.
    pub(super) fn entries(&self, device: Option<&str>) -> io::Result<Vec<(String, String, PathBuf)>> {
        let devices: Vec<String> = match device {
            Some(d) => {
                self.device_dir(d)?;
                vec![d.to_string()]
            }
            None => match fs::read_dir(&self.root) {
                Ok(rd) => rd
                    .filter_map(|e| e.ok())
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|n| valid_device(n))
                    .collect(),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(e) => return Err(e),
            },
        };
        let mut out = Vec::new();
        for d in devices {
            let rd = match fs::read_dir(self.root.join(&d)) {
                Ok(rd) => rd,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let mut ids: Vec<(String, PathBuf)> = rd
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
                .filter(|(n, _)| valid_id(n))
                .collect();
            ids.sort();
            out.extend(ids.into_iter().map(|(id, dir)| (d.clone(), id, dir)));
        }
        Ok(out)
    }
}

/// Opens `manifest.lock` and takes it exclusively, waiting for its holder. `create` is for the
/// code that makes the directory or repairs it; a writer of an existing recording never creates
/// it, so a deleted recording stays deleted.
/// A device's `owner.lock`, held while `recover` rewrites its recordings; released on drop.
struct OwnerLock(File);

impl OwnerLock {
    /// Takes the lock, or `None` while a live owner (or another recover) holds it.
    fn try_take(device_dir: &Path) -> io::Result<Option<Self>> {
        let file = private_file().write(true).create(true).truncate(false).open(device_dir.join(OWNER_LOCK))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self(file))),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e),
        }
    }
}

impl Drop for OwnerLock {
    fn drop(&mut self) {
        // The lock belongs to the open file, not to this descriptor: a child that another thread
        // forked holds a copy until it execs, so closing ours alone would leave the lock taken for
        // that long and a recover right after would see a live owner (#2681, as #1596). Unlocking
        // releases it for every copy.
        let _ = self.0.unlock();
    }
}

pub(super) fn open_lock(dir: &Path, create: bool) -> io::Result<File> {
    let f = private_file().read(true).write(true).create(create).truncate(false).open(dir.join(LOCK))?;
    f.lock()?;
    Ok(f)
}

/// Whether pruning may delete a recording with this manifest: the scan's rule, applied again.
fn prunable(m: &Manifest) -> bool {
    !m.keep && !m.state.is_live() && m.video.as_ref().map(|v| v.state) != Some(VideoState::Transcoding)
}

/// A directory with nothing in it but its lock (and a manifest temp file).
fn is_empty_husk(dir: &Path) -> bool {
    let Ok(rd) = fs::read_dir(dir) else { return false };
    let tmp = format!(".{MANIFEST}.tmp");
    rd.filter_map(|e| e.ok()).all(|e| e.file_name() == LOCK || e.file_name() == tmp.as_str()) && !dir.join(MANIFEST).exists()
}

pub(super) fn read_manifest(dir: &Path) -> io::Result<Manifest> {
    Manifest::parse(&fs::read(dir.join(MANIFEST))?)
}

/// [`read_manifest`] for a caller that doesn't hold `manifest.lock`: a manifest that isn't there is
/// looked for once more under the lock, where no writer is halfway. Windows has been seen to say "not
/// found" of a recording that was being written.
pub(super) fn read_settled(dir: &Path) -> io::Result<Manifest> {
    match read_manifest(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let _lock = open_lock(dir, false)?;
            read_manifest(dir)
        }
        read => read,
    }
}

/// Writes `manifest.json` atomically. Private to this module: callers hold `manifest.lock`.
fn write_manifest(dir: &Path, manifest: &Manifest) -> io::Result<()> {
    // Nothing is written that no reader would open again.
    manifest.check_paths()?;
    replace_file(&dir.join(MANIFEST), &manifest.to_bytes()?)
}

fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    entries
        .filter_map(|e| e.ok())
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_bytes(&e.path()),
            _ => e.metadata().map(|m| m.len()).unwrap_or(0),
        })
        .sum()
}

/// The JSON objects of a JSON-lines file; a torn or blank line is skipped, as a reader would.
fn json_lines(path: &Path) -> Vec<Value> {
    let Ok(f) = File::open(path) else { return Vec::new() };
    BufReader::new(f)
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| serde_json::from_str::<Value>(&l).ok())
        .filter(Value::is_object)
        .collect()
}

/// A manifest for a directory that lost its own: what the files say, `partial`, kept (never
/// pruned) and marked so a reader knows the device and clock are unknown.
fn rebuild(dir: &Path, device: &str, id: &str) -> Manifest {
    let mut clock = Clock::start("unknown", 0, 0);
    clock.snapshots.clear();
    let device = Device { id: device.into(), name: device.into(), ..Device::default() };
    let origin = Origin { kind: OriginKind::Manual, reason: Some("recovered".into()), ..Origin::default() };
    let mut m = Manifest::new(id.into(), device, origin, clock);
    m.state = State::Partial;
    m.keep = true;
    m.warnings = vec!["manifest_rebuilt".into(), "clock_unknown".into()];
    let mut t1 = 0u64;
    let end_of = |e: &Value| e["t"].as_u64().unwrap_or(0).saturating_add(e["d"].as_u64().unwrap_or(0));

    let events = json_lines(&dir.join("events.jsonl"));
    if dir.join("events.jsonl").is_file() {
        m.tracks.events = Some(EventsTrack { file: "events.jsonl".into(), count: events.len() as u64, ..EventsTrack::default() });
    }
    m.markers = events.iter().filter(|e| e["track"] == "marker" && e["type"] == "marker").count() as u64;
    t1 = events.iter().map(end_of).fold(t1, u64::max);

    if let Ok(rd) = fs::read_dir(dir.join("logs")) {
        let mut files: Vec<PathBuf> =
            rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl")).collect();
        files.sort();
        for p in files {
            let Some(source) = p.file_stem().and_then(|s| s.to_str()).map(str::to_string) else { continue };
            let rows = json_lines(&p);
            t1 = rows.iter().filter_map(|r| r["t"].as_u64()).fold(t1, u64::max);
            m.tracks.logs.push(LogTrack { file: format!("logs/{source}.jsonl"), source, count: rows.len() as u64, ..LogTrack::default() });
        }
    }
    if dir.join("network/flows.jsonl").is_file() {
        let rows = json_lines(&dir.join("network/flows.jsonl"));
        t1 = rows.iter().map(|r| r["end"].as_u64().unwrap_or(0)).fold(t1, u64::max);
        m.tracks.network = Some(NetworkTrack {
            file: "network/flows.jsonl".into(),
            count: rows.len() as u64,
            bodies: dir.join("network/bodies").is_dir(),
            ..NetworkTrack::default()
        });
    }
    if dir.join("perf/samples.jsonl").is_file() {
        let mut metrics: Vec<String> =
            json_lines(&dir.join("perf/samples.jsonl")).iter().filter_map(|r| r["m"].as_str().map(str::to_string)).collect();
        metrics.sort();
        metrics.dedup();
        m.tracks.perf = Some(PerfTrack { file: "perf/samples.jsonl".into(), metrics, ..PerfTrack::default() });
    }
    // Rows of these two end the recording by their `t` alone: a client's `d` is whatever it said.
    let last_t = |rows: &[Value]| rows.iter().filter_map(|r| r["t"].as_u64()).max().unwrap_or(0);
    // Only a file or folder of the recording itself: a link could lead anywhere.
    let own = |name: &str| fs::symlink_metadata(dir.join(name)).ok().map(|m| m.file_type());
    if own("device_state.jsonl").is_some_and(|t| t.is_file()) {
        let rows = json_lines(&dir.join("device_state.jsonl"));
        t1 = t1.max(last_t(&rows));
        m.tracks.device_state =
            Some(DeviceStateTrack { file: "device_state.jsonl".into(), count: rows.len() as u64, ..DeviceStateTrack::default() });
    }
    if own("client").is_some_and(|t| t.is_dir())
        && let Ok(rd) = fs::read_dir(dir.join("client"))
    {
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .filter_map(|e| e.file_name().into_string().ok()?.strip_suffix(".jsonl").map(str::to_owned))
            // Hidden files are simee's own work files.
            .filter(|n| !n.is_empty() && !n.starts_with('.') && valid_relative_path(n))
            .collect();
        names.sort();
        for name in names {
            let file = format!("client/{name}.jsonl");
            let rows = json_lines(&dir.join(&file));
            t1 = t1.max(last_t(&rows));
            m.tracks.client.push(ClientTrack { name, file, count: rows.len() as u64, ..ClientTrack::default() });
        }
    }
    if dir.join("video").is_dir() {
        t1 = json_lines(&dir.join("video/index.jsonl")).iter().filter_map(|r| r["end_ns"].as_u64()).fold(t1, u64::max);
        m.video =
            Some(Video { state: VideoState::Segments, codec: "h264".into(), bytes: dir_bytes(&dir.join("video")), ..Video::default() });
        // Who copied them was told that they won't change or go (#6298).
        m.transcode_off = files::segments_were_sealed(dir);
    } else if let Ok(meta) = fs::metadata(dir.join("video.webm")) {
        m.video = Some(Video {
            state: VideoState::Webm,
            codec: "vp9".into(),
            file: Some("video.webm".into()),
            bytes: meta.len(),
            ..Video::default()
        });
    }
    if dir.join("audio").is_dir() {
        m.audio = Some(Audio { state: VideoState::Segments, codec: "pcm".into(), ..Audio::default() });
    }
    if let Ok(rd) = fs::read_dir(dir.join("attachments")) {
        let mut names: Vec<String> =
            rd.filter_map(|e| e.ok()).filter_map(|e| e.file_name().into_string().ok()).filter(|n| valid_attachment_name(n)).collect();
        names.sort();
        m.attachments = names
            .into_iter()
            .map(|name| Attachment {
                path: format!("attachments/{name}"),
                kind: "unknown".into(),
                t0_ns: 0,
                t1_ns: 0,
                name,
                record_id: None,
                extra: Default::default(),
            })
            .collect();
    }
    m.span.t1_ns = t1;
    m
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, mpsc};
    use std::thread;

    use super::*;
    use sim_core::platform::Platform;

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(name: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!("simee-rec-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            let _ = fs::remove_dir_all(&dir);
            Tmp(dir)
        }

        fn store(&self) -> RecordingStore {
            RecordingStore::new(&self.0)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn device(id: &str) -> Device {
        Device { id: id.into(), name: id.into(), platform: Some(Platform::Android), ..Device::default() }
    }

    fn clock(unix_s: u64) -> Clock {
        Clock::start("CLOCK_MONOTONIC", 1_000, unix_s * 1_000_000_000)
    }

    fn make(store: &RecordingStore, dev: &str, unix_s: u64, kind: OriginKind) -> Recording {
        store.create(device(dev), Origin { kind, reason: None, ..Origin::default() }, clock(unix_s)).unwrap()
    }

    #[test]
    fn create_list_open_delete() {
        let tmp = Tmp::new("crud");
        let store = tmp.store();
        assert!(store.list(None).unwrap().is_empty());
        let a = make(&store, "dev-a", 1_795_000_000, OriginKind::Manual);
        let b = make(&store, "dev-a", 1_795_000_100, OriginKind::RingSave);
        let c = make(&store, "dev-b", 1_795_000_050, OriginKind::Manual);
        assert!(a.manifest.id.starts_with("rec-20261118T"), "{}", a.manifest.id);
        let (stamp, tail) = a.manifest.id["rec-".len()..].split_once('-').unwrap();
        assert_eq!(stamp.len(), 15);
        assert_eq!(&stamp[8..9], "T");
        assert!(tail.len() == 4 && tail.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(a.manifest.state, State::Recording);

        let ids: Vec<String> = store.list(None).unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, [b.manifest.id.clone(), c.manifest.id.clone(), a.manifest.id.clone()]);
        assert_eq!(store.list(Some("dev-a")).unwrap().len(), 2);
        assert_eq!(store.list(Some("dev-none")).unwrap().len(), 0);
        assert_eq!(store.locate(&c.manifest.id).unwrap().as_deref(), Some("dev-b"));
        assert_eq!(store.locate("rec-nope").unwrap(), None);

        let opened = store.open("dev-a", &a.manifest.id).unwrap();
        assert_eq!(opened.manifest, a.manifest);
        assert!(!b.manifest.keep && a.manifest.keep);

        store.delete("dev-a", &a.manifest.id).unwrap();
        assert!(!a.dir.exists());
        assert_eq!(store.open("dev-a", &a.manifest.id).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(store.delete("dev-a", &a.manifest.id).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(store.update("dev-a", &a.manifest.id, |_| ()).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(store.list(None).unwrap().len(), 2);
    }

    #[test]
    fn the_holder_of_the_lock_is_told_at_once_that_a_manifest_is_missing() {
        let tmp = Tmp::new("held");
        let store = tmp.store();
        let made = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let _lock = open_lock(&made.dir, false).unwrap();
        fs::remove_file(made.dir.join(MANIFEST)).unwrap();
        assert_eq!(store.open_held("d", &made.manifest.id).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_manifest_missing_while_its_writer_holds_the_lock_is_waited_for() {
        let tmp = Tmp::new("settled");
        let store = tmp.store();
        let made = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let (file, away) = (made.dir.join(MANIFEST), made.dir.join("away"));
        let lock = open_lock(&made.dir, false).unwrap();
        fs::rename(&file, &away).unwrap();
        thread::scope(|s| {
            let open = s.spawn(|| store.open("d", &made.manifest.id));
            let list = s.spawn(|| store.list(Some("d")));
            thread::sleep(std::time::Duration::from_millis(100));
            fs::rename(&away, &file).unwrap();
            drop(lock);
            assert_eq!(open.join().unwrap().unwrap().manifest, made.manifest);
            assert_eq!(list.join().unwrap().unwrap().len(), 1);
        });
    }

    #[test]
    fn a_manifest_being_rewritten_can_be_read_all_the_time() {
        let tmp = Tmp::new("reread");
        let store = tmp.store();
        let id = make(&store, "d", 1_795_000_000, OriginKind::Manual).manifest.id;
        let done = std::sync::atomic::AtomicBool::new(false);
        thread::scope(|s| {
            let readers: Vec<_> = (0..3)
                .map(|_| {
                    s.spawn(|| {
                        let mut failed = Vec::new();
                        while !done.load(Ordering::Relaxed) {
                            failed.extend(store.open("d", &id).err());
                        }
                        failed
                    })
                })
                .collect();
            let written: Vec<_> = (0..100).filter_map(|_| store.update("d", &id, |m| m.keep = !m.keep).err()).collect();
            done.store(true, Ordering::Relaxed);
            let read: Vec<_> = readers.into_iter().flat_map(|r| r.join().unwrap()).collect();
            assert!(
                written.is_empty() && read.is_empty(),
                "{} writes failed: {:?}; {} reads failed: {:?}",
                written.len(),
                written.first(),
                read.len(),
                read.first()
            );
        });
    }

    #[test]
    fn a_claim_runs_before_the_manifest_exists_and_a_failed_one_leaves_nothing() {
        let t = Tmp::new("claim");
        let store = t.store();
        let (r, seen) = store
            .create_with(device("pixel"), Origin { kind: OriginKind::Manual, reason: None, ..Origin::default() }, clock(1), |dir| {
                Ok((dir.is_dir(), dir.join("manifest.json").exists()))
            })
            .unwrap();
        assert_eq!(seen, (true, false), "the directory is there and the manifest is not");
        assert!(r.dir.join("manifest.json").exists());
        let err = store
            .create_with(
                device("pixel"),
                Origin { kind: OriginKind::Manual, reason: None, ..Origin::default() },
                clock(2),
                |_| -> io::Result<()> { Err(io::Error::other("no lock")) },
            )
            .unwrap_err();
        assert_eq!(err.to_string(), "no lock");
        assert_eq!(store.list(Some("pixel")).unwrap().len(), 1, "only the first");
        assert_eq!(store.entries(Some("pixel")).unwrap().len(), 1, "and no directory of the failed one");
    }

    #[test]
    fn pages_follow_a_cursor() {
        let tmp = Tmp::new("page");
        let store = tmp.store();
        for i in 0..5 {
            make(&store, "d", 1_795_000_000 + i, OriginKind::Manual);
        }
        let all = store.list(None).unwrap();
        let (p1, c1) = RecordingStore::page(&all, None, 2);
        let (p2, c2) = RecordingStore::page(&all, c1.as_deref(), 2);
        let (p3, c3) = RecordingStore::page(&all, c2.as_deref(), 2);
        assert_eq!((p1.len(), p2.len(), p3.len()), (2, 2, 1));
        assert!(c1.is_some() && c2.is_some() && c3.is_none());
        let seen: Vec<&str> = p1.iter().chain(p2).chain(p3).map(|m| m.id.as_str()).collect();
        assert_eq!(seen, all.iter().map(|m| m.id.as_str()).collect::<Vec<_>>());
    }

    #[cfg(unix)]
    #[test]
    fn directories_are_0700_and_files_0600() {
        use sim_core::hostfs::PermissionsExt;
        let tmp = Tmp::new("modes");
        let store = tmp.store();
        let r = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&tmp.0.join("d")), 0o700);
        assert_eq!(mode(&r.dir), 0o700);
        assert_eq!(mode(&r.dir.join(MANIFEST)), 0o600);
        assert_eq!(mode(&r.dir.join(LOCK)), 0o600);
        store.update("d", &r.manifest.id, |m| m.markers += 1).unwrap();
        assert_eq!(mode(&r.dir.join(MANIFEST)), 0o600);
    }

    #[test]
    fn names_that_leave_the_directory_are_refused() {
        let tmp = Tmp::new("names");
        let store = tmp.store();
        let r = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let long = format!("rec-{}", "a".repeat(80));
        for id in ["../x", "/etc", "rec-../x", "rec-a/b", "rec-a\0b", "rec-", "", "x", "rec-a\\b", long.as_str()] {
            assert!(!valid_id(id), "{id:?}");
            assert!(store.open("d", id).is_err(), "{id:?}");
            assert!(store.update("d", id, |_| ()).is_err());
            assert!(store.delete("d", id).is_err());
        }
        for dev in ["../x", "/etc", "", ".hidden", "a/b", "a\0b", &"d".repeat(129)] {
            assert!(store.dir(dev, "rec-x").is_err(), "{dev:?}");
            assert!(store.create(device(dev), Origin::default(), clock(1_795_000_000)).is_err(), "{dev:?}");
            assert!(store.list(Some(dev)).is_err());
        }
        for name in ["../x", "/etc/passwd", ".hidden", "a/b", "a\0b", "", &"a".repeat(129)] {
            assert!(r.attachment_path(name).is_err(), "{name:?}");
        }
        assert_eq!(r.attachment_path("trace.perfetto").unwrap(), r.dir.join("attachments").join("trace.perfetto"));
        assert!(valid_id("rec-20261130T121500-a3f9"));
        // Nothing was created outside the store.
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 1);
    }

    #[test]
    fn unknown_fields_survive_an_update() {
        let tmp = Tmp::new("unknown");
        let store = tmp.store();
        let r = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let path = r.dir.join(MANIFEST);
        let mut v: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        v["future"] = serde_json::json!({"k": 1});
        v["video"] = serde_json::json!({"state": "segments", "codec": "h264", "hdr": true});
        fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
        store.update("d", &r.manifest.id, |m| m.markers = 7).unwrap();
        let out: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(out["future"]["k"], 1);
        assert_eq!(out["video"]["hdr"], true);
        assert_eq!(out["markers"], 7);
    }

    #[test]
    fn a_newer_manifest_is_refused_and_not_rewritten() {
        let tmp = Tmp::new("newer");
        let store = tmp.store();
        let r = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let path = r.dir.join(MANIFEST);
        let mut v: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        v["schema_version"] = 2.into();
        v["simee_version"] = "9.9.9".into();
        let bytes = serde_json::to_vec(&v).unwrap();
        fs::write(&path, &bytes).unwrap();
        let e = store.open("d", &r.manifest.id).unwrap_err();
        assert!(e.to_string().contains("9.9.9"), "{e}");
        assert!(store.update("d", &r.manifest.id, |m| m.markers = 1).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        // Listing skips it, and recover leaves it alone and says why.
        assert!(store.list(None).unwrap().is_empty());
        let rec = store.recover("d").unwrap();
        assert_eq!(rec.unreadable.len(), 1);
        assert!(rec.rebuilt.is_empty());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn a_rewrite_leaves_no_part_file() {
        let tmp = Tmp::new("part");
        let store = tmp.store();
        let r = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        store.update("d", &r.manifest.id, |m| m.markers = 1).unwrap();
        let mut names: Vec<String> = fs::read_dir(&r.dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, [MANIFEST, LOCK]);
    }

    #[test]
    fn concurrent_updates_lose_nothing() {
        let tmp = Tmp::new("counter");
        let store = tmp.store();
        let r = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let id = r.manifest.id.clone();
        // Every update is an fsynced rewrite, so a few contended ones (all threads released at
        // once) prove what many uncontended ones would.
        let go = Arc::new(std::sync::Barrier::new(3));
        let threads: Vec<_> = (0..3)
            .map(|_| {
                let (store, id, go) = (store.clone(), id.clone(), go.clone());
                thread::spawn(move || {
                    go.wait();
                    for _ in 0..15 {
                        store.update("d", &id, |m| m.markers += 1).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(store.open("d", &id).unwrap().manifest.markers, 45);
    }

    /// The design's lost update: a writer that began before the transcode commit must not bring
    /// `segments` back after `video/` is gone.
    #[test]
    fn a_writer_cannot_bring_segments_back_after_video_is_deleted() {
        let tmp = Tmp::new("lost");
        let store = tmp.store();
        let r = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let id = r.manifest.id.clone();
        fs::create_dir_all(r.dir.join("video")).unwrap();
        fs::write(r.dir.join("video/seg-000000.m4s"), b"x").unwrap();
        store
            .update("d", &id, |m| m.video = Some(Video { state: VideoState::Segments, codec: "h264".into(), ..Video::default() }))
            .unwrap();

        // A holds the lock mid-update (a slow attach) while the transcode commit queues behind it.
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let a = {
            let (store, id) = (store.clone(), id.clone());
            thread::spawn(move || {
                store
                    .update("d", &id, |m| {
                        entered_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        m.attachments.push(Attachment {
                            name: "t.perfetto".into(),
                            path: "attachments/t.perfetto".into(),
                            kind: "perfetto".into(),
                            ..Attachment::default()
                        });
                    })
                    .unwrap();
            })
        };
        entered_rx.recv().unwrap();
        let commit = {
            let (store, id, dir) = (store.clone(), id.clone(), r.dir.clone());
            thread::spawn(move || {
                store
                    .update("d", &id, |m| {
                        let v = m.video.as_mut().unwrap();
                        v.state = VideoState::Webm;
                        v.file = Some("video.webm".into());
                    })
                    .unwrap();
                fs::remove_dir_all(dir.join("video")).unwrap();
            })
        };
        release_tx.send(()).unwrap();
        a.join().unwrap();
        commit.join().unwrap();

        // B started before the commit finished in wall time but takes its turn after it: its
        // closure sees the committed state and a change to another field keeps it.
        let seen = store.update("d", &id, |m| (m.video.as_ref().unwrap().state, m.attachments.len())).unwrap();
        assert_eq!(seen, (VideoState::Webm, 1));
        let m = store.open("d", &id).unwrap().manifest;
        assert_eq!(m.video.unwrap().state, VideoState::Webm);
        assert_eq!(m.attachments.len(), 1, "A's change survives the commit's");
        assert!(!r.dir.join("video").exists());
    }

    #[test]
    fn writers_racing_a_commit_never_revert_it() {
        let tmp = Tmp::new("race");
        let store = tmp.store();
        let r = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let id = r.manifest.id.clone();
        store
            .update("d", &id, |m| m.video = Some(Video { state: VideoState::Transcoding, codec: "h264".into(), ..Video::default() }))
            .unwrap();
        let go = Arc::new(std::sync::Barrier::new(4));
        let writers: Vec<_> = (0..3)
            .map(|_| {
                let (store, id, go) = (store.clone(), id.clone(), go.clone());
                thread::spawn(move || {
                    go.wait();
                    for _ in 0..12 {
                        store.update("d", &id, |m| m.markers += 1).unwrap();
                    }
                })
            })
            .collect();
        go.wait();
        store.update("d", &id, |m| m.video.as_mut().unwrap().state = VideoState::Webm).unwrap();
        for w in writers {
            w.join().unwrap();
        }
        let m = store.open("d", &id).unwrap().manifest;
        assert_eq!((m.video.unwrap().state, m.markers), (VideoState::Webm, 36));
    }

    #[test]
    fn a_panicking_writer_releases_the_lock_and_writes_nothing() {
        let tmp = Tmp::new("crash");
        let store = tmp.store();
        let r = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let id = r.manifest.id.clone();
        let s = store.clone();
        let i = id.clone();
        let died = thread::spawn(move || {
            let _ = s.update("d", &i, |m| {
                m.markers = 99;
                panic!("crash while holding manifest.lock");
            });
        })
        .join();
        assert!(died.is_err());
        // The next writer gets the lock at once and sees the old manifest.
        assert_eq!(store.update("d", &id, |m| m.markers).unwrap(), 0);
    }

    #[test]
    fn recover_marks_live_recordings_partial() {
        let tmp = Tmp::new("recover-live");
        let store = tmp.store();
        let live = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let done = make(&store, "d", 1_795_000_010, OriginKind::Manual);
        store.update("d", &done.manifest.id, |m| m.state = State::Complete).unwrap();
        let fin = make(&store, "d", 1_795_000_020, OriginKind::Manual);
        store.update("d", &fin.manifest.id, |m| m.state = State::Finalizing).unwrap();
        fs::write(live.dir.join(".manifest.json.tmp"), b"half").unwrap();
        let rec = store.recover("d").unwrap();
        assert_eq!(rec.partial.len(), 2);
        assert!(rec.rebuilt.is_empty() && !rec.owner_live);
        assert_eq!(store.open("d", &live.manifest.id).unwrap().manifest.state, State::Partial);
        assert_eq!(store.open("d", &fin.manifest.id).unwrap().manifest.state, State::Partial);
        assert_eq!(store.open("d", &done.manifest.id).unwrap().manifest.state, State::Complete);
        assert!(!live.dir.join(".manifest.json.tmp").exists());
        assert_eq!(store.recover("d").unwrap(), Recovery::default());
        assert_eq!(store.recover("nobody").unwrap(), Recovery::default());
    }

    /// #2681: dropping the owner lock frees it even while a copy of its descriptor lives on, as
    /// one does in a child another thread forked, until that child execs.
    #[test]
    fn dropping_the_owner_lock_frees_it_while_a_forked_copy_of_its_descriptor_lives() {
        let tmp = Tmp::new("owner-fork");
        fs::create_dir_all(&tmp.0).unwrap();
        let lock = OwnerLock::try_take(&tmp.0).unwrap().expect("free");
        let forked = lock.0.try_clone().unwrap();
        assert!(OwnerLock::try_take(&tmp.0).unwrap().is_none(), "held");
        drop(lock);
        assert!(OwnerLock::try_take(&tmp.0).unwrap().is_some(), "still taken through the forked copy");
        drop(forked);
    }

    #[test]
    fn recover_leaves_a_live_owners_recordings_alone() {
        let tmp = Tmp::new("recover-owner");
        let store = tmp.store();
        let live = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let owner = private_file().write(true).create(true).truncate(false).open(tmp.0.join("d").join(OWNER_LOCK)).unwrap();
        owner.lock().unwrap();
        let rec = store.recover("d").unwrap();
        assert!(rec.owner_live && rec.partial.is_empty());
        assert_eq!(store.open("d", &live.manifest.id).unwrap().manifest.state, State::Recording);
        owner.unlock().unwrap(); // not drop: a forked copy of the descriptor would keep the lock (#2681)
        assert_eq!(store.recover("d").unwrap().partial.len(), 1);
    }

    #[test]
    fn recover_rebuilds_a_torn_or_missing_manifest_from_the_files() {
        let tmp = Tmp::new("recover-rebuild");
        let store = tmp.store();
        let torn = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let gone = make(&store, "d", 1_795_000_010, OriginKind::Manual);
        for r in [&torn, &gone] {
            let d = &r.dir;
            fs::write(
                d.join("events.jsonl"),
                "{\"t\":5,\"d\":10,\"track\":\"input\",\"type\":\"swipe\"}\n{\"t\":20,\"track\":\"marker\",\"type\":\"marker\"}\n{\"t\":30,\"track\":\"in",
            )
            .unwrap();
            fs::create_dir_all(d.join("logs")).unwrap();
            fs::write(d.join("logs/logcat.jsonl"), "{\"t\":40,\"msg\":\"a\"}\n{\"t\":50,\"msg\":\"b\"}\n").unwrap();
            fs::create_dir_all(d.join("video")).unwrap();
            fs::write(d.join("video/seg-000000.m4s"), [0u8; 100]).unwrap();
            fs::write(d.join("video/index.jsonl"), "{\"seq\":0,\"t_ns\":0,\"end_ns\":2000,\"bytes\":100}\n").unwrap();
            fs::create_dir_all(d.join("attachments")).unwrap();
            fs::write(d.join("attachments/trace.perfetto"), b"x").unwrap();
        }
        fs::write(torn.dir.join(MANIFEST), b"{\"schema_version\":1,\"id\":\"rec-").unwrap();
        fs::remove_file(gone.dir.join(MANIFEST)).unwrap();
        let rec = store.recover("d").unwrap();
        assert_eq!(rec.rebuilt.len(), 2);
        for r in [&torn, &gone] {
            let m = store.open("d", &r.manifest.id).unwrap().manifest;
            assert_eq!(m.state, State::Partial);
            assert!(m.keep);
            assert_eq!(m.tracks.events.as_ref().unwrap().count, 2, "the torn last line isn't counted");
            assert_eq!(m.markers, 1);
            assert_eq!(m.tracks.logs[0].source, "logcat");
            assert_eq!(m.tracks.logs[0].count, 2);
            assert_eq!(m.span.t1_ns, 2000);
            assert_eq!(m.video.as_ref().unwrap().state, VideoState::Segments);
            assert!(m.video.unwrap().bytes >= 100);
            assert_eq!(m.attachments[0].path, "attachments/trace.perfetto");
            assert!(m.warnings.contains(&"manifest_rebuilt".to_string()));
            assert_eq!(m.device.id, "d");
            assert_eq!(m.device.platform, None);
        }
    }

    #[test]
    fn recover_finds_client_and_device_state_tracks() {
        let tmp = Tmp::new("recover-tracks");
        let store = tmp.store();
        let r = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        fs::write(r.dir.join("device_state.jsonl"), "{\"t\":0,\"angle\":0.0}\n{\"t\":70,\"angle\":90.0}\n{\"t\":80,\"an").unwrap();
        let client = r.dir.join("client");
        fs::create_dir_all(client.join("dir.jsonl")).unwrap();
        fs::write(client.join("steps.jsonl"), "{\"t\":90,\"d\":18446744073709551615,\"kind\":\"span\"}\n").unwrap();
        fs::write(client.join("agent.jsonl"), "{\"t\":1,\"kind\":\"text\"}\n{\"t\":2,\"kind\":\"text\"}\n{\"t\":3").unwrap();
        for not_a_track in ["agent.idx", "agent.jsonl.part", ".agent.jsonl"] {
            fs::write(client.join(not_a_track), "{\"t\":999}\n").unwrap();
        }
        // A name no simee gives a track, and that no reader would take, must not stop the rebuild.
        #[cfg(unix)]
        fs::write(client.join("a:b.jsonl"), "{\"t\":999}\n").unwrap();
        fs::remove_file(r.dir.join(MANIFEST)).unwrap();
        assert_eq!(store.recover("d").unwrap().rebuilt.len(), 1);
        let m = store.open("d", &r.manifest.id).unwrap().manifest;
        let state = m.tracks.device_state.unwrap();
        assert_eq!((state.file.as_str(), state.count), ("device_state.jsonl", 2), "the torn last line isn't counted");
        let found: Vec<_> = m.tracks.client.iter().map(|t| (t.name.as_str(), t.file.as_str(), t.count)).collect();
        assert_eq!(found, [("agent", "client/agent.jsonl", 2), ("steps", "client/steps.jsonl", 1)]);
        assert_eq!(m.span.t1_ns, 90, "the last row's time, not a client's own length");
    }

    #[cfg(unix)]
    #[test]
    fn recover_follows_no_link_out_of_the_recording() {
        let tmp = Tmp::new("recover-links");
        let store = tmp.store();
        let r = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let outside = tmp.0.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("a.jsonl"), "{\"t\":9}\n").unwrap();
        std::os::unix::fs::symlink(&outside, r.dir.join("client")).unwrap();
        std::os::unix::fs::symlink(outside.join("a.jsonl"), r.dir.join("device_state.jsonl")).unwrap();
        fs::remove_file(r.dir.join(MANIFEST)).unwrap();
        assert_eq!(store.recover("d").unwrap().rebuilt.len(), 1);
        let m = store.open("d", &r.manifest.id).unwrap().manifest;
        assert!(m.tracks.client.is_empty() && m.tracks.device_state.is_none() && m.span.t1_ns == 0, "{:?}", m.tracks);
    }

    /// One bad entry must not make a recording that can't be listed, deleted or pruned.
    #[test]
    fn a_recording_with_an_unusable_entry_lists_opens_deletes_and_prunes() {
        let tmp = Tmp::new("bad-entry");
        let store = tmp.store();
        let bad = |t: u64| {
            let r = make(&store, "d", t, OriginKind::RingSave);
            let path = r.dir.join(MANIFEST);
            let mut v: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            v["state"] = "complete".into();
            v["device"]["displays"] = serde_json::json!([{"name": 1}]);
            v["video"] = serde_json::json!({"state": "webm", "codec": "vp9", "pictures": ["x"]});
            v["tracks"] = serde_json::json!({"client": [{"name": "a", "file": "../../a"}], "device_state": {"file": "/etc/passwd"}});
            fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
            (r.manifest.id, path, v)
        };
        let (id, path, v) = bad(1_795_000_000);
        assert_eq!(store.list(None).unwrap().len(), 1);
        let m = store.open("d", &id).unwrap().manifest;
        assert_eq!(m.warnings.iter().filter(|w| w.starts_with("unreadable:")).count(), 4, "{:?}", m.warnings);
        assert!(m.tracks.client.is_empty() && m.tracks.device_state.is_none());
        store.update("d", &id, |m| m.markers = 3).unwrap();
        let out: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for at in ["/device/displays", "/video/pictures", "/tracks/client", "/tracks/device_state"] {
            assert_eq!(out.pointer(at), v.pointer(at), "{at}");
        }
        assert_eq!((&out["markers"], &out["warnings"]), (&3.into(), &serde_json::json!([])));
        assert_eq!(store.recover("d").unwrap(), Recovery::default());
        store.delete("d", &id).unwrap();
        assert!(store.list(None).unwrap().is_empty());
        let (id, ..) = bad(1_795_000_001);
        assert_eq!(store.prune(0).unwrap().iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), [id.as_str()]);
    }

    /// Whole JSON with a shape this simee doesn't know is a newer simee's: rebuilding it would
    /// lose what it says.
    #[test]
    fn recover_leaves_a_manifest_it_cannot_understand_and_says_so() {
        let tmp = Tmp::new("recover-unknown");
        let store = tmp.store();
        let r = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        fs::write(r.dir.join("events.jsonl"), "{\"t\":5}\n").unwrap();
        let path = r.dir.join(MANIFEST);
        let good: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let with = |at: &str, to: Value| {
            let mut v = good.clone();
            v[at] = to;
            v
        };
        let cases = [
            (with("state", "paused".into()), "paused"),
            (with("video", serde_json::json!({"state": "av1", "codec": "av1"})), "av1"),
            (with("schema_version", Value::Null), "schema_version"),
        ];
        for (v, why) in cases {
            let bytes = serde_json::to_vec(&v).unwrap();
            fs::write(&path, &bytes).unwrap();
            let rec = store.recover("d").unwrap();
            assert!(rec.rebuilt.is_empty() && rec.partial.is_empty(), "{why}: {rec:?}");
            assert_eq!(rec.unreadable.len(), 1, "{why}");
            assert!(rec.unreadable[0].0 == r.manifest.id && rec.unreadable[0].1.contains(why), "{rec:?}");
            assert_eq!(fs::read(&path).unwrap(), bytes, "{why}: rewritten");
            // Nor does pruning take it.
            assert!(store.prune(0).unwrap().is_empty() && r.dir.exists(), "{why}");
        }
        // Cut at any point, or empty, it is torn and rebuilt.
        let whole = serde_json::to_vec(&good).unwrap();
        for cut in [0, 1, whole.len() / 2, whole.len() - 1] {
            fs::write(&path, &whole[..cut]).unwrap();
            assert_eq!(store.recover("d").unwrap().rebuilt.len(), 1, "cut at {cut}");
        }
    }

    #[test]
    fn a_track_file_outside_the_recording_is_not_written() {
        let tmp = Tmp::new("outside");
        let store = tmp.store();
        let r = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let before = fs::read(r.dir.join(MANIFEST)).unwrap();
        let track = ClientTrack { name: "a".into(), file: "/tmp/a.jsonl".into(), ..ClientTrack::default() };
        assert!(store.update("d", &r.manifest.id, |m| m.tracks.client.push(track)).is_err());
        assert_eq!(fs::read(r.dir.join(MANIFEST)).unwrap(), before);
    }

    #[test]
    fn usage_and_prune_candidates() {
        let tmp = Tmp::new("prune");
        let store = tmp.store();
        let mk = |dev: &str, t: u64, kind: OriginKind, bytes: usize, state: State| {
            let r = make(&store, dev, t, kind);
            fs::write(r.dir.join("video.webm"), vec![0u8; bytes]).unwrap();
            store.update(dev, &r.manifest.id, |m| m.state = state).unwrap();
            r.manifest.id
        };
        let old_clip = mk("a", 1_795_000_000, OriginKind::RingSave, 1000, State::Complete);
        let take = mk("a", 1_795_000_001, OriginKind::Manual, 1000, State::Complete);
        let live_clip = mk("b", 1_795_000_002, OriginKind::RingSave, 1000, State::Recording);
        let busy = mk("b", 1_795_000_003, OriginKind::RingSave, 1000, State::Complete);
        store
            .update("b", &busy, |m| m.video = Some(Video { state: VideoState::Transcoding, codec: "h264".into(), ..Video::default() }))
            .unwrap();
        let new_clip = mk("b", 1_795_000_004, OriginKind::Trigger, 1000, State::Partial);

        let usage = store.usage(None).unwrap();
        assert_eq!(usage.len(), 5);
        assert!(usage.iter().all(|u| u.bytes >= 1000));
        let total: u64 = usage.iter().map(|u| u.bytes).sum();
        let ids = |c: Vec<Candidate>| c.into_iter().map(|c| c.id).collect::<Vec<_>>();

        assert!(store.prune_candidates(total).unwrap().is_empty());
        // A little over: only the oldest unkept clip goes.
        assert_eq!(ids(store.prune_candidates(total - 1).unwrap()), std::slice::from_ref(&old_clip));
        // Far over: every eligible clip, oldest first, and never the take, the live one or the transcoding one.
        assert_eq!(ids(store.prune_candidates(0).unwrap()), [old_clip, new_clip]);
        let _ = (take, live_clip);
    }

    #[test]
    fn prune_rechecks_keep_under_the_lock() {
        let tmp = Tmp::new("prune-pin");
        let store = tmp.store();
        let r = make(&store, "a", 1_795_000_000, OriginKind::RingSave);
        let id = r.manifest.id.clone();
        store.update("a", &id, |m| m.state = State::Complete).unwrap();
        fs::write(r.dir.join("video.webm"), [0u8; 100]).unwrap();
        // The scan sees an unkept, complete clip.
        let found = store.prune_candidates(0).unwrap();
        assert_eq!(found.len(), 1);
        // Pinned after the scan, before the delete.
        store.update("a", &id, |m| m.keep = true).unwrap();
        assert!(store.prune_these(found.clone()).unwrap().is_empty());
        assert!(r.dir.join("video.webm").exists());
        // Restarted (live) after the scan: also kept.
        store
            .update("a", &id, |m| {
                m.keep = false;
                m.state = State::Recording;
            })
            .unwrap();
        assert!(store.prune_these(found.clone()).unwrap().is_empty());
        assert!(r.dir.join("video.webm").exists());
        // Neighboring behavior: still eligible, it is deleted.
        store.update("a", &id, |m| m.state = State::Complete).unwrap();
        assert_eq!(store.prune_these(found).unwrap().len(), 1);
        assert!(!r.dir.exists());
    }

    #[test]
    fn delete_if_refuses_when_the_check_fails_under_the_lock() {
        let tmp = Tmp::new("delete-if");
        let store = tmp.store();
        let r = make(&store, "a", 1_795_000_000, OriginKind::RingSave);
        let id = r.manifest.id.clone();
        // Still recording: the prune rule says no, and nothing is touched.
        assert!(!store.delete_if("a", &id, |m, _| m.is_some_and(prunable)).unwrap());
        assert!(r.dir.join(MANIFEST).exists());
        store.update("a", &id, |m| m.state = State::Complete).unwrap();
        assert!(store.delete_if("a", &id, |m, _| m.is_some_and(prunable)).unwrap());
        assert!(!r.dir.exists());
    }

    #[test]
    fn prune_collects_an_empty_husk() {
        let tmp = Tmp::new("prune-husk");
        let store = tmp.store();
        let r = make(&store, "a", 1_795_000_000, OriginKind::Manual);
        let kept = make(&store, "a", 1_795_000_001, OriginKind::Manual);
        // What a delete racing a recover leaves: the lock and nothing else.
        fs::remove_file(r.dir.join(MANIFEST)).unwrap();
        let u = store.usage(None).unwrap();
        assert!(u.iter().find(|u| u.id == r.manifest.id).unwrap().empty);
        assert!(!u.iter().find(|u| u.id == kept.manifest.id).unwrap().empty);
        // Even under quota, and a manifest-less dir with files is not a husk.
        let done = store.prune(u64::MAX).unwrap();
        assert_eq!(done.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), [r.manifest.id.as_str()]);
        assert!(!r.dir.exists());
        assert!(kept.dir.exists());
        let torn = make(&store, "a", 1_795_000_002, OriginKind::Manual);
        fs::remove_file(torn.dir.join(MANIFEST)).unwrap();
        fs::write(torn.dir.join("events.jsonl"), "{}\n").unwrap();
        assert!(store.prune(u64::MAX).unwrap().is_empty());
        assert!(torn.dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn recover_propagates_io_errors_instead_of_rebuilding() {
        let tmp = Tmp::new("recover-io");
        let store = tmp.store();
        let r = make(&store, "d", 1_795_000_000, OriginKind::Manual);
        let before = fs::read(r.dir.join(MANIFEST)).unwrap();
        // A symlink loop: reading it fails with ELOOP even as root (where chmod 000 doesn't
        // stop a read), and the error is neither missing nor corrupt. Rebuilding would replace it.
        fs::remove_file(r.dir.join(MANIFEST)).unwrap();
        std::os::unix::fs::symlink(MANIFEST, r.dir.join(MANIFEST)).unwrap();
        let err = store.recover("d").unwrap_err();
        assert!(!matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidData), "{err:?}");
        assert!(fs::symlink_metadata(r.dir.join(MANIFEST)).unwrap().file_type().is_symlink(), "nothing was rebuilt over it");
        // Neighboring behavior: with the manifest back, recover works.
        fs::remove_file(r.dir.join(MANIFEST)).unwrap();
        fs::write(r.dir.join(MANIFEST), &before).unwrap();
        assert_eq!(store.recover("d").unwrap().partial.len(), 1);
    }
}
