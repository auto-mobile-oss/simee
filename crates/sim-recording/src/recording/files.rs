//! Which of a recording's files a client may copy, and when (#6298): the journal `files.jsonl`.
//!
//! The journal is append-only, written under `manifest.lock`, one line per seal:
//!
//! ```text
//! {"seq":12,"path":"audio/seg-000004.pcm","kind":"audio","bytes":384000,"sha256":"..."}
//! {"seq":90,"path":"audio/","superseded_by":"video.webm"}
//! {"seq":91,"path":"manifest.json","kind":"manifest","bytes":4113,"sha256":"..."}
//! ```
//!
//! [`RecordingStore::files`] is what a client reads. Each file comes with a [`Promise`]:
//! - [`Promise::Sealed`]: written, with its checksum, and it won't change. Closed audio segments, attachments
//!   and, without a transcode, closed video segments seal while the recording runs, the tracks and logs after it stops. It says nothing of
//!   stable storage: a power loss can still take a sealed file.
//! - [`Promise::Growing`]: the first `bytes` won't change; more may follow. Tracks, logs and their indexes.
//! - [`Promise::Provisional`]: whole whenever it is read, but another file may replace it. The manifest
//!   until the end, and `perf/samples.jsonl`, whose gaps are filled from the perf store at the stop.
//!
//! With `transcode: "off"` ([`Manifest::transcode_off`] from the first frame on) nothing ever replaces a
//! segment of the video, so the init segments and each segment seal as they close, while the recording
//! runs, and their index is growing. Any other video is listed once, in its final form: `video.webm`, or
//! the segments where none will come (no ffmpeg on the host, a failed transcode). Until then nothing of it
//! is. A manifest made again from the files keeps that promise by this journal (`segments_were_sealed`). A WebM
//! whose sound couldn't be read (`audio_kept:`) is final as it is; a retry that gets the sound in puts
//! another version in its place.
//!
//! A segment that a full disk or a crash cut short is no part of the recording: after the end a segment
//! without a line in `video/index.jsonl`, which gets one once the segment is written, is never sealed and is
//! in [`Listing::skipped`]. Where that index is missing or damaged it says nothing of a segment that it
//! doesn't name: then one whose own boxes are whole is listed, as all that is left to go by.
//!
//! The manifest seals last. An edit after that (a label, an attachment) seals it again with a new
//! `seq`; a later line for a path replaces the earlier one.
//!
//! A file that can't be read (no permission, a bad disk) isn't waited for: its line says so
//! (`{"seq":13,"path":"audio/seg-000002.pcm","unreadable":true}`), it is in [`Listing::unreadable`], and
//! the rest is whole without it. Each settle tries it again.
//!
//! A file that may be replaced (a client's track imported again) is taken back with [`withdraw`] first.
//! That raises its [`Listed::version`], so nobody takes the new file for a longer or an unchanged old one.
//!
//! **Locks.** `seal.lock` comes before `manifest.lock`: a settle holds the first throughout and takes the
//! second for moments, never while it hashes. Nobody waits for `seal.lock` ([`RecordingStore::hold_seals`]
//! only tries it, under `manifest.lock`), so the two can't deadlock. [`withdraw`] and the change it is for
//! are under one hold of `manifest.lock`, and so are a settle's look at the journal and at the files: it
//! sees both as they were before a replacement or as they are after it.
//!
//! [`RecordingStore::settle`] seals what a finished recording has left, and can be run again at any
//! time: after a crash, a full disk, or on a recording made before this. The journal is never the only
//! place a fact is: a file whose size isn't its line's, or a manifest whose hash isn't, isn't sealed.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sim_core::hostfs::{self, FileExt, MetadataExt, Unlocking};
use sim_core::perf::{private_file, replace_file};

use super::manifest::{Manifest, State, VideoState, valid_relative_path};
use super::store::{MANIFEST, RecordingStore, open_lock, read_manifest};
use super::track::whole_lines_len;

/// The journal, in the recording's directory.
pub const JOURNAL: &str = "files.jsonl";
/// Held while files are being sealed, and by a take from its last manifest write but one until its
/// late writes are done: nobody else calls the recording final meanwhile. The OS drops a dead holder's.
const SEAL_LOCK: &str = "seal.lock";
const WEBM: &str = "video.webm";
const PERF: &str = "perf/samples.jsonl";
/// How deep the walk goes: an attached directory nests at most 16.
const MAX_DEPTH: usize = 24;
/// How often a file that changes while it is opened is looked for again.
const REOPENS: usize = 4;
/// Files hashed between two writes of the journal.
const BATCH: usize = 64;

/// What a file of a recording is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Manifest,
    Video,
    Track,
    /// A seek index or a list of segments; it can be made again from the files it indexes.
    Index,
    Log,
    Audio,
    Attachment,
}

/// A file that is written and won't change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sealed {
    /// Relative to the recording's directory, parts joined by `/`.
    pub path: String,
    pub bytes: u64,
    /// Lowercase hex.
    pub sha256: String,
}

/// A SHA-256 as the journal writes it.
pub(super) fn hex(hash: &[u8]) -> String {
    use std::fmt::Write as _;
    hash.iter().fold(String::with_capacity(hash.len() * 2), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

impl Sealed {
    pub fn of_bytes(path: &str, bytes: &[u8]) -> Sealed {
        Sealed { path: path.to_owned(), bytes: bytes.len() as u64, sha256: hex(&Sha256::digest(bytes)) }
    }
}

/// How far a listed file can be relied on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Promise {
    /// `seq` is its line's place in the journal.
    Sealed {
        sha256: String,
        seq: u64,
    },
    Growing,
    Provisional,
}

/// One file as [`RecordingStore::files`] lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub path: String,
    pub kind: Kind,
    /// The whole file when sealed; else what can be copied now.
    pub bytes: u64,
    pub promise: Promise,
    /// Another number than at the last listing: another file has this name now, and what was copied of
    /// the old one is no part of it.
    pub version: u64,
}

/// A file, or with a `/` at the end a directory, that is no longer part of the recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Superseded {
    pub path: String,
    /// The file that holds it now; `None` when it is just gone.
    pub by: Option<String>,
    pub seq: u64,
}

/// A recording's files as they are now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    pub state: State,
    /// The journal's last `seq`: what sealed later has a higher one.
    pub cursor: u64,
    /// Every file that can be read is sealed, the manifest too: `files` is the whole recording, but for
    /// what `unreadable` names.
    pub complete: bool,
    /// By path, the manifest last.
    pub files: Vec<Listed>,
    pub superseded: Vec<Superseded>,
    /// What is there and never listed: links, names another host couldn't have and, once the recording has
    /// ended, segments of the video that were cut short.
    pub skipped: Vec<String>,
    /// Files, or with a `/` at the end directories, that this host couldn't read when it sealed the others.
    pub unreadable: Vec<String>,
}

/// A listed file, open: what is read of it is that file, whatever is put in its place or deleted meanwhile.
#[derive(Debug)]
pub struct OpenedFile {
    pub file: File,
    /// How much of it is the recording's: all of it, or what a growing one had when it was listed.
    pub bytes: u64,
    /// Another text for other bytes, of letters, digits and `-`: the checksum of a sealed file.
    pub tag: String,
}

/// How a [`RecordingStore::settle`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settled {
    /// Everything that can be sealed is.
    Done,
    /// It is still recording.
    Live,
    /// Another thread or process is at it, or the take that made it has more to write.
    Busy,
}

/// What the file at `path` is; `None` for what isn't the recording's: locks, this journal, work files.
fn classify(path: &str) -> Option<Kind> {
    let (top, rest) = path.split_once('/').unwrap_or((path, ""));
    if top == "attachments" {
        // A hidden name is a copy being made; inside an attached directory it is part of it.
        return (!rest.is_empty() && !rest.starts_with('.')).then_some(Kind::Attachment);
    }
    if path.split('/').any(|p| p.starts_with('.') || p.ends_with(".part") || p.ends_with(".fill")) {
        return None;
    }
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("");
    match (top, rest) {
        (MANIFEST, "") => Some(Kind::Manifest),
        (WEBM, "") => Some(Kind::Video),
        ("events.jsonl" | "device_state.jsonl", "") => Some(Kind::Track),
        ("events.idx" | "device_state.idx", "") => Some(Kind::Index),
        (_, "") => None,
        ("video" | "audio", "index.jsonl") => Some(Kind::Index),
        ("video", _) => Some(Kind::Video),
        ("audio", _) => Some(Kind::Audio),
        ("logs" | "network" | "perf" | "client", _) if ext == "idx" => Some(Kind::Index),
        ("logs", _) => Some(Kind::Log),
        ("network" | "perf" | "client", _) => Some(Kind::Track),
        _ => None,
    }
}

/// Whether the video is in the form it will keep, so that the manifest is too.
fn video_is_final(m: &Manifest) -> bool {
    !m.state.is_live()
        && m.video.as_ref().is_none_or(|v| match v.state {
            VideoState::Webm | VideoState::Failed => true,
            VideoState::Segments | VideoState::Transcoding => m.transcode_off,
        })
}

/// A transcode's warning that the WebM is without the sound, which is still in `audio/`.
const AUDIO_KEPT: &str = "audio_kept:";

/// Whether the WebM holds what `audio/` did: the directory is going, or a hold or a crash left it.
fn audio_is_superseded(m: &Manifest) -> bool {
    is_webm(m) && m.audio.as_ref().is_none_or(|a| a.state != VideoState::Segments) && !m.warnings.iter().any(|w| w.starts_with(AUDIO_KEPT))
}

/// The directories of the recording at `dir` that its WebM took the place of. None while the WebM isn't
/// there: they are then all that is left of the video.
pub(super) fn superseded_dirs(dir: &Path, m: &Manifest) -> Vec<&'static str> {
    let is_dir = |name: &&str| fs::symlink_metadata(dir.join(name)).is_ok_and(|f| f.is_dir());
    if m.state.is_live() || !is_webm(m) || !fs::symlink_metadata(dir.join(WEBM)).is_ok_and(|f| f.is_file() && f.len() > 0) {
        return Vec::new();
    }
    [Some("video"), audio_is_superseded(m).then_some("audio")].into_iter().flatten().filter(is_dir).collect()
}

fn is_webm(m: &Manifest) -> bool {
    m.video.as_ref().is_some_and(|v| v.state == VideoState::Webm)
}

/// Whether `path` belongs to the recording `m` describes, now or once its video is final.
fn belongs(m: &Manifest, path: &str) -> bool {
    match path.split_once('/') {
        // Segments that no transcode will replace are the final form from the first on.
        Some(("video", _)) => (video_is_final(m) || m.transcode_off) && !is_webm(m),
        Some(("audio", _)) => !audio_is_superseded(m),
        // Rows whose manifest couldn't be written are taken back once the lock is let go.
        Some(("client", _)) => {
            let track = path.strip_suffix("idx").map_or_else(|| path.to_owned(), |p| format!("{p}jsonl"));
            m.tracks.client.iter().any(|t| t.file == track)
        }
        None if path == WEBM => video_is_final(m) && is_webm(m),
        _ => true,
    }
}

/// Whether the manifest is the one of the WebM that is there. A retry that got the sound in renames its WebM
/// before it writes the manifest, and a crash can fall between them.
fn describes_video(m: &Manifest, walk: &Walk) -> bool {
    let said = m.video.as_ref().map_or(0, |v| v.bytes);
    !is_webm(m) || said == 0 || walk.files.get(WEBM).is_none_or(|&size| size == said)
}

/// Whether `e` is about the file, so that waiting for it is no use, and not about this process (no more
/// descriptors, no memory).
fn is_unreadable(e: &io::Error) -> bool {
    // `EIO`, and Windows' `ERROR_CRC`.
    let bad_disk = if cfg!(windows) { 23 } else { 5 };
    e.kind() == io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(bad_disk)
}

/// The recording's own files with their sizes, and what was passed over.
#[derive(Default)]
struct Walk {
    files: BTreeMap<String, u64>,
    skipped: Vec<String>,
    /// Directories, with a `/` at the end.
    unreadable: Vec<String>,
}

impl Walk {
    fn of(dir: &Path) -> io::Result<Walk> {
        let mut walk = Walk::default();
        walk.enter(dir, "", 0)?;
        walk.skipped.sort();
        Ok(walk)
    }

    /// Passes over `paths` too.
    fn skip(&mut self, paths: Vec<String>) {
        self.files.retain(|p, _| !paths.contains(p));
        self.skipped.extend(paths);
        self.skipped.sort();
    }

    /// Adds what is in `dir`, `prefix` below the recording. No link is followed.
    fn enter(&mut self, dir: &Path, prefix: &str, depth: usize) -> io::Result<()> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            // A transcode removes `audio/` meanwhile.
            Err(e) if e.kind() == io::ErrorKind::NotFound && depth > 0 => return Ok(()),
            Err(e) if depth > 0 && is_unreadable(&e) => {
                self.unreadable.push(prefix.to_owned());
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let path = format!("{prefix}{}", name.to_string_lossy());
            let Ok(kind) = entry.file_type() else { continue };
            // A directory is the recording's when a file in it would be.
            let ours = classify(&path).is_some() || classify(&format!("{path}/x")).is_some();
            if !ours {
                continue;
            }
            if name.to_str().is_none() || !valid_relative_path(&path) || (kind.is_dir() && depth >= MAX_DEPTH) {
                self.skipped.push(path);
            } else if kind.is_dir() {
                self.enter(&entry.path(), &format!("{path}/"), depth + 1)?;
            } else if kind.is_file() {
                match entry.metadata() {
                    Ok(meta) => drop(self.files.insert(path, meta.len())),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            } else {
                self.skipped.push(path);
            }
        }
        Ok(())
    }
}

/// How often [`open_own`] looks again at a file that another took the place of. A writer replaces a file whole (`replace_file`),
/// which can fall between the look and the open: the next look finds the new one.
const LOOKS: u32 = 20;

/// Opens the file at `path` in `dir` when it is a regular one reached through no link.
pub(super) fn open_own(dir: &Path, path: &str) -> io::Result<File> {
    open_own_after(dir, path, || {})
}

/// [`open_own`], which calls `looked` between each look at the file and the open, for a test to change the file there.
fn open_own_after(dir: &Path, path: &str, mut looked: impl FnMut()) -> io::Result<File> {
    let refused = || io::Error::new(io::ErrorKind::InvalidInput, format!("{path:?} isn't a file of the recording"));
    if !valid_relative_path(path) {
        return Err(refused());
    }
    // The parents before the open and after it: a link put in meanwhile is seen.
    let parents = || -> io::Result<()> {
        let mut at = dir.to_owned();
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            at.push(part);
            if parts.peek().is_some() && !fs::symlink_metadata(&at)?.is_dir() {
                return Err(refused());
            }
        }
        Ok(())
    };
    let full = dir.join(path);
    for _ in 0..LOOKS {
        parents()?;
        let (named, id) = hostfs::look(&full)?;
        if !named.is_file() {
            return Err(refused());
        }
        looked();
        let file = File::open(&full)?;
        let same = file.metadata()?.is_file() && hostfs::file_id(&file)? == id;
        parents()?;
        if same {
            return Ok(file);
        }
    }
    Err(refused())
}

/// The checksum of the file at `path` in the recording's directory `dir`, read once in pieces.
fn seal_file(dir: &Path, path: &str) -> io::Result<Sealed> {
    let mut file = open_own(dir, path)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 256 * 1024];
    let mut bytes = 0;
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hash.update(&buf[..n]);
                bytes += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(Sealed { path: path.to_owned(), bytes, sha256: hex(&hash.finalize()) })
}

/// An attachment's files, read while it still has a work name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentSeals(Vec<Sealed>);

impl AttachmentSeals {
    /// Reads the file or directory `part` in `attachments`.
    pub fn read(attachments: &Path, part: &str) -> io::Result<AttachmentSeals> {
        if fs::symlink_metadata(attachments.join(part))?.is_file() {
            return seal_file(attachments, part).map(|s| AttachmentSeals(vec![s])).map(|s| s.below(part));
        }
        let mut walk = Walk::default();
        // The walk goes by where a file will be, whatever the attachment is called.
        let prefix = "attachments/x/";
        walk.enter(&attachments.join(part), prefix, 1)?;
        if !walk.unreadable.is_empty() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let files = walk.files.keys().filter_map(|p| p.strip_prefix(prefix));
        let sealed: io::Result<Vec<Sealed>> = files.map(|p| seal_file(attachments, &format!("{part}/{p}"))).collect();
        Ok(AttachmentSeals(sealed?).below(part))
    }

    /// The paths without the work name `part` they begin with.
    fn below(mut self, part: &str) -> AttachmentSeals {
        for s in &mut self.0 {
            s.path = s.path.strip_prefix(part).unwrap_or_default().to_owned();
        }
        self
    }

    /// The seals once the attachment is called `name`.
    pub fn named(self, name: &str) -> Vec<Sealed> {
        self.0.into_iter().map(|s| Sealed { path: format!("attachments/{name}{}", s.path), ..s }).collect()
    }
}

/// A line to add to the journal.
enum Note {
    Sealed(Sealed),
    Superseded { path: String, by: Option<String> },
    Unreadable(String),
}

/// What the journal says now.
#[derive(Default)]
struct Journal {
    sealed: BTreeMap<String, (Sealed, u64)>,
    superseded: Vec<Superseded>,
    unreadable: BTreeSet<String>,
    /// The last line that took each path back.
    versions: BTreeMap<String, u64>,
    /// The line a journal that was started over begins with: every file's version is at least this.
    start: u64,
    cursor: u64,
    /// A whole line isn't one of ours: nothing in it is relied on.
    damaged: bool,
}

/// A line's `seq`, when it is one of ours.
fn seq_of(line: &[u8]) -> Option<u64> {
    serde_json::from_slice::<Value>(line).ok()?.get("seq")?.as_u64()
}

impl Journal {
    /// Reads `dir`'s journal, empty when there is none. A torn last line isn't there yet.
    fn read(dir: &Path) -> io::Result<Journal> {
        let mut bytes = Vec::new();
        match open_own(dir, JOURNAL) {
            Ok(mut f) => drop(f.read_to_end(&mut bytes)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => return Ok(Journal { damaged: true, ..Journal::default() }),
            Err(e) => return Err(e),
        }
        let mut journal = Journal::default();
        let whole = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        for line in bytes[..whole].split_inclusive(|&b| b == b'\n') {
            if journal.take(line).is_none() {
                return Ok(Journal { damaged: true, ..Journal::default() });
            }
        }
        Ok(journal)
    }

    /// Takes in one line; `None` when it is damaged. A shape only a newer simee knows is passed over.
    fn take(&mut self, line: &[u8]) -> Option<()> {
        let v: Value = serde_json::from_slice(line).ok()?;
        let seq = v.get("seq")?.as_u64().filter(|&s| s > self.cursor)?;
        self.cursor = seq;
        let Some(path) = v.get("path") else {
            self.start = seq;
            return Some(());
        };
        let path = path.as_str()?.to_owned();
        if !valid_relative_path(path.strip_suffix('/').unwrap_or(&path)) {
            return None;
        }
        self.superseded.retain(|s| s.path != path);
        self.unreadable.remove(&path);
        if let Some(by) = v.get("superseded_by") {
            self.sealed.retain(|p, _| *p != path && !(path.ends_with('/') && p.starts_with(&path)));
            self.unreadable.retain(|p| !(path.ends_with('/') && p.starts_with(&path)));
            self.versions.insert(path.clone(), seq);
            self.superseded.push(Superseded { path, by: by.as_str().map(str::to_owned), seq });
        } else if let (Some(bytes), Some(sha256)) = (v.get("bytes"), v.get("sha256")) {
            let sha256 = sha256.as_str().filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))?.to_owned();
            self.sealed.insert(path.clone(), (Sealed { path, bytes: bytes.as_u64()?, sha256 }, seq));
        } else if v.get("unreadable") == Some(&Value::Bool(true)) {
            self.unreadable.insert(path);
        }
        Some(())
    }

    fn version(&self, path: &str) -> u64 {
        self.versions.get(path).copied().unwrap_or(0).max(self.start)
    }

    fn sha_of(&self, path: &str) -> Option<&str> {
        self.sealed.get(path).map(|(s, _)| s.sha256.as_str())
    }
}

/// The lock every line is written under. A recording being deleted loses its manifest before its
/// directory: it is `NotFound`, and gets no new file that would keep it.
pub(super) fn lock_present(dir: &Path) -> io::Result<File> {
    let lock = open_lock(dir, false)?;
    fs::metadata(dir.join(MANIFEST))?;
    Ok(lock)
}

/// Whether a segment of the video was ever sealed: then no transcode may replace the segments. Any line that
/// can be read counts, also in a journal that is damaged elsewhere.
pub(super) fn segments_were_sealed(dir: &Path) -> bool {
    let mut bytes = Vec::new();
    let read = open_own(dir, JOURNAL).and_then(|mut f| f.read_to_end(&mut bytes));
    let sealed = |v: Value| v["path"].as_str().is_some_and(|p| p.starts_with("video/")) && v["sha256"].is_string();
    read.is_ok() && bytes.split(|&b| b == b'\n').filter_map(|line| serde_json::from_slice(line).ok()).any(sealed)
}

/// Starts the journal over. Its first `seq` is past any the old one can have had (each line had more
/// than one byte), so a client that goes on from an old cursor is told of every file again.
fn reset(dir: &Path) -> io::Result<()> {
    let path = dir.join(JOURNAL);
    let old = match open_own(dir, JOURNAL) {
        Ok(mut f) => {
            let mut bytes = Vec::new();
            f.read_to_end(&mut bytes)?;
            bytes
        }
        Err(_) => Vec::new(),
    };
    let last = old.split(|&b| b == b'\n').filter_map(seq_of).max().unwrap_or(0).max(old.len() as u64);
    // By rename: a link in its place is replaced, not written through.
    replace_file(&path, format!("{{\"seq\":{}}}\n", last.saturating_add(1)).as_bytes())
}

/// The `seq` of a journal's last whole line (`None` when that isn't one of ours, 0 in an empty one), and
/// where the next goes.
fn last_line(file: &File) -> io::Result<(Option<u64>, u64)> {
    let end = whole_lines_len(file, file.metadata()?.len())?;
    if end == 0 {
        return Ok((Some(0), 0));
    }
    let start = whole_lines_len(file, end - 1)?;
    let mut line = vec![0; usize::try_from(end - start).unwrap_or(0)];
    file.read_exact_at(&mut line, start)?;
    Ok((seq_of(&line), end))
}

/// Adds `notes` to `dir`'s journal, all of them or none. The caller holds `manifest.lock`.
fn append(dir: &Path, notes: &[Note]) -> io::Result<()> {
    if notes.is_empty() {
        return Ok(());
    }
    let open = || {
        match open_own(dir, JOURNAL) {
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => reset(dir)?,
            _ => {}
        }
        private_file().read(true).write(true).create(true).truncate(false).open(dir.join(JOURNAL))
    };
    let mut file = open()?;
    let (seq, end) = match last_line(&file)? {
        (Some(seq), end) => (seq, end),
        (None, _) => {
            reset(dir)?;
            file = open()?;
            let (seq, end) = last_line(&file)?;
            (seq.ok_or_else(|| io::Error::other("the files journal can't be started over"))?, end)
        }
    };
    let mut text = Vec::new();
    for (note, seq) in notes.iter().zip(seq.saturating_add(1)..) {
        let line = match note {
            Note::Sealed(s) => {
                json!({"seq": seq, "path": s.path, "kind": classify(&s.path), "bytes": s.bytes, "sha256": s.sha256})
            }
            Note::Unreadable(path) => json!({"seq": seq, "path": path, "unreadable": true}),
            Note::Superseded { path, by } => json!({"seq": seq, "path": path, "superseded_by": by}),
        };
        serde_json::to_writer(&mut text, &line)?;
        text.push(b'\n');
    }
    // A torn last line goes first, so ours never ends up behind it.
    file.set_len(end)?;
    file.write_all_at(&text, end).inspect_err(|_| {
        // A full disk took part of it. What stays behind is a torn line at worst.
        let _ = file.set_len(end);
    })
}

/// Takes back what was said of the file at `path` and its index, which are about to be replaced or
/// removed. For a change inside [`RecordingStore::update`], before it touches the file: after a crash
/// in between, the file is only listed again. On an error the file must stay as it is.
pub fn withdraw(dir: &Path, path: &str) -> io::Result<()> {
    let gone = |path: &str| Note::Superseded { path: path.to_owned(), by: None };
    let index = path.strip_suffix(".jsonl").map(|p| gone(&format!("{p}.idx")));
    append(dir, &std::iter::once(gone(path)).chain(index).collect::<Vec<_>>())
}

/// After a manifest was written, under its lock: adds what the change sealed, and seals the manifest
/// again when it had been. `sealed` is `None` when a file of the change couldn't be read: the manifest
/// then stays unsealed for the next [`RecordingStore::settle`]. No failure here is the change's.
pub(super) fn after_update(dir: &Path, m: &Manifest, sealed: Option<Vec<Sealed>>) {
    let Some(sealed) = sealed else { return };
    let mut notes: Vec<Note> = sealed.into_iter().map(Note::Sealed).collect();
    // A running recording's journal isn't read for each of its manifest writes.
    if video_is_final(m)
        && let Ok(journal) = Journal::read(dir)
        && let Some(was) = journal.sha_of(MANIFEST)
        && let Ok(bytes) = fs::read(dir.join(MANIFEST))
    {
        let now = Sealed::of_bytes(MANIFEST, &bytes);
        if now.sha256 != was || !notes.is_empty() {
            notes.push(Note::Sealed(now));
        }
    }
    let _ = append(dir, &notes);
}

impl RecordingStore {
    /// Adds files that are written and won't change to the recording's journal.
    pub fn seal(&self, device: &str, id: &str, sealed: Vec<Sealed>) -> io::Result<()> {
        let dir = self.dir(device, id)?;
        let _lock = lock_present(&dir)?;
        append(&dir, &sealed.into_iter().map(Note::Sealed).collect::<Vec<_>>())
    }

    /// Takes the recording's `seal.lock`, or `None` while another holds it. A take holds it from before
    /// its manifest says it has ended until its last write.
    pub fn hold_seals(&self, device: &str, id: &str) -> io::Result<Option<Unlocking>> {
        let dir = self.dir(device, id)?;
        // Under the lock and with a manifest: a recording being deleted gets no new file.
        let _lock = open_lock(&dir, false)?;
        read_manifest(&dir)?;
        let file = private_file().write(true).create(true).truncate(false).open(dir.join(SEAL_LOCK))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Unlocking(file))),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e),
        }
    }

    /// Seals what a finished recording has left: every file without a line, and the manifest once its
    /// video is final. It reads the files it seals whole, so it isn't for a caller in a hurry. Whether
    /// a recording that says it is live has lost its owner is the caller's to check first.
    pub fn settle(&self, device: &str, id: &str) -> io::Result<Settled> {
        let dir = self.dir(device, id)?;
        loop {
            if read_manifest(&dir)?.state.is_live() {
                return Ok(Settled::Live);
            }
            let Some(lock) = self.hold_seals(device, id)? else { return Ok(Settled::Busy) };
            let Some(pass) = settle_once(&dir)? else { continue };
            drop(lock);
            // Whoever changed something while the lock was held found it taken and went away.
            if pass.still_holds(&dir)? {
                return Ok(Settled::Done);
            }
        }
    }

    /// [`Listing::cursor`] without a listing, from the journal's end: for a caller that only wants to know
    /// whether there is more than it has.
    pub fn files_cursor(&self, device: &str, id: &str) -> io::Result<u64> {
        match open_own(&self.dir(device, id)?, JOURNAL) {
            Ok(file) => Ok(last_line(&file)?.0.unwrap_or(0)),
            // No seal yet, or a link that the next seal replaces.
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidInput) => Ok(0),
            Err(e) => Err(e),
        }
    }

    /// The recording's files as they are now, and what each can be relied on for. It only reads, and
    /// hashes nothing but the manifest: [`Self::settle`] first for a recording that has ended.
    pub fn files(&self, device: &str, id: &str) -> io::Result<Listing> {
        let dir = self.dir(device, id)?;
        // A client's rows are written, and a failed write taken back, under this lock. A copy of a
        // recording may be without one.
        let _lock = match open_lock(&dir, false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            lock => Some(lock?),
        };
        let journal = Journal::read(&dir)?;
        let bytes = fs::read(dir.join(MANIFEST))?;
        let m = Manifest::parse(&bytes)?;
        let mut walk = Walk::of(&dir)?;
        if !m.state.is_live() {
            walk.skip(cut_segments(&dir, &m, &walk, &journal)?);
        }
        let mut files = Vec::new();
        // Whether every file is sealed, and there as its line says.
        let mut whole = describes_video(&m, &walk);
        let mut unreadable = walk.unreadable;
        for (path, (sealed, seq)) in journal.sealed.iter().filter(|(p, _)| *p != MANIFEST && belongs(&m, p)) {
            let Some(kind) = classify(path) else { continue };
            if walk.files.get(path) != Some(&sealed.bytes) {
                whole = false;
                continue;
            }
            let promise = Promise::Sealed { sha256: sealed.sha256.clone(), seq: *seq };
            files.push(Listed { path: path.clone(), kind, bytes: sealed.bytes, promise, version: journal.version(path) });
        }
        for path in walk.files.keys().filter(|p| !journal.sealed.contains_key(*p) && belongs(&m, p)) {
            let Some(kind) = classify(path) else { continue };
            if journal.unreadable.contains(path) {
                unreadable.push(path.clone());
                continue;
            }
            whole = false;
            if let Some((bytes, promise)) = open_part(&dir, path, kind)? {
                files.push(Listed { path: path.clone(), kind, bytes, promise, version: journal.version(path) });
            }
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let now = Sealed::of_bytes(MANIFEST, &bytes);
        let line = journal.sealed.get(MANIFEST).filter(|(s, _)| *s == now && whole && video_is_final(&m));
        let promise = line.map_or(Promise::Provisional, |(_, seq)| Promise::Sealed { sha256: now.sha256, seq: *seq });
        files.push(Listed { path: MANIFEST.into(), kind: Kind::Manifest, bytes: now.bytes, promise, version: 0 });
        // One that is there again isn't gone.
        let mut superseded = journal.superseded;
        superseded.retain(|s| !files.iter().any(|f| f.path == s.path));
        unreadable.sort();
        let (state, cursor, complete, skipped) = (m.state, journal.cursor, line.is_some(), walk.skipped);
        Ok(Listing { state, cursor, complete, files, superseded, skipped, unreadable })
    }

    /// Opens the file that [`Self::files`] lists as `path`; `None` when it lists none, or lists it as not yet
    /// sealed while the recording runs. `path` is only compared with the listing's, and no link is followed.
    pub fn open_listed(&self, device: &str, id: &str, path: &str) -> io::Result<Option<OpenedFile>> {
        self.open_listed_after(device, id, path, &mut || {})
    }

    /// [`Self::open_listed`], with `between` called between a listing and the open it is for.
    fn open_listed_after(&self, device: &str, id: &str, path: &str, between: &mut dyn FnMut()) -> io::Result<Option<OpenedFile>> {
        let find = || -> io::Result<Option<Listed>> {
            match self.files(device, id) {
                Ok(l) => {
                    let offered = |f: &Listed| f.path == path && (!l.state.is_live() || matches!(f.promise, Promise::Sealed { .. }));
                    Ok(l.files.into_iter().find(offered))
                }
                // Deleted.
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        };
        let dir = self.dir(device, id)?;
        let mut listed = find()?;
        for _ in 0..REOPENS {
            let Some(was) = listed else { return Ok(None) };
            between();
            let file = open_own(&dir, &was.path);
            // One that was replaced since is listed as another: a replacement is said in the journal first.
            listed = find()?;
            if !listed.as_ref().is_some_and(|now| now.version == was.version && same_promise(&now.promise, &was.promise)) {
                continue;
            }
            let file = match file {
                Ok(file) => file,
                Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidInput) => continue,
                Err(e) => return Err(e),
            };
            let meta = file.metadata()?;
            let (bytes, tag) = match &was.promise {
                Promise::Sealed { sha256, .. } => (was.bytes, sha256.clone()),
                // The manifest is replaced by a whole one, at any time: this is as long as it is.
                promise => {
                    let whole = *promise == Promise::Provisional && was.kind == Kind::Manifest;
                    let bytes = if whole { meta.len() } else { was.bytes };
                    let at = meta.modified()?.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
                    (bytes, format!("{}-{bytes}-{at}-{}", was.version, meta.ino()))
                }
            };
            if meta.len() < bytes || (matches!(was.promise, Promise::Sealed { .. }) && meta.len() != bytes) {
                continue;
            }
            return Ok(Some(OpenedFile { file, bytes, tag }));
        }
        Ok(None)
    }
}

/// Whether two listings promise the same of a file's bytes; where the promise is in the journal is no part of it.
fn same_promise(a: &Promise, b: &Promise) -> bool {
    match (a, b) {
        (Promise::Sealed { sha256: a, .. }, Promise::Sealed { sha256: b, .. }) => a == b,
        (a, b) => a == b,
    }
}

/// How much of an unsealed file can be copied now, or `None` for one that is only offered sealed: a
/// segment or an attachment has a line as soon as it is whole.
fn open_part(dir: &Path, path: &str, kind: Kind) -> io::Result<Option<(u64, Promise)>> {
    let lines = match kind {
        Kind::Track | Kind::Log | Kind::Index if path.ends_with(".jsonl") => true,
        // The index of a file that may be replaced: read against another one its offsets are wrong, and
        // without it a reader makes its own. A client's track also takes back rows a full disk cut.
        Kind::Index if !path.starts_with("perf/") && !path.starts_with("client/") => false,
        _ => return Ok(None),
    };
    let file = match open_own(dir, path) {
        Ok(file) => file,
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidInput) || is_unreadable(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    let len = file.metadata()?.len();
    // Only whole lines and whole 16-byte index entries: a writer that failed inside one writes it again.
    let bytes = if lines { whole_lines_len(&file, len)? } else { len / 16 * 16 };
    Ok(Some((bytes, if path == PERF { Promise::Provisional } else { Promise::Growing })))
}

/// The segments in `video/` that a full disk or a crash cut short, of a recording that has ended: those without
/// a seal that the index doesn't name or, where it can't say, whose own boxes aren't whole.
fn cut_segments(dir: &Path, m: &Manifest, walk: &Walk, journal: &Journal) -> io::Result<Vec<String>> {
    let segment = |p: &str| {
        let name = p.strip_prefix("video/").unwrap_or("");
        (name.starts_with("seg-") && name.ends_with(".m4s")) || (name.starts_with("init") && name.ends_with(".mp4"))
    };
    let open: Vec<&String> = walk.files.keys().filter(|p| segment(p) && belongs(m, p) && !journal.sealed.contains_key(*p)).collect();
    if open.is_empty() {
        return Ok(Vec::new());
    }
    let (named, says_all) = indexed_segments(dir)?;
    let mut cut = Vec::new();
    for path in open.into_iter().filter(|p| !named.contains(*p)) {
        if says_all || !is_whole(dir, path)? {
            cut.push(path.clone());
        }
    }
    Ok(cut)
}

/// The files that `video/index.jsonl` names, and whether it names all that were written: not when it is
/// missing or has a whole line that can't be read. A torn last line is how a crash leaves it.
fn indexed_segments(dir: &Path) -> io::Result<(BTreeSet<String>, bool)> {
    let mut text = Vec::new();
    match open_own(dir, "video/index.jsonl").and_then(|mut f| f.read_to_end(&mut text)) {
        Ok(_) => {}
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidInput) || is_unreadable(&e) => {
            return Ok((BTreeSet::new(), false));
        }
        Err(e) => return Err(e),
    }
    // It is made after this one.
    let (mut named, mut says_all) = (BTreeSet::from(["video/init.mp4".to_owned()]), true);
    for line in text.split_inclusive(|&b| b == b'\n') {
        let v: Value = serde_json::from_slice(line).unwrap_or_default();
        match v["seq"].as_u64() {
            Some(seq) => {
                named.insert(format!("video/seg-{seq:06}.m4s"));
                named.extend(v["init"].as_str().map(|init| format!("video/{init}")));
            }
            None => says_all &= !line.ends_with(b"\n"),
        }
    }
    Ok((named, says_all))
}

/// Whether the boxes of the segment at `path` end where the file does, the last with what the file is for.
/// One that can't be read isn't called cut: the seal says what is wrong with it.
fn is_whole(dir: &Path, path: &str) -> io::Result<bool> {
    let read = || -> io::Result<bool> {
        let file = open_own(dir, path)?;
        let len = file.metadata()?.len();
        let (mut at, mut last) = (0, [0; 4]);
        while at < len {
            let (mut size, mut large) = ([0; 4], [0; 8]);
            file.read_exact_at(&mut size, at)?;
            file.read_exact_at(&mut last, at + 4)?;
            let (size, least) = match u32::from_be_bytes(size) {
                0 => (len - at, 8),
                1 => {
                    file.read_exact_at(&mut large, at + 8)?;
                    (u64::from_be_bytes(large), 16)
                }
                size => (u64::from(size), 8),
            };
            if size < least || size > len - at {
                return Ok(false);
            }
            at += size;
        }
        Ok(&last == if path.ends_with(".m4s") { b"mdat" } else { b"moov" })
    };
    match read() {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidInput) || is_unreadable(&e) => Ok(true),
        whole => whole,
    }
}

/// Adds the lines of files that were read without the lock, but not of one taken back ([`withdraw`])
/// since `seen` was read: whether there was none such.
fn note_read(dir: &Path, seen: &Journal, mut sealed: Vec<Sealed>) -> io::Result<bool> {
    let _lock = lock_present(dir)?;
    let now = Journal::read(dir)?;
    let read = sealed.len();
    sealed.retain(|s| now.version(&s.path) == seen.version(&s.path));
    let all = sealed.len() == read;
    append(dir, &sealed.into_iter().map(Note::Sealed).collect::<Vec<_>>())?;
    Ok(all)
}

/// What a pass of [`RecordingStore::settle`] went by.
struct Pass {
    manifest: Vec<u8>,
    journal: Journal,
}

impl Pass {
    /// Whether the manifest is the same and no file was taken back since. A file replaced by one with as
    /// many rows leaves the manifest as it was.
    fn still_holds(&self, dir: &Path) -> io::Result<bool> {
        let _lock = lock_present(dir)?;
        let now = Journal::read(dir)?;
        let same = (now.start, &now.versions) == (self.journal.start, &self.journal.versions);
        Ok(same && fs::read(dir.join(MANIFEST))? == self.manifest)
    }
}

/// One pass of [`RecordingStore::settle`], the seal lock held, or `None` when the recording changed
/// meanwhile and it is to be done again.
fn settle_once(dir: &Path) -> io::Result<Option<Pass>> {
    let note = |notes: &[Note]| -> io::Result<()> {
        let _lock = lock_present(dir)?;
        append(dir, notes)
    };
    // Until the files are hashed: a replacement is before this look or after it, and then `note_read` sees it.
    let lock = lock_present(dir)?;
    let seen = fs::read(dir.join(MANIFEST))?;
    let m = Manifest::parse(&seen)?;
    if m.state.is_live() {
        return Ok(None);
    }
    let mut journal = Journal::read(dir)?;
    if journal.damaged {
        reset(dir)?;
        journal = Journal::read(dir)?;
    }
    let mut walk = Walk::of(dir)?;
    walk.skip(cut_segments(dir, &m, &walk, &journal)?);
    let mut gone = Vec::new();
    if audio_is_superseded(&m) && journal.sealed.keys().any(|p| p.starts_with("audio/")) {
        gone.push(Note::Superseded { path: "audio/".into(), by: Some(WEBM.into()) });
    }
    let missing = journal.sealed.keys().filter(|p| belongs(&m, p) && !walk.files.contains_key(*p));
    // One that isn't what its line says isn't what was copied either.
    let other = journal
        .sealed
        .iter()
        .filter(|(p, (s, _))| *p != MANIFEST && belongs(&m, p) && walk.files.get(*p).is_some_and(|size| *size != s.bytes));
    gone.extend(missing.chain(other.map(|(p, _)| p)).map(|p| Note::Superseded { path: p.clone(), by: None }));
    append(dir, &gone)?;
    let left: Vec<&String> = walk
        .files
        .iter()
        .filter(|(p, size)| *p != MANIFEST && belongs(&m, p) && journal.sealed.get(*p).is_none_or(|(s, _)| s.bytes != **size))
        .map(|(p, _)| p)
        .collect();
    let manifest_was = journal.sha_of(MANIFEST).map(str::to_owned);
    if !gone.is_empty() {
        journal = Journal::read(dir)?;
    }
    drop(lock);
    let mut changed = !gone.is_empty();
    for batch in left.chunks(BATCH) {
        let mut sealed = Vec::new();
        let mut failed = None;
        for path in batch {
            match seal_file(dir, path) {
                Ok(s) => sealed.push(s),
                // Removed meanwhile (`audio/` by a transcode): the manifest says so, or it is gone.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) if is_unreadable(&e) => {
                    if !journal.unreadable.contains(*path) {
                        note(&[Note::Unreadable((*path).clone())])?;
                        changed = true;
                    }
                }
                Err(e) => failed = Some(e),
            }
        }
        changed |= !sealed.is_empty();
        let all = note_read(dir, &journal, sealed)?;
        // The manifest isn't sealed over a file that couldn't be read.
        if let Some(e) = failed {
            return Err(e);
        }
        if !all {
            return Ok(None);
        }
    }
    if video_is_final(&m) {
        let _lock = lock_present(dir)?;
        let now = Sealed::of_bytes(MANIFEST, &seen);
        // Changed since: the caller comes again.
        if fs::read(dir.join(MANIFEST))? == seen && (changed || manifest_was.as_deref() != Some(now.sha256.as_str())) {
            append(dir, &[Note::Sealed(now)])?;
        }
    }
    Ok(Some(Pass { manifest: seen, journal }))
}

#[cfg(test)]
mod tests;
