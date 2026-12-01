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
use sim_core::perf::record::{self as perf_record, Records};
use sim_core::recording::attach::{file_name, kind_of_record, overlaps_recording, record_range, resolve_range, unique_name, valid_kind};
use sim_core::recording::{Attachment, Manifest, RecordingStore};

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

/// Attaches `request` to the recording `id` of `device`: the entry added (the existing one when the
/// same perf record is attached already) and every attachment after it. `seen` is the manifest the
/// caller read, which only gives the range's defaults and the clock: what is attached is decided
/// under the lock, from a fresh read.
fn attach(store: &RecordingStore, device: &str, seen: &Manifest, request: Request) -> Result<(Attachment, Vec<Attachment>), String> {
    if !valid_kind(&request.kind) {
        return Err(format!(
            "`kind` {:?} is lowercase letters, digits, `_` and `-`, starting with a letter, at most 32 bytes",
            request.kind
        ));
    }
    let src = request.source.path();
    let meta = fs::symlink_metadata(src).map_err(|e| format!("{}: {e}", src.display()))?;
    if meta.file_type().is_symlink() || !(meta.is_file() || meta.is_dir()) {
        return Err(format!("{}: a regular file or a directory is attached, not a link or a device", src.display()));
    }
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
    let explicit = request.name.is_some();
    let result = store
        .update(device, &seen.id, |m| -> Result<(Attachment, bool), String> {
            // The same perf record twice is one attachment.
            if let Some(r) = record
                && let Some(a) = m.attachments.iter().find(|a| a.record_id.as_deref() == Some(r.id.as_str()))
            {
                return Ok((a.clone(), false));
            }
            let taken: Vec<&str> = m.attachments.iter().map(|a| a.name.as_str()).collect();
            if explicit && taken.contains(&name.as_str()) {
                return Err(format!("`{name}` is an attachment of this recording already: pick another `name`"));
            }
            let name = unique_name(&taken, &name);
            let (t0_ns, t1_ns) = resolve_range(request.t0, request.t1, from_record, m.span.t1_ns)?;
            put(src, &dir.join("attachments"), &name, record.is_some()).map_err(|e| format!("attachments/{name}: {e}"))?;
            let a = Attachment {
                name: name.clone(),
                path: format!("attachments/{name}"),
                kind: request.kind.clone(),
                t0_ns,
                t1_ns,
                record_id: record.map(|r| r.id.clone()),
                extra: Default::default(),
            };
            m.attachments.push(a.clone());
            Ok((a, true))
        })
        .map_err(|e| format!("manifest: {e}"))??;
    let all = store.open(device, &seen.id).map(|r| r.manifest.attachments).map_err(|e| e.to_string())?;
    Ok((result.0, all))
}

/// Puts `src` at `<dir>/<name>` (a file, or a directory's tree), through a hidden name that is
/// renamed into place, so a reader of `attachments/` sees all of it or none. `link` hard-links a
/// file when the filesystem allows, and copies when it doesn't.
fn put(src: &Path, dir: &Path, name: &str, link: bool) -> std::io::Result<()> {
    sim_core::perf::private_dir(dir)?;
    let (dest, part) = (dir.join(name), dir.join(format!(".{name}.part")));
    if dest.exists() {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "already there"));
    }
    let _ = fs::remove_file(&part).or_else(|_| fs::remove_dir_all(&part));
    let built = if fs::metadata(src)?.is_dir() {
        copy_tree(src, &part, 0)
    } else if link && fs::hard_link(src, &part).is_ok() {
        Ok(())
    } else {
        copy_file(src, &part)
    };
    built.and_then(|()| fs::rename(&part, &dest)).inspect_err(|_| {
        let _ = fs::remove_file(&part).or_else(|_| fs::remove_dir_all(&part));
    })
}

/// How deep a directory attachment may nest: a bundle is a few levels, a loop is none.
const MAX_DEPTH: usize = 16;

fn copy_file(src: &Path, dest: &Path) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut from = fs::File::open(src)?;
    let mut to = sim_core::perf::private_file().write(true).create_new(true).open(dest)?;
    std::io::copy(&mut from, &mut to)?;
    to.flush()
}

fn copy_tree(src: &Path, dest: &Path, depth: usize) -> std::io::Result<()> {
    if depth > MAX_DEPTH {
        return Err(std::io::Error::other("a directory nested more than 16 levels"));
    }
    sim_core::perf::private_dir(dest)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let (from, to) = (entry.path(), dest.join(entry.file_name()));
        // A link inside a bundle is left out: it could point anywhere on the host.
        match entry.file_type()? {
            t if t.is_dir() => copy_tree(&from, &to, depth + 1)?,
            t if t.is_file() => copy_file(&from, &to)?,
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
pub(crate) fn auto_attach(perf_root: &Path, m: &perf_record::Manifest) {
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
            eprintln!("simee: attaching record {} to recording {}: {e}", m.id, rec.id);
        }
    }
}
