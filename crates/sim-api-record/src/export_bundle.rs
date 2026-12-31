//! `recording_export {format: "bundle"}` (#1051; design: docs/design/record-playback.md, section 8):
//! a new, redacted copy of a recording as one ustar archive ([`sim_recording::recording::tar`]), never
//! an edit of the recording.
//!
//! The archive holds `<id>/manifest.json`, the tracks and the video, under the recording's id:
//! - the tracks (`events.jsonl`, each `logs/<source>.jsonl`, `network/flows.jsonl`,
//!   `perf/samples.jsonl`, `device_state.jsonl`), their rows bounded by `range` and redacted by the rules
//!   `recording_events` applies, `t` first as the track files keep it (no `.idx`: a reader
//!   rebuilds one);
//! - the video as it is (`video.webm`, or `video/`'s segments and index), whatever the range:
//!   pixels can't be redacted, so `video_unredacted` is always in the answer's `warnings`;
//! - the sound the same way: in the WebM, or `audio/`'s PCM when the WebM hasn't got it
//!   (`audio_unredacted` in `warnings`);
//! - attachments only with `reveal` (a heap dump or a trace can't be redacted);
//! - without `reveal`, no home directory: the host's, or any `/Users/<name>` or `/home/<name>`,
//!   in any row or the manifest, is `~` (#4189).
//!
//! The manifest says `redaction: {state: "redacted", rules, tracks}` (or `raw` with `reveal`) and
//! counts the rows the bundle holds. **The two agree** (#6294): each file the manifest names is in the
//! archive, and each file of the recording that isn't is in `redaction.omitted`, with why in
//! `redaction.omitted_why` ([`LeftOut`]); only `.idx` files and simee's own work files go unsaid.
//! The file is written beside `path` and renamed over it when whole: a failed or canceled export
//! leaves nothing at `path`.

use std::collections::BTreeSet;
use std::fs::File;
use std::io;
use std::path::Path;

use serde_json::{Value, json};
use sim_core::redact;
use sim_recording::recording::device_state::{self, DeviceStates};
#[cfg(not(unix))]
use sim_recording::recording::tar;
use sim_recording::recording::tar::Builder;
use sim_recording::recording::{Manifest, Video, VideoState};

use super::attach::MAX_DEPTH;
#[cfg(not(unix))]
use super::attach::open_plain;
use super::export::{Job, Report, max_rows, overlapping, read_rows};
use super::read::{inside, redact_flow_row};
use super::take::splice;

/// Why a file of the recording isn't in the bundle: the words of `redaction.omitted_why`, which
/// docs/recording-format.md ("The bundle") explains.
mod why {
    /// An attachment, without `reveal`.
    pub(super) const NOT_REDACTABLE: &str = "not_redactable";
    /// Part of an attachment that is a link, a pipe, or too long a name or too big a file for the archive.
    pub(super) const NOT_STORABLE: &str = "not_storable";
    /// The bundle has the same video or sound in its other form.
    pub(super) const DUPLICATE: &str = "duplicate";
    /// A track that the bundle of this simee doesn't carry yet.
    pub(super) const UNSUPPORTED: &str = "unsupported";
    /// Nothing in the manifest that this simee knows names it.
    pub(super) const UNKNOWN: &str = "unknown";
    /// The recording's manifest names it, but the recording hasn't got it either.
    pub(super) const MISSING: &str = "missing";
}

/// The manifest's name for [`LeftOut`]'s reasons, beside `redaction.omitted`.
const OMITTED_WHY: &str = "omitted_why";

/// What of the recording isn't in the bundle, each path once, with why ([`why`]). A directory
/// stands for all that is in it.
#[derive(Clone, Default)]
struct LeftOut(Vec<(String, &'static str)>);

impl LeftOut {
    fn add(&mut self, path: impl Into<String>, why: &'static str) {
        let path = path.into();
        if !self.0.iter().any(|(p, _)| *p == path) {
            self.0.push((path, why));
        }
    }

    /// Adds `path`, which the manifest names, as `why`, or as missing if the recording hasn't got it.
    fn add_named(&mut self, dir: &Path, path: &str, why: &'static str) {
        let there = inside(dir, path).is_ok_and(|p| p.symlink_metadata().is_ok());
        self.add(path, if there { why } else { why::MISSING });
    }

    fn paths(&self) -> Vec<String> {
        self.0.iter().map(|(p, _)| p.clone()).collect()
    }

    fn reasons(&self) -> Value {
        self.0.iter().map(|(p, w)| (p.clone(), json!(w))).collect::<serde_json::Map<_, _>>().into()
    }
}

/// One track's rows, ready to write.
struct Track {
    /// Its path in the recording and in the bundle.
    file: String,
    lines: Vec<u8>,
    rows: u64,
}

/// A row as a track line: `t` (and a flow's `end`) first, then the rest of its fields.
fn line(row: &Value) -> Option<String> {
    let mut fields = row.as_object()?.clone();
    let t = fields.remove("t")?;
    let mut head = format!("{{\"t\":{t}");
    if let Some(end) = fields.remove("end") {
        head.push_str(&format!(",\"end\":{end}"));
    }
    splice(&head, &Value::Object(fields)).ok()
}

/// `row` with the host's home (and any other user's) out of its strings (#4189): every track, the
/// ones with no rules of their own included.
fn home_masked(mut row: Value) -> Value {
    redact::mask_home_in(&mut row, redact::Home::host());
    row
}

/// The rows of `file` in the job's range, through `redact` (or as recorded with `reveal`).
fn track(job: &Job<'_>, file: &str, redact: Option<fn(&Value) -> Value>, warnings: &mut Vec<String>) -> Result<Option<Track>, String> {
    let path = inside(job.dir, file)?;
    if !path.is_file() {
        return Ok(None);
    }
    let (rows, truncated, _) = read_rows(&path, max_rows(), overlapping(job.range))?;
    if truncated {
        warnings.push(format!("truncated:{file}: only the first {} rows of the range are in the bundle", max_rows()));
    }
    let mut lines = Vec::new();
    let mut count = 0;
    for row in &rows {
        let row = match redact {
            _ if job.reveal => row.clone(),
            Some(r) => home_masked(r(row)),
            None => home_masked(row.clone()),
        };
        if let Some(l) = line(&row) {
            lines.extend_from_slice(l.as_bytes());
            lines.push(b'\n');
            count += 1;
        }
    }
    Ok(Some(Track { file: file.to_owned(), lines, rows: count }))
}

/// How the device was held in the job's range. A row holds until the next, so the last one from
/// before the range is in it: without it the range would begin with nothing known.
fn held(job: &Job<'_>, warnings: &mut Vec<String>) -> Result<Option<Track>, String> {
    let from = job.range.map_or(i64::MIN, |(from, _)| from);
    let path = inside(job.dir, device_state::FILE)?;
    if !path.is_file() {
        return Ok(None);
    }
    let first = DeviceStates::read(&path)
        .map_err(|e| format!("{}: {e}", device_state::FILE))?
        .rows()
        .iter()
        .map(|r| r.t)
        .take_while(|t| *t <= from)
        .last();
    let range = job.range.map(|(from, to)| (first.unwrap_or(from), to));
    track(&Job { range, ..*job }, device_state::FILE, None, warnings)
}

const WEBM: &str = "video.webm";

/// Whether `name` is a file that isn't part of a recording: simee's own work and lock files, and a
/// track's index, which a reader makes for itself.
fn is_own(name: &str) -> bool {
    name.starts_with('.') || [".idx", ".lock", ".part", ".tmp"].iter().any(|end| name.ends_with(end))
}

/// The files of `video/` or `audio/`, by their paths in the recording.
fn files_of(dir: &Path, sub: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir.join(sub)) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !is_own(n))
        .map(|n| format!("{sub}/{n}"))
        .collect();
    names.sort();
    names
}

/// The video's and the sound's files, as they are: one form of the video, and `audio/` unless the
/// WebM has the sound. The form is the one `m` (the bundle's manifest) says, or the other when that
/// one is gone; `m` then says the one taken. With neither, `m` says there is none.
fn media_files(dir: &Path, m: &mut Manifest, left: &mut LeftOut) -> Vec<String> {
    let (segments, pcm) = (files_of(dir, "video"), files_of(dir, "audio"));
    let webm = dir.join(WEBM).metadata().ok().filter(std::fs::Metadata::is_file).map(|m| m.len());
    let said = m.video.as_ref().map(|v| v.state == VideoState::Webm);
    let take_webm = webm.is_some() && (said == Some(true) || segments.is_empty());
    let mut files = match (take_webm, segments.is_empty()) {
        (true, true) => vec![WEBM.to_owned()],
        (true, false) => {
            left.add("video", why::DUPLICATE);
            vec![WEBM.to_owned()]
        }
        (false, _) => {
            if webm.is_some() {
                left.add(WEBM, why::DUPLICATE);
            }
            segments
        }
    };
    if said.is_some() && files.is_empty() {
        m.video = None;
        left.add("video", why::MISSING);
    }
    if let Some(v) = m.video.as_mut().filter(|_| said != Some(take_webm)) {
        *v = if take_webm {
            Video { state: VideoState::Webm, codec: "vp9".into(), file: Some(WEBM.into()), bytes: webm.unwrap_or(0), ..v.clone() }
        } else {
            let bytes = files.iter().filter_map(|f| dir.join(f).metadata().ok()).map(|m| m.len()).sum();
            Video { state: VideoState::Segments, codec: "h264".into(), file: None, bytes, ..v.clone() }
        };
    }
    match m.audio.as_mut() {
        Some(a) if a.state == VideoState::Webm && take_webm => {
            if !pcm.is_empty() {
                left.add("audio", why::DUPLICATE);
            }
        }
        Some(_) if pcm.is_empty() => {
            m.audio = None;
            left.add("audio", why::MISSING);
        }
        a => {
            // A take that was cut off has its sound here and no word of it in the manifest.
            if let Some(a) = a.filter(|a| a.state == VideoState::Webm) {
                (a.state, a.codec) = (VideoState::Segments, "pcm".into());
            }
            files.extend(pcm);
        }
    }
    files
}

/// [`media_files`] with the manifest as it is on disk now: a transcode may have ended since the job
/// read it. The manifest is read again after the listing, which counts only if no commit came between.
fn media_now(dir: &Path, m: &mut Manifest, left: &mut LeftOut) -> Vec<String> {
    let read = || std::fs::read(dir.join("manifest.json")).ok().and_then(|b| Manifest::parse(&b).ok());
    let mut now = read();
    let mut attempt = 1;
    loop {
        let (mut listed, mut without) = (m.clone(), left.clone());
        if let Some(now) = &now {
            (listed.video, listed.audio, listed.warnings) = (now.video.clone(), now.audio.clone(), now.warnings.clone());
        }
        let files = media_files(dir, &mut listed, &mut without);
        let after = read();
        if attempt == MEDIA_ATTEMPTS || after == now {
            (*m, *left) = (listed, without);
            return files;
        }
        (now, attempt) = (after, attempt + 1);
    }
}

/// Adds to `left` whatever is in the recording and not in `known` (paths in the bundle, or already
/// said to be left out), so that nothing goes unsaid.
fn add_rest(dir: &Path, rel: &str, known: &BTreeSet<String>, left: &mut LeftOut) {
    let Ok(entries) = std::fs::read_dir(dir.join(rel)) else { return };
    let mut names: Vec<_> = entries.flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e.file_type())).collect();
    names.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, kind) in names.into_iter().filter(|(n, _)| !is_own(n)) {
        let path = if rel.is_empty() { name } else { format!("{rel}/{name}") };
        let inside = format!("{path}/");
        if known.contains(&path) {
            continue;
        }
        if !kind.is_ok_and(|k| k.is_dir()) {
            left.add(path, why::UNKNOWN);
        } else if known.range(inside.clone()..).next().is_some_and(|k| k.starts_with(&inside)) {
            add_rest(dir, &path, known, left);
        } else if std::fs::read_dir(dir.join(&path)).is_ok_and(|mut d| d.next().is_some()) {
            left.add(path, why::UNKNOWN);
        }
    }
}

/// Takes the tracks that the bundle doesn't carry out of its manifest, and names their files.
/// (#6296 gives client tracks rules of their own: they then go with the tracks of [`write_bundle`].)
fn leave_tracks(dir: &Path, m: &mut Manifest, left: &mut LeftOut) {
    for t in std::mem::take(&mut m.tracks.client) {
        left.add_named(dir, &t.file, why::UNSUPPORTED);
    }
    // A newer simee's: an object with a `file`, or a list of them.
    m.tracks.extra.retain(|_, v| {
        let tracks = v.as_array().map_or(std::slice::from_ref(&*v), Vec::as_slice);
        let files: Vec<&str> = tracks.iter().filter_map(|t| t.get("file")?.as_str()).collect();
        for file in &files {
            left.add_named(dir, file, why::UNKNOWN);
        }
        files.is_empty()
    });
}

/// Sets each track's count to the rows the bundle has, and takes out a track whose file the
/// recording hasn't got.
fn count_tracks(m: &mut Manifest, tracks: &[Track], left: &mut LeftOut) {
    let mut rows_of = |file: &str| {
        let rows = tracks.iter().find(|t| t.file == file).map(|t| t.rows);
        if rows.is_none() {
            left.add(file, why::MISSING);
        }
        rows
    };
    m.tracks.events = m.tracks.events.take().and_then(|mut t| {
        t.count = rows_of(EVENTS)?;
        Some(t)
    });
    m.tracks.logs.retain_mut(|t| match rows_of(&t.file) {
        Some(n) => {
            t.count = n;
            true
        }
        None => false,
    });
    m.tracks.network = m.tracks.network.take().and_then(|mut t| {
        t.count = rows_of(FLOWS)?;
        Some(t)
    });
    m.tracks.device_state = m.tracks.device_state.take().and_then(|mut t| {
        t.count = rows_of(device_state::FILE)?;
        Some(t)
    });
    m.tracks.perf = m.tracks.perf.take().filter(|_| rows_of(SAMPLES).is_some());
}

/// One entry of an attachment's tree, named relative to the recording. A file carries the
/// `(dev, ino)` the walk saw: the write opens that file and nothing else.
enum Item {
    Dir(String),
    File(String, (u64, u64)),
}

/// What an attachment adds to the archive: itself if a file, else its tree, directories first.
/// Nothing is followed: a symlink (or pipe, device or socket), a name too long for ustar, a file
/// too big for it and a tree nested past [`MAX_DEPTH`] are skipped and named in `skipped`. On
/// unix the tree is read through directory handles opened `O_NOFOLLOW` one name at a time
/// (`at`), so a directory swapped for a link while it is read is skipped, not followed.
fn attachment_items(dir: &Path, top: &str, name: &str, items: &mut Vec<Item>, skipped: &mut Vec<String>) -> Result<(), String> {
    #[cfg(unix)]
    {
        inside(dir, name)?;
        at::attachment_items(dir, top, name, items, skipped)
    }
    #[cfg(not(unix))]
    {
        use sim_core::hostfs::MetadataExt as _;
        let path = inside(dir, name)?;
        // The attachment's own path is simee's: a missing one fails, naming it.
        let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("{name}: {e}"))?;
        if meta.is_dir() {
            if !tar::fits(&format!("{top}/{name}")) {
                skipped.push(name.to_owned());
                return Ok(());
            }
            items.push(Item::Dir(name.to_owned()));
            walk(&path, top, name, 1, items, skipped).map_err(|e| format!("{name}: {e}"))
        } else if meta.is_file() && meta.len() <= tar::MAX_SIZE && tar::fits(&format!("{top}/{name}")) {
            items.push(Item::File(name.to_owned(), (meta.dev(), meta.ino())));
            Ok(())
        } else {
            skipped.push(name.to_owned());
            Ok(())
        }
    }
}

#[cfg(not(unix))]
fn walk(path: &Path, top: &str, name: &str, depth: usize, items: &mut Vec<Item>, skipped: &mut Vec<String>) -> io::Result<()> {
    use sim_core::hostfs::MetadataExt as _;
    if depth > MAX_DEPTH {
        skipped.push(format!("{name}/…"));
        return Ok(());
    }
    let mut entries: Vec<_> = std::fs::read_dir(path)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let Ok(leaf) = e.file_name().into_string() else {
            skipped.push(format!("{name}/{}", e.file_name().to_string_lossy()));
            continue;
        };
        let rel = format!("{name}/{leaf}");
        // `file_type` and `metadata` here are the entry's own (lstat): a link is neither.
        let kind = e.file_type()?;
        if !tar::fits(&format!("{top}/{rel}")) {
            skipped.push(rel);
        } else if kind.is_dir() {
            items.push(Item::Dir(rel.clone()));
            walk(&e.path(), top, &rel, depth + 1, items, skipped)?;
        } else if kind.is_file()
            && let meta = e.metadata()?
            && meta.len() <= tar::MAX_SIZE
        {
            items.push(Item::File(rel, (meta.dev(), meta.ino())));
        } else {
            skipped.push(rel);
        }
    }
    Ok(())
}

/// An attachment file opened for the archive, with its size. On unix every directory on the way
/// from the recording is opened `O_NOFOLLOW|O_DIRECTORY` relative to the one before, and the file
/// `O_NOFOLLOW|O_NONBLOCK` relative to its directory, then checked to be the regular file the walk
/// saw: a part swapped for a link since fails the export instead of reading outside the tree.
fn open_item(recording: &Path, name: &str, id: (u64, u64)) -> io::Result<(File, u64)> {
    #[cfg(unix)]
    return at::open_file(recording, name, id);
    #[cfg(not(unix))]
    {
        // No inode on Windows to compare: `open_plain`'s checks, as before #1775.
        let _ = id;
        let path = inside(recording, name).map_err(io::Error::other)?;
        open_plain(&path).map_err(io::Error::other)
    }
}

/// Attachment trees read relative to opened directory handles (#1775).
#[cfg(unix)]
mod at {
    use std::fs::File;
    use std::io;
    use std::os::fd::OwnedFd;
    use std::path::Path;

    use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, Stat, fstat, openat, statat};
    use sim_recording::recording::tar;

    use super::{Item, MAX_DEPTH};

    const DIR: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);
    const FILE: OFlags = OFlags::RDONLY.union(OFlags::NOFOLLOW).union(OFlags::NONBLOCK).union(OFlags::CLOEXEC);

    fn id(st: &Stat) -> (u64, u64) {
        #[allow(clippy::unnecessary_cast, clippy::useless_conversion)]
        (st.st_dev as u64, st.st_ino as u64)
    }

    fn kind(st: &Stat) -> FileType {
        FileType::from_raw_mode(st.st_mode as _)
    }

    /// The recording's directory itself: simee's own path, opened as it is.
    fn recording(dir: &Path) -> io::Result<OwnedFd> {
        Ok(rustix::fs::open(dir, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?)
    }

    /// The directory at `parts` below `fd`, each part opened without following a link.
    fn descend<'a>(mut fd: OwnedFd, parts: impl Iterator<Item = &'a str>) -> io::Result<OwnedFd> {
        for part in parts {
            fd = openat(&fd, part, DIR, Mode::empty())?;
        }
        Ok(fd)
    }

    /// Splits a relative name into its parent directories and its leaf.
    fn split(name: &str) -> io::Result<(Vec<&str>, &str)> {
        let mut parts: Vec<&str> = name.split('/').collect();
        let leaf = parts.pop().filter(|l| !l.is_empty()).ok_or_else(|| io::Error::other(format!("`{name}` has no file name")))?;
        Ok((parts, leaf))
    }

    pub(super) fn attachment_items(
        dir: &Path,
        top: &str,
        name: &str,
        items: &mut Vec<Item>,
        skipped: &mut Vec<String>,
    ) -> Result<(), String> {
        let fail = |e: io::Error| format!("{name}: {e}");
        let (parents, leaf) = split(name).map_err(fail)?;
        // The attachment's own path is simee's: a missing one fails, naming it.
        let parent = descend(recording(dir).map_err(fail)?, parents.into_iter()).map_err(fail)?;
        let st = statat(&parent, leaf, AtFlags::SYMLINK_NOFOLLOW).map_err(|e| fail(e.into()))?;
        let fits = tar::fits(&format!("{top}/{name}"));
        match kind(&st) {
            FileType::Directory if fits => {
                let fd = match openat(&parent, leaf, DIR, Mode::empty()) {
                    Ok(fd) if fstat(&fd).is_ok_and(|now| id(&now) == id(&st)) => fd,
                    // Swapped for a link (or another directory) since the stat: not followed.
                    Ok(_) | Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) => {
                        skipped.push(name.to_owned());
                        return Ok(());
                    }
                    Err(e) => return Err(fail(e.into())),
                };
                items.push(Item::Dir(name.to_owned()));
                walk(fd, top, name, 1, items, skipped).map_err(fail)
            }
            FileType::RegularFile if fits && (st.st_size as u64) <= tar::MAX_SIZE => {
                items.push(Item::File(name.to_owned(), id(&st)));
                Ok(())
            }
            _ => {
                skipped.push(name.to_owned());
                Ok(())
            }
        }
    }

    fn walk(fd: OwnedFd, top: &str, name: &str, depth: usize, items: &mut Vec<Item>, skipped: &mut Vec<String>) -> io::Result<()> {
        if depth > MAX_DEPTH {
            skipped.push(format!("{name}/…"));
            return Ok(());
        }
        let mut leaves = Vec::new();
        for entry in Dir::read_from(&fd)? {
            let entry = entry?;
            let leaf = entry.file_name().to_bytes();
            if leaf != b"." && leaf != b".." {
                leaves.push(leaf.to_vec());
            }
        }
        leaves.sort();
        for leaf in leaves {
            let Ok(leaf) = String::from_utf8(leaf.clone()) else {
                skipped.push(format!("{name}/{}", String::from_utf8_lossy(&leaf)));
                continue;
            };
            let rel = format!("{name}/{leaf}");
            if !tar::fits(&format!("{top}/{rel}")) {
                skipped.push(rel);
                continue;
            }
            // The entry's own stat, relative to this directory's handle: a link is neither kind.
            let st = match statat(&fd, leaf.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
                Ok(st) => st,
                // Gone since the listing: nothing to bundle.
                Err(rustix::io::Errno::NOENT) => {
                    skipped.push(rel);
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            match kind(&st) {
                FileType::Directory => {
                    let sub = match openat(&fd, leaf.as_str(), DIR, Mode::empty()) {
                        Ok(sub) if fstat(&sub).is_ok_and(|now| id(&now) == id(&st)) => sub,
                        // Swapped for a link, or replaced, between the stat and the open.
                        Ok(_) | Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR | rustix::io::Errno::NOENT) => {
                            skipped.push(rel);
                            continue;
                        }
                        Err(e) => return Err(e.into()),
                    };
                    items.push(Item::Dir(rel.clone()));
                    walk(sub, top, &rel, depth + 1, items, skipped)?;
                }
                FileType::RegularFile if (st.st_size as u64) <= tar::MAX_SIZE => items.push(Item::File(rel, id(&st))),
                _ => skipped.push(rel),
            }
        }
        Ok(())
    }

    /// The attachment file `name` (relative to the recording at `dir`), opened through its
    /// directories without following a link and checked to be the file the walk saw (`seen`).
    pub(super) fn open_file(dir: &Path, name: &str, seen: (u64, u64)) -> io::Result<(File, u64)> {
        let named = |why: &str| io::Error::other(format!("{name}: {why}"));
        let (parents, leaf) = split(name)?;
        let parent = descend(recording(dir)?, parents.into_iter()).map_err(|e| match e.raw_os_error() {
            Some(c) if c == rustix::io::Errno::LOOP.raw_os_error() || c == rustix::io::Errno::NOTDIR.raw_os_error() => {
                named("a directory on its path became a link or a file after it was read; nothing is followed")
            }
            _ => named(&e.to_string()),
        })?;
        let fd = openat(&parent, leaf, FILE, Mode::empty()).map_err(|e| match e {
            rustix::io::Errno::LOOP => named("became a link after it was read; nothing is followed"),
            e => named(&io::Error::from(e).to_string()),
        })?;
        let st = fstat(&fd)?;
        if kind(&st) != FileType::RegularFile || id(&st) != seen {
            return Err(named("isn't the regular file the export listed: it was replaced after it was read"));
        }
        Ok((File::from(fd), st.st_size as u64))
    }
}

/// Test seam: runs after the video and the sound are listed, for the recording at the path (a transcode's commit).
#[cfg(test)]
type ListHook = (std::path::PathBuf, Box<dyn FnMut(usize) + Send>);
#[cfg(test)]
pub(super) static AFTER_LIST: std::sync::Mutex<Option<ListHook>> = std::sync::Mutex::new(None);

/// How many times the video and the sound are listed before a file a transcode's commit moved fails the export.
const MEDIA_ATTEMPTS: usize = 3;

const EVENTS: &str = "events.jsonl";
const FLOWS: &str = "network/flows.jsonl";
const SAMPLES: &str = "perf/samples.jsonl";

fn canceled() -> io::Error {
    io::Error::other("canceled: recording_export was canceled")
}

pub(super) fn write_bundle(job: &Job<'_>) -> Result<Report, String> {
    let m = job.manifest;
    let mut warnings = vec!["video_unredacted".to_owned()];
    let event_redact: fn(&Value) -> Value = redact::redact_event_row;
    let log_redact: fn(&Value) -> Value = redact::redact_log_row;
    let flow_redact: fn(&Value) -> Value = redact_flow_row;
    let mut tracks = Vec::new();
    let mut touched = Vec::new();
    if let Some(t) = track(job, EVENTS, Some(event_redact), &mut warnings)? {
        touched.push("events");
        tracks.push(t);
    }
    for log in &m.tracks.logs {
        if let Some(t) = track(job, &log.file, Some(log_redact), &mut warnings)? {
            if !touched.contains(&"logs") {
                touched.push("logs");
            }
            tracks.push(t);
        }
    }
    if let Some(t) = track(job, FLOWS, Some(flow_redact), &mut warnings)? {
        touched.push("network");
        tracks.push(t);
    } else if m.tracks.network.as_ref().is_some_and(|t| t.dropped > 0) {
        // Every flow was lost on its way here, so no file was made: the manifest's `dropped` says so.
        tracks.push(Track { file: FLOWS.into(), lines: Vec::new(), rows: 0 });
    }
    if let Some(t) = track(job, SAMPLES, None, &mut warnings)? {
        tracks.push(t);
    }
    if let Some(t) = held(job, &mut warnings)? {
        tracks.push(t);
    }

    let top = &m.id;
    let mut items = Vec::new();
    let mut skipped = Vec::new();
    if job.reveal {
        for a in &m.attachments {
            attachment_items(job.dir, top, &a.path, &mut items, &mut skipped)?;
        }
    }

    // The bundle's manifest: the recording's, saying what was redacted and what isn't here.
    let mut copy = m.clone();
    let mut left = LeftOut::default();
    if job.reveal {
        copy.attachments.retain(|a| !skipped.contains(&a.path));
    } else {
        copy.attachments.clear();
        copy.redaction.state = "redacted".into();
        copy.redaction.rules = redact::RULES;
        copy.redaction.tracks = touched.iter().map(|t| (*t).to_owned()).collect();
        for a in &m.attachments {
            left.add_named(job.dir, &a.path, why::NOT_REDACTABLE);
        }
        if !m.attachments.is_empty() {
            let n = m.attachments.len();
            warnings.push(format!("attachments_omitted: {n} attachment(s) can't be redacted; `reveal: true` includes them"));
        }
    }
    leave_tracks(job.dir, &mut copy, &mut left);
    for path in skipped {
        left.add(path, why::NOT_STORABLE);
    }
    count_tracks(&mut copy, &tracks, &mut left);
    let mut known: BTreeSet<String> = tracks.iter().map(|t| t.file.clone()).chain(["manifest.json".to_owned()]).collect();
    known.extend(m.attachments.iter().map(|a| a.path.clone()));

    let mtime = super::wall_ns() / 1_000_000_000;
    let mut attempt = 0;
    let (bytes, entries, omitted) = loop {
        // The video and the sound are listed, and each file opened as its turn comes (a recording
        // holds hundreds of segments: no more than one is open). A transcode's commit may move them
        // between: then the write starts over on a fresh listing, the output not yet renamed into
        // place.
        let (mut copy, mut left) = (copy.clone(), left.clone());
        let media = media_now(job.dir, &mut copy, &mut left);
        let known = known.iter().cloned().chain(media.iter().cloned()).chain(left.paths()).collect();
        add_rest(job.dir, "", &known, &mut left);
        copy.redaction.omitted = left.paths();
        if !left.0.is_empty() {
            copy.redaction.extra.insert(OMITTED_WHY.into(), left.reasons());
        }
        let has_sound = copy.audio.is_some() || media.iter().any(|f| f.starts_with("audio/"));
        let mut manifest = serde_json::to_value(&copy).map_err(|e| format!("manifest: {e}"))?;
        if !job.reveal {
            // Warnings name files; a device's name or a label may be a path.
            redact::mask_home_in(&mut manifest, redact::Home::host());
        }
        let manifest = serde_json::to_vec_pretty(&manifest).map_err(|e| format!("manifest: {e}"))?;
        #[cfg(test)]
        if let Some((dir, hook)) = AFTER_LIST.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_mut()
            && dir == job.dir
        {
            hook(attempt);
        }
        let media_gone = std::cell::Cell::new(false);
        let mut entries = 0u64;
        let written = sim_api_core::owner_files::write_file_owner_only(job.out, job.replace, |w| {
            let mut tar = Builder::new(&mut *w);
            tar.append_bytes(&format!("{top}/manifest.json"), mtime, &manifest)?;
            entries += 1;
            for t in &tracks {
                if crate::progress::call_canceled() {
                    return Err(canceled());
                }
                tar.append_bytes(&format!("{top}/{}", t.file), mtime, &t.lines)?;
                entries += 1;
            }
            let mut between = || if crate::progress::call_canceled() { Err(canceled()) } else { Ok(()) };
            for name in &media {
                let path = inside(job.dir, name).map_err(io::Error::other)?;
                let mut f = File::open(&path).map_err(|e| {
                    media_gone.set(e.kind() == io::ErrorKind::NotFound);
                    io::Error::new(e.kind(), format!("{name}: {e}"))
                })?;
                let size = f.metadata()?.len();
                tar.append(&format!("{top}/{name}"), size, mtime, &mut f, &mut between)?;
                entries += 1;
            }
            for item in &items {
                match item {
                    Item::Dir(name) => tar.append_dir(&format!("{top}/{name}"), mtime)?,
                    Item::File(name, id) => {
                        // Not through a link at any depth, never a pipe, and the file the walk saw.
                        let (mut f, size) = open_item(job.dir, name, *id)?;
                        tar.append(&format!("{top}/{name}"), size, mtime, &mut f, &mut between)?;
                    }
                }
                entries += 1;
            }
            tar.finish().map(drop)
        });
        match written {
            Err(_) if media_gone.get() && attempt + 1 < MEDIA_ATTEMPTS => attempt += 1,
            other => {
                if has_sound {
                    warnings.push("audio_unredacted".to_owned());
                }
                break (other?, entries, left);
            }
        }
    };
    let rows: serde_json::Map<String, Value> = tracks.iter().map(|t| (t.file.clone(), json!(t.rows))).collect();
    let extra = json!({"files": entries, "rows": rows, "omitted": omitted.paths(), "omitted_why": omitted.reasons()});
    Ok(Report { bytes, warnings, extra })
}
