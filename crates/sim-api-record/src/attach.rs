//! `recording_attach` and the automatic attach of perf records (#1045, design:
//! docs/design/record-playback.md, sections 1 and 6, "Attachments"): a capture (a Perfetto trace,
//! an xctrace bundle, `ui_updates.json`, a heap dump) copied into the recording's `attachments/`
//! under a checked name, with its manifest entry placed on the recording clock.
//!
//! Every manifest change goes through [`RecordingStore::update`], which holds `manifest.lock` and
//! applies it to a fresh read, so an attach racing the transcode's commit leaves both. The file is
//! put in place under that lock too: a name is taken once. A perf record's artifact is hard-linked
//! when the store and the recording share a filesystem (the perf store's retention then can't take
//! the recording's copy away) and copied otherwise; a file the caller names is always copied.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_core::hostfs;
use sim_core::perf::record::{self as perf_record, Records};
use sim_recording::recording::attach::{
    file_name, kind_of_record, overlaps_recording, record_range, resolve_range, unique_name, valid_kind,
};
use sim_recording::recording::files::AttachmentSeals;
use sim_recording::recording::{Attachment, Manifest, RecordingStore};

use super::{Recorders, need_id};
use crate::params::str_param;
use crate::stream::opt_int;

/// The perf records beside a recordings directory: the perf store's `records/`.
fn records_of(store: &RecordingStore) -> Result<Records, String> {
    let root = store.root().parent().ok_or("the recordings directory has no perf store beside it")?;
    Ok(Records::new(root.join("records")))
}

/// Where an attachment comes from.
enum Source {
    /// A file or directory the caller named: copied.
    Path(PathBuf),
    /// A perf record's artifact, and the record: linked when it can be.
    Record(PathBuf, Box<perf_record::Manifest>),
}

impl Source {
    fn path(&self) -> &Path {
        match self {
            Source::Path(p) | Source::Record(p, _) => p,
        }
    }
}

/// What to attach to which recording.
struct Request {
    kind: String,
    name: Option<String>,
    t0: Option<u64>,
    t1: Option<u64>,
    source: Source,
}

impl Recorders {
    /// `recording_attach {id, record_id? | path?, kind?, t0_ns?, t1_ns?, name?}`.
    pub(super) fn attach(&self, p: &Value) -> Result<Value, String> {
        let id = need_id(p)?;
        let (device, manifest) = self.read(id)?;
        let (path, record_id) = (str_param(p, "path"), str_param(p, "record_id"));
        let source = match (path, record_id) {
            (Some(_), Some(_)) => return Err("give `path` or `record_id`, not both".into()),
            (None, None) => {
                return Err("give `path` (a file on this host) or `record_id` (a perf record, `perf_records` lists them)".into());
            }
            (Some(path), None) => Source::Path(PathBuf::from(path)),
            (None, Some(rid)) => {
                let records = records_of(&self.store)?;
                let found = records
                    .get(rid)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("no perf record `{rid}`: `perf_records` lists them"))?;
                let artifact = records.artifact(&found).map_err(|e| e.to_string())?;
                Source::Record(artifact, Box::new(found))
            }
        };
        let kind = match (str_param(p, "kind"), &source) {
            (Some(k), _) => k.to_owned(),
            (None, Source::Record(_, r)) => kind_of_record(&r.kind, &r.format).unwrap_or(&r.kind).to_owned(),
            (None, Source::Path(_)) => return Err("missing `kind`: what the file is (`perfetto`, `xctrace`, `hprof`, …)".into()),
        };
        let request =
            Request { kind, name: str_param(p, "name").map(str::to_owned), t0: opt_int(p, "t0_ns")?, t1: opt_int(p, "t1_ns")?, source };
        let (attached, all) = attach(&self.store, &device, &manifest, request)?;
        Ok(json!({"id": id, "attached": attached, "attachments": all}))
    }
}

/// The attachment's field that says what made its capture, from the perf record's summary:
/// [`SIGNPOSTS`] for a signpost collection, whose intervals the Perfetto export draws.
pub(super) const SOURCE: &str = "source";
pub(super) const SIGNPOSTS: &str = "signposts";

/// The most bytes a `path` attachment may copy in: a trace or a heap dump is well under it.
pub(super) const MAX_BYTES: u64 = 256 << 20;
/// The most files and directories a `path` attachment may hold.
pub(super) const MAX_ENTRIES: u32 = 10_000;

/// What is left of a copy's allowance.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Budget {
    pub(super) bytes: u64,
    pub(super) entries: u32,
}

/// The allowance `recording_attach` gives a copy.
pub(super) const fn copy_budget() -> Budget {
    Budget { bytes: MAX_BYTES, entries: MAX_ENTRIES }
}

/// How far the recording's clock has run, for a range's end: the span's end, or for one still
/// recording (whose span only moves at a sealed segment) the host clock since its origin.
fn range_limit(m: &Manifest) -> u64 {
    if m.state.is_live() { m.span.t1_ns.max(sim_hostclock::mono_ns().saturating_sub(m.clock.origin_mono_ns)) } else { m.span.t1_ns }
}

/// Attaches `request` to the recording `id` of `device`: the entry added (the existing one when the
/// same perf record is attached already) and every attachment after it. `seen` is the manifest the
/// caller read, which only gives the range's defaults and the clock: what is attached is decided
/// under the lock, from a fresh read. The copy is made first, under a hidden name in
/// `attachments/` and outside the lock (a big file must not stall the take's own manifest and
/// sample writes); the lock is held only to name it, rename it into place and record it.
fn attach(store: &RecordingStore, device: &str, seen: &Manifest, request: Request) -> Result<(Attachment, Vec<Attachment>), String> {
    if !valid_kind(&request.kind) {
        return Err(format!(
            "`kind` {:?} is lowercase letters, digits, `_` and `-`, starting with a letter, at most 32 bytes",
            request.kind
        ));
    }
    let src = request.source.path();
    let name = file_name(request.name.as_deref(), &src.to_string_lossy())?;
    let record = match &request.source {
        Source::Record(_, r) => Some(r),
        Source::Path(_) => None,
    };
    let from_record = record.and_then(|r| record_range(&seen.clock.map(), seen.clock.origin_mono_ns, r.t0, r.t1));
    if record.is_some() && from_record.is_none() {
        return Err("the recording's clock has no snapshot to place the record by".into());
    }
    let dir = store.dir(device, &seen.id).map_err(|e| e.to_string())?;
    let attachments = dir.join("attachments");
    // The same perf record twice is one attachment: no copy for it.
    if let Some(r) = record
        && let Ok(now) = store.open(device, &seen.id)
        && let Some(a) = now.manifest.attachments.iter().find(|a| a.record_id.as_deref() == Some(r.id.as_str()))
    {
        return Ok((a.clone(), now.manifest.attachments));
    }
    let part = make_part(src, &attachments, record.is_some()).map_err(|e| format!("{}: {e}", src.display()))?;
    // Its checksums too, before the lock.
    let seals = part.file_name().and_then(|n| n.to_str()).and_then(|part| AttachmentSeals::read(&attachments, part).ok());
    let explicit = request.name.is_some();
    let placed = std::cell::RefCell::new(None::<PathBuf>);
    let attach = |m: &mut Manifest| -> Result<Attachment, String> {
        if let Some(r) = record
            && let Some(a) = m.attachments.iter().find(|a| a.record_id.as_deref() == Some(r.id.as_str()))
        {
            return Ok(a.clone());
        }
        // Names taken by the manifest, and by files a failed attach left behind.
        let mut taken: Vec<String> = m.attachments.iter().map(|a| a.name.clone()).collect();
        if let Ok(rd) = fs::read_dir(&attachments) {
            taken.extend(rd.filter_map(|e| e.ok()?.file_name().into_string().ok()));
        }
        let taken: Vec<&str> = taken.iter().map(String::as_str).collect();
        if explicit && taken.contains(&name.as_str()) {
            return Err(format!("`{name}` is in this recording's attachments already: pick another `name`"));
        }
        let name = unique_name(&taken, &name);
        let (t0_ns, t1_ns) = resolve_range(request.t0, request.t1, from_record, range_limit(m))?;
        let dest = attachments.join(&name);
        fs::rename(&part, &dest).map_err(|e| format!("attachments/{name}: {e}"))?;
        *placed.borrow_mut() = Some(dest);
        let a = Attachment {
            name: name.clone(),
            path: format!("attachments/{name}"),
            kind: request.kind.clone(),
            t0_ns,
            t1_ns,
            record_id: record.map(|r| r.id.clone()),
            extra: record.and_then(|r| r.summary.get(SOURCE)).map(|s| (SOURCE.to_owned(), s.clone())).into_iter().collect(),
        };
        m.attachments.push(a.clone());
        Ok(a)
    };
    let result = store
        .update_sealing(device, &seen.id, |m| {
            let attached = attach(m);
            let sealed = match (&attached, placed.borrow().is_some()) {
                (Ok(a), true) => seals.map(|s| s.named(&a.name)),
                _ => Some(Vec::new()),
            };
            (attached, sealed)
        })
        .map_err(|e| format!("manifest: {e}"))
        .and_then(|r| r);
    let rm = |p: &Path| {
        let _ = fs::remove_file(p).or_else(|_| fs::remove_dir_all(p));
    };
    match &result {
        Ok(_) if placed.borrow().is_some() => {}
        Ok(_) => rm(&part),
        // A refused or failed attach leaves no file to block the name.
        Err(_) => {
            rm(&part);
            if let Some(dest) = placed.borrow().as_ref() {
                rm(dest);
            }
        }
    }
    let a = result?;
    let all = store.open(device, &seen.id).map(|r| r.manifest.attachments).map_err(|e| e.to_string())?;
    Ok((a, all))
}

/// Builds the attachment under a hidden name in `dir` and returns it: a file or a directory's tree
/// from `src`, or for a perf record's file a hard link when the filesystem allows. A copy stops at
/// [`MAX_BYTES`] and [`MAX_ENTRIES`] and takes nothing through a link; the source is opened and
/// checked to be the file the path names, so a swap for a link between the check and the read is
/// refused.
fn make_part(src: &Path, dir: &Path, link: bool) -> Result<PathBuf, String> {
    make_part_within(src, dir, link, copy_budget())
}

/// [`make_part`] with the allowance given, so a test can use a small one.
pub(super) fn make_part_within(src: &Path, dir: &Path, link: bool, mut budget: Budget) -> Result<PathBuf, String> {
    sim_core::perf::private_dir(dir).map_err(|e| e.to_string())?;
    let tag = sim_core::entropy::hex(6).map_err(|e| e.to_string())?;
    let part = dir.join(format!(".{tag}.part"));
    let built = if link {
        // A perf store's own artifact: any size, linked when it can be.
        match fs::hard_link(src, &part) {
            Ok(()) => Ok(()),
            Err(_) if fs::metadata(src).is_ok_and(|m| m.is_dir()) => {
                copy_tree(src, &part, 0, &mut Budget { bytes: u64::MAX, entries: u32::MAX })
            }
            Err(_) => copy_file(src, &part, &mut Budget { bytes: u64::MAX, entries: u32::MAX }),
        }
    } else {
        match fs::symlink_metadata(src) {
            Err(e) => Err(e.to_string()),
            Ok(m) if m.is_dir() => copy_tree(src, &part, 0, &mut budget),
            Ok(_) => copy_file(src, &part, &mut budget),
        }
    };
    match built {
        Ok(()) => Ok(part),
        Err(e) => {
            let _ = fs::remove_file(&part).or_else(|_| fs::remove_dir_all(&part));
            Err(e)
        }
    }
}

/// How deep a directory attachment may nest: a bundle is a few levels, a loop is none.
pub(super) const MAX_DEPTH: usize = 16;

/// Opens `src` for reading when it is a regular file that the path names itself, not through a
/// link: `lstat` refuses anything else before the open (a FIFO would block it for ever), the open
/// is `O_NONBLOCK|O_NOFOLLOW` for a path swapped for one meanwhile, and the opened file and the
/// path's own `lstat` must be the same file.
pub(super) fn open_plain(src: &Path) -> Result<(fs::File, u64), String> {
    open_plain_after(src, || {})
}

/// [`open_plain`], which calls `looked` between its look at the file and the open, for a test to change the file there.
pub(super) fn open_plain_after(src: &Path, looked: impl FnOnce()) -> Result<(fs::File, u64), String> {
    let named = || format!("{}: a regular file or a directory is attached, not a link, a pipe or a device", src.display());
    let path = fs::symlink_metadata(src).map_err(|e| format!("{}: {e}", src.display()))?;
    if !path.is_file() {
        return Err(named());
    }
    let seen = hostfs::path_id(src).map_err(|e| format!("{}: {e}", src.display()))?;
    looked();
    let mut open = fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut open, (rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::NOFOLLOW).bits() as i32);
    let file = open.open(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let opened = file.metadata().map_err(|e| e.to_string())?;
    if !opened.is_file() || hostfs::file_id(&file).map_err(|e| e.to_string())? != seen {
        return Err(named());
    }
    Ok((file, opened.len()))
}

pub(super) fn copy_file(src: &Path, dest: &Path, budget: &mut Budget) -> Result<(), String> {
    use std::io::{Read as _, Write as _};
    budget.entries = budget.entries.checked_sub(1).ok_or_else(|| format!("more than {MAX_ENTRIES} files and directories"))?;
    let (from, len) = open_plain(src)?;
    if len > budget.bytes {
        return Err(format!("{} is over the {} MiB an attachment may copy", src.display(), MAX_BYTES >> 20));
    }
    let mut to = sim_core::perf::private_file().write(true).create_new(true).open(dest).map_err(|e| e.to_string())?;
    // The file may grow while it is read: the allowance bounds the read, not the size seen first.
    let copied = std::io::copy(&mut from.take(budget.bytes.saturating_add(1)), &mut to).map_err(|e| e.to_string())?;
    if copied > budget.bytes {
        return Err(format!("{} is over the {} MiB an attachment may copy", src.display(), MAX_BYTES >> 20));
    }
    budget.bytes -= copied;
    to.flush().map_err(|e| e.to_string())
}

/// Whether the directory at `src` is still the one with this [`hostfs::path_id`].
pub(super) fn still_the_dir(src: &Path, id: (u64, u64)) -> std::io::Result<bool> {
    Ok(fs::symlink_metadata(src)?.is_dir() && hostfs::path_id(src)? == id)
}

fn copy_tree(src: &Path, dest: &Path, depth: usize, budget: &mut Budget) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("a directory nested more than 16 levels".into());
    }
    budget.entries = budget.entries.checked_sub(1).ok_or_else(|| format!("more than {MAX_ENTRIES} files and directories"))?;
    if !fs::symlink_metadata(src).map_err(|e| format!("{}: {e}", src.display()))?.is_dir() {
        return Err(format!("{}: a regular file or a directory is attached, not a link or a device", src.display()));
    }
    let before = hostfs::path_id(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let entries: Vec<_> =
        fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))?.collect::<Result<_, _>>().map_err(|e| e.to_string())?;
    // The directory is still the one that was checked, not a link put in its place meanwhile.
    if !still_the_dir(src, before).map_err(|e| e.to_string())? {
        return Err(format!("{} changed while it was read", src.display()));
    }
    sim_core::perf::private_dir(dest).map_err(|e| e.to_string())?;
    for entry in entries {
        // Each child is resolved through `src`: it must still be the directory that was checked.
        if !still_the_dir(src, before).map_err(|e| e.to_string())? {
            return Err(format!("{} changed while it was read", src.display()));
        }
        let (from, to) = (entry.path(), dest.join(entry.file_name()));
        // A link inside a bundle is left out: it could point anywhere on the host.
        match entry.file_type().map_err(|e| e.to_string())? {
            t if t.is_dir() => copy_tree(&from, &to, depth + 1, budget)?,
            t if t.is_file() => copy_file(&from, &to, budget)?,
            _ => {}
        }
    }
    Ok(())
}

/// A perf record that a live recording of its device takes in: each recording of `device` that is
/// running and overlaps `[t0, t1]` gets it attached ([`kind_of_record`] says which records).
/// `perf_root` is the perf store's directory, `recordings/` in it. Called after the store commits a
/// record, in whichever process committed it; it only reads the store's files, and any failure is
/// reported on stderr and never the commit's.
pub fn auto_attach(perf_root: &Path, m: &perf_record::Manifest) {
    let Some(kind) = kind_of_record(&m.kind, &m.format) else { return };
    let store = RecordingStore::new(perf_root.join("recordings"));
    // No recordings directory (the common case) is nothing to do, quickly.
    if !perf_root.join("recordings").join(&m.device).is_dir() {
        return;
    }
    let Ok(list) = store.list(Some(&m.device)) else { return };
    let records = Records::new(perf_root.join("records"));
    for rec in list.into_iter().filter(|r| r.state.is_live()) {
        let origin_unix = rec.clock.origin_unix_ns;
        if !overlaps_recording(origin_unix, None, m.t0, m.t1) || !super::has_live_owner(&store, &m.device, &rec.id) {
            continue;
        }
        let Ok(artifact) = records.artifact(m) else { continue };
        let request =
            Request { kind: kind.to_owned(), name: None, t0: None, t1: None, source: Source::Record(artifact, Box::new(m.clone())) };
        if let Err(e) = attach(&store, &m.device, &rec, request) {
            sim_core::serve_log::warn("sim_api", &format!("simee: attaching record {} to recording {}: {e}", m.id, rec.id));
        }
    }
}
