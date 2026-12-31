//! What a program that copies a recording asks for (#6298): `recording_files`, `recording_hold` and
//! `recording_release`, and the sealing of a finished recording's files off its caller's thread
//! ([`sim_recording::recording::files`], [`sim_recording::recording::hold`]).

use std::io::{self, Read, Seek};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use sim_recording::recording::files::{JOURNAL, Listed, Listing, OpenedFile, Promise, Sealed, Superseded};
use sim_recording::recording::hold::{DEFAULT_TTL_S, Ended, Hold, MAX_TTL_S};
use sim_recording::recording::{Manifest, RecordingStore, valid_id};

use super::export_bundle::{is_plain_file, plain_manifest};
use super::{Recorders, need_id, no_recording, opt_int, str_param};
use crate::params::need_str;

const MANIFEST: &str = "manifest.json";
/// The longest one call waits for a seal.
const MAX_WAIT: Duration = Duration::from_secs(30);
/// How often a waiting call looks whether the recording changed.
const POLL: Duration = Duration::from_millis(250);
/// The most seals one answer tells of; a full answer says `more`.
const MAX_FILES: usize = 1000;
/// How long after a transcode worker was started for a recording another may be. One that found the queue
/// locked, or that a signal ended, leaves the video waiting.
const WORKER_AGAIN: Duration = Duration::from_secs(60);

/// Starts a transcode worker for a recording of a store, in this process when it is long-lived.
pub(super) type StartWorker = Arc<dyn Fn(&RecordingStore, &str, bool) + Send + Sync>;

/// Seals what the recording `id` of `device` has left, on a thread of its own: the time grows with the
/// recording's length, and the answer to `record_stop` doesn't wait for it. A process that exits first
/// leaves it to the transcode worker or the first listing.
pub(super) fn settle_soon(store: &RecordingStore, device: &str, id: &str) {
    let (store, device, id) = (store.clone(), device.to_owned(), id.to_owned());
    let _ = std::thread::Builder::new().name("simee-record-seal".into()).spawn(move || {
        let _ = store.settle(&device, &id);
    });
}

/// `record_start`'s `hold_s`.
pub(super) fn hold_s(p: &Value) -> Result<Option<u64>, String> {
    match opt_int(p, "hold_s")? {
        Some(s) if !(1..=MAX_TTL_S).contains(&s) => {
            Err(format!("`hold_s` is 1 to {MAX_TTL_S} (7 days), counted from the recording's end, not {s}"))
        }
        s => Ok(s),
    }
}

/// `recording_hold`'s `ttl_s`; the store refuses one that is too long.
pub fn hold_ttl_s(p: &Value) -> Result<u64, String> {
    Ok(opt_int(p, "ttl_s")?.unwrap_or(DEFAULT_TTL_S))
}

/// A hold as whoever took it is told of it: with its id, which is what lets go of it.
pub(super) fn hold_json(h: &Hold) -> Value {
    let mut out = holder_json(h);
    out["hold"] = json!(h.id);
    out
}

/// A hold as anyone is told of it.
fn holder_json(h: &Hold) -> Value {
    json!({"label": h.label, "ttl_s": h.ttl_ms / 1000, "until_unix_ms": h.until_unix_ms()})
}

/// Whether the journal or the manifest was written since another look. Both are looked at, since a
/// recording that ends without a seal changes only the second.
fn stamp(dir: &std::path::Path) -> [Option<(u64, Option<SystemTime>)>; 2] {
    [JOURNAL, "manifest.json"].map(|name| std::fs::metadata(dir.join(name)).ok().map(|m| (m.len(), m.modified().ok())))
}

/// One answer's part of `listing`: what was sealed or taken back after `since`, at most `limit` of it, oldest
/// first; and, once that is all of it, the files that aren't sealed.
fn page(listing: &Listing, since: u64, limit: usize) -> Value {
    enum Seal<'a> {
        File(&'a Listed),
        Gone(&'a Superseded),
    }
    let reset = since > listing.cursor;
    let since = if reset { 0 } else { since };
    let mut seals: Vec<(u64, Seal)> = listing.superseded.iter().map(|s| (s.seq, Seal::Gone(s))).collect();
    let mut open = Vec::new();
    for f in &listing.files {
        match f.promise {
            Promise::Sealed { seq, .. } => seals.push((seq, Seal::File(f))),
            Promise::Growing | Promise::Provisional => open.push(f),
        }
    }
    seals.retain(|(seq, _)| *seq > since);
    seals.sort_by_key(|(seq, _)| *seq);
    let more = seals.len() > limit;
    seals.truncate(limit);
    let (mut files, mut superseded) = (Vec::new(), Vec::new());
    for (_, seal) in &seals {
        match seal {
            Seal::File(f) => files.push(file_json(f)),
            Seal::Gone(s) => superseded.push(json!({"path": s.path, "by": s.by})),
        }
    }
    if !more {
        files.extend(open.into_iter().map(file_json));
    }
    let mut out = json!({
        "state": listing.state,
        "cursor": if more { seals.last().map_or(since, |(seq, _)| *seq) } else { listing.cursor },
        "final": listing.complete && !more,
        "files": files,
        "superseded": superseded,
        "unreadable": listing.unreadable,
        "skipped": listing.skipped,
    });
    if more {
        out["more"] = json!(true);
    }
    if reset {
        out["reset"] = json!(true);
    }
    out
}

fn file_json(f: &Listed) -> Value {
    let mut out = json!({"path": f.path, "kind": f.kind, "bytes": f.bytes, "version": f.version});
    out["promise"] = json!(match &f.promise {
        Promise::Sealed { sha256, .. } => {
            out["sha256"] = json!(sha256);
            "sealed"
        }
        Promise::Growing => "growing",
        Promise::Provisional => "provisional",
    });
    out
}

/// What a [`ReadableFile`] is read from.
pub trait Body: Read + Seek + Send {}

impl<T: Read + Seek + Send> Body for T {}

/// A file of a recording for whoever asked for it: its bytes, how many there are, and a tag that is another for other bytes.
pub struct ReadableFile {
    pub body: Box<dyn Body>,
    pub bytes: u64,
    pub tag: String,
}

/// [`super::open_recording_file`] in `store`.
pub fn open_file_in(store: &RecordingStore, id: &str, path: &str, reveal: bool) -> Result<Option<ReadableFile>, String> {
    if !reveal && !is_plain_file(path) {
        return Ok(None);
    }
    let fail = |e: io::Error| unlisted(id, &e);
    let Some(device) = store.locate(id).map_err(fail)? else { return Ok(None) };
    let Some(OpenedFile { file, bytes, tag }) = store.open_listed(&device, id, path).map_err(fail)? else { return Ok(None) };
    if reveal || path != MANIFEST {
        return Ok(Some(ReadableFile { body: Box::new(file), bytes, tag }));
    }
    let mut raw = Vec::new();
    file.take(bytes).read_to_end(&mut raw).map_err(fail)?;
    let shown = plain_manifest(&store.dir(&device, id).map_err(fail)?, &raw)?;
    let Sealed { bytes, sha256: tag, .. } = Sealed::of_bytes(MANIFEST, &shown);
    Ok(Some(ReadableFile { body: Box::new(io::Cursor::new(shown)), bytes, tag }))
}

impl Recorders {
    /// `recording_files`: from the files, so any process answers it. With `wait_ms` it waits for something
    /// after `since`, by looking at the journal, which whoever records or transcodes writes.
    pub(super) fn files(&self, p: &Value) -> Result<Value, String> {
        let id = need_id(p)?;
        let since = opt_int(p, "since")?.unwrap_or(0);
        let deadline = Instant::now() + Duration::from_millis(opt_int(p, "wait_ms")?.unwrap_or(0)).min(MAX_WAIT);
        let mut looked = None;
        loop {
            // Nobody hears the answer, and sealing can take a while.
            if crate::progress::call_canceled() {
                return Err("`recording_files` was canceled".into());
            }
            let last = Instant::now() >= deadline;
            // Before the files: what changes while they are read is read again.
            let now = self.store.locate(id).ok().flatten().and_then(|d| self.store.dir(&d, id).ok()).map(|dir| stamp(&dir));
            if last || looked != Some(now) {
                looked = Some(now);
                // One whose owner died is marked so first, or it would never be sealed.
                let (device, manifest) = self.read(id)?;
                self.start_worker_for(&manifest);
                let settled = self.store.settle(&device, id);
                let listing = self.store.files(&device, id).map_err(|e| unlisted(id, &e))?;
                if last || listing.cursor != since || listing.complete {
                    let mut out = page(&listing, since, MAX_FILES);
                    out["id"] = json!(id);
                    // Such a recording isn't final until this is put right.
                    if let Err(e) = settled {
                        out["seal_error"] = json!(e.to_string());
                    }
                    self.add_holds(&mut out, &device, id);
                    return Ok(out);
                }
            }
            std::thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
        }
    }

    /// The file `path` of recording `id`, if it is listed now. It seals nothing: a listing did.
    pub(super) fn open_file(&self, id: &str, path: &str, reveal: bool) -> Result<Option<ReadableFile>, String> {
        if !valid_id(id) || self.store.locate(id).map_err(|e| e.to_string())?.is_none() {
            return Ok(None);
        }
        // Marks one whose recorder died: it isn't running.
        match self.read(id) {
            Ok(_) => open_file_in(&self.store, id, path, reveal),
            Err(why) if why == no_recording(id) => Ok(None),
            Err(why) => Err(why),
        }
    }

    /// Starts a transcode worker when the recording's video waits for one: the take's process may have died, and
    /// then nobody started one, or the last one was ended. Not at every look ([`WORKER_AGAIN`]).
    fn start_worker_for(&self, m: &Manifest) {
        // A take that is ending starts its own.
        if !crate::transcode::is_pending(m) || super::has_live_owner(&self.store, &m.device.id, &m.id) {
            return;
        }
        {
            let mut started = self.worker_started.lock().unwrap_or_else(PoisonError::into_inner);
            started.retain(|_, at| at.elapsed() < WORKER_AGAIN);
            if started.contains_key(&m.id) {
                return;
            }
            started.insert(m.id.clone(), Instant::now());
        }
        let start = Arc::clone(&self.start_worker.read().unwrap_or_else(PoisonError::into_inner));
        start(&self.store, &m.id, self.host.holds_across_calls());
    }

    /// What starts a transcode worker, for a test.
    #[cfg(test)]
    pub(super) fn set_start_worker(&self, start: StartWorker) {
        *self.start_worker.write().unwrap_or_else(PoisonError::into_inner) = start;
    }

    /// `recording_hold`: a new hold, or with `hold` that one again from now.
    pub(super) fn hold(&self, p: &Value) -> Result<Value, String> {
        let id = need_id(p)?;
        let (ttl_s, label) = (Some(hold_ttl_s(p)?), str_param(p, "label"));
        let (device, _) = self.read(id)?;
        let held = match str_param(p, "hold") {
            Some(hold) => self.store.renew_hold(&device, id, hold, ttl_s, label),
            None => self.store.hold(&device, id, ttl_s, label),
        };
        let mut out = hold_json(&held.map_err(|e| e.to_string())?);
        out["id"] = json!(id);
        Ok(out)
    }

    /// `recording_release`. One that is gone already is no error: what the caller wants is so. The answer
    /// says when it ran out, since files may have gone before the copy was done.
    pub(super) fn release(&self, p: &Value) -> Result<Value, String> {
        let (hold, id) = (need_str(p, "hold")?, need_id(p)?);
        let (device, _) = self.read(id)?;
        let released = self.store.release(&device, id, hold).map_err(|e| e.to_string())?;
        let mut out = json!({"id": id, "hold": hold, "released": released});
        if !released
            && let Ok(holds) = self.store.holds(&device, id)
            && let Some(ended) = holds.ended.iter().find(|e| e.id == hold)
        {
            out["expired_unix_ms"] = json!(ended.ended_unix_ms);
        }
        Ok(out)
    }

    /// Adds who holds the recording, and whose hold ran out: nothing when nobody ever did. No id: with it
    /// anyone could let go of another's hold.
    fn add_holds(&self, out: &mut Value, device: &str, id: &str) {
        match self.store.holds(device, id) {
            Ok(holds) => {
                if !holds.active.is_empty() {
                    out["holds"] = holds.active.iter().map(holder_json).collect();
                }
                if !holds.ended.is_empty() {
                    let ended = |e: &Ended| json!({"label": e.label, "ended_unix_ms": e.ended_unix_ms});
                    out["holds_expired"] = holds.ended.iter().map(ended).collect();
                }
            }
            Err(e) => out["holds_error"] = json!(e.to_string()),
        }
    }

    /// `status` with `files_cursor` and the holds of the recording it is of.
    pub(super) fn with_files(&self, mut status: Value) -> Value {
        let (Some(id), Some(device)) = (status["id"].as_str().map(str::to_owned), status["device"].as_str().map(str::to_owned)) else {
            return status;
        };
        if valid_id(&id) {
            status["files_cursor"] = self.files_cursor(&device, &id);
            self.add_holds(&mut status, &device, &id);
        }
        status
    }

    /// `null` when the journal can't be read.
    pub(super) fn files_cursor(&self, device: &str, id: &str) -> Value {
        json!(self.store.files_cursor(device, id).ok())
    }

    /// `record_start`'s hold on the recording it just made.
    pub(super) fn hold_from_start(&self, device: &str, id: &str, ttl_s: Option<u64>) -> Result<Option<Value>, String> {
        let Some(ttl_s) = ttl_s else { return Ok(None) };
        self.store.hold(device, id, Some(ttl_s), None).map(|h| Some(hold_json(&h))).map_err(|e| format!("hold: {e}"))
    }
}

fn unlisted(id: &str, e: &io::Error) -> String {
    match e.kind() {
        // Deleted while the call ran.
        io::ErrorKind::NotFound => super::no_recording(id),
        _ => format!("the files of recording `{id}`: {e}"),
    }
}
