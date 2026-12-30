//! `recording_export {format: "bundle"}` (#1051; design: docs/design/record-playback.md, section 8):
//! a new, redacted copy of a recording as one ustar archive ([`sim_recording::recording::tar`]), never
//! an edit of the recording.
//!
//! The archive holds `<id>/manifest.json`, the tracks and the video, under the recording's id:
//! - the tracks (`events.jsonl`, each `logs/<source>.jsonl`, `network/flows.jsonl`,
//!   `perf/samples.jsonl`), their rows bounded by `range` and redacted by the rules
//!   `recording_events` applies, `t` first as the track files keep it (no `.idx`: a reader
//!   rebuilds one);
//! - the video as it is (`video.webm`, or `video/`'s segments and index), whatever the range:
//!   pixels can't be redacted, so `video_unredacted` is always in the answer's `warnings`;
//! - attachments only with `reveal` (a heap dump or a trace can't be redacted); otherwise the
//!   manifest's `redaction.omitted` and the answer's `omitted` name them, and a warning says so;
//! - without `reveal`, no home directory: the host's, or any `/Users/<name>` or `/home/<name>`,
//!   in any row or the manifest, is `~` (#4189).
//!
//! The manifest says `redaction: {state: "redacted", rules, tracks}` (or `raw` with `reveal`) and
//! counts the rows the bundle holds. The file is written beside `path` and renamed over it when
//! whole: a failed or canceled export leaves nothing at `path`.

use std::fs::File;
use std::io;
use std::path::Path;

use serde_json::{Value, json};
use sim_core::redact;
#[cfg(not(unix))]
use sim_recording::recording::tar;
use sim_recording::recording::tar::Builder;

use super::attach::MAX_DEPTH;
#[cfg(not(unix))]
use super::attach::open_plain;
use super::export::{Job, Report, max_rows, overlapping, read_rows};
use super::read::{inside, redact_flow_row};
use super::take::splice;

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

/// The video's files as they are: `video.webm`, or `video/`'s (no hidden or partial files).
fn video_files(dir: &Path) -> Vec<String> {
    if dir.join("video.webm").is_file() {
        return vec!["video.webm".into()];
    }
    let Ok(entries) = std::fs::read_dir(dir.join("video")) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.') && !n.ends_with(".part") && !n.ends_with(".tmp"))
        .map(|n| format!("video/{n}"))
        .collect();
    names.sort();
    names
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

/// Test seam: runs after the video is listed, for the recording at the path (a transcode's commit).
#[cfg(test)]
type ListHook = (std::path::PathBuf, Box<dyn FnMut(usize) + Send>);
#[cfg(test)]
pub(super) static AFTER_LIST: std::sync::Mutex<Option<ListHook>> = std::sync::Mutex::new(None);

/// How many times the video is listed before a file a transcode's commit moved fails the export.
const VIDEO_ATTEMPTS: usize = 3;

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
    if let Some(t) = track(job, "events.jsonl", Some(event_redact), &mut warnings)? {
        touched.push("events");
        tracks.push(t);
    }
    let mut log_counts = Vec::new();
    for log in &m.tracks.logs {
        if let Some(t) = track(job, &log.file, Some(log_redact), &mut warnings)? {
            if !touched.contains(&"logs") {
                touched.push("logs");
            }
            log_counts.push((log.source.clone(), t.rows));
            tracks.push(t);
        }
    }
    let flows = track(job, "network/flows.jsonl", Some(flow_redact), &mut warnings)?;
    if let Some(t) = flows {
        touched.push("network");
        tracks.push(t);
    }
    if let Some(t) = track(job, "perf/samples.jsonl", None, &mut warnings)? {
        tracks.push(t);
    }
    let rows_of = |file: &str| tracks.iter().find(|t| t.file == file).map(|t| t.rows);

    let top = &m.id;
    let mut items = Vec::new();
    let mut skipped = Vec::new();
    if job.reveal {
        for a in &m.attachments {
            attachment_items(job.dir, top, &a.path, &mut items, &mut skipped)?;
        }
    }

    // The bundle's manifest: the recording's, saying what was redacted and counting what is here.
    let mut copy = m.clone();
    let mut omitted: Vec<String> = if job.reveal { Vec::new() } else { m.attachments.iter().map(|a| a.path.clone()).collect() };
    if !job.reveal {
        copy.attachments.clear();
        copy.redaction.state = "redacted".into();
        copy.redaction.rules = redact::RULES;
        copy.redaction.tracks = touched.iter().map(|t| (*t).to_owned()).collect();
        copy.redaction.omitted = omitted.clone();
        if !omitted.is_empty() {
            warnings.push(format!("attachments_omitted: {} attachment(s) can't be redacted; `reveal: true` includes them", omitted.len()));
        }
    } else {
        copy.redaction.omitted = skipped.clone();
    }
    // The bundle doesn't carry these tracks yet: they are named as left out, not listed as there.
    let client = std::mem::take(&mut copy.tracks.client).into_iter().map(|t| t.file);
    let uncarried: Vec<String> = client.chain(copy.tracks.device_state.take().map(|t| t.file)).collect();
    copy.redaction.omitted.extend(uncarried.iter().cloned());
    omitted.extend(uncarried);
    if let (Some(events), Some(n)) = (copy.tracks.events.as_mut(), rows_of("events.jsonl")) {
        events.count = n;
    }
    for log in &mut copy.tracks.logs {
        if let Some((_, n)) = log_counts.iter().find(|(s, _)| *s == log.source) {
            log.count = *n;
        }
    }
    if let (Some(network), Some(n)) = (copy.tracks.network.as_mut(), rows_of("network/flows.jsonl")) {
        network.count = n;
    }
    let mut manifest = serde_json::to_value(&copy).map_err(|e| format!("manifest: {e}"))?;
    if !job.reveal {
        // Warnings name files; a device's name or a label may be a path.
        redact::mask_home_in(&mut manifest, redact::Home::host());
    }
    let manifest = serde_json::to_vec_pretty(&manifest).map_err(|e| format!("manifest: {e}"))?;

    let mtime = super::wall_ns() / 1_000_000_000;
    let mut attempt = 0;
    let (bytes, entries) = loop {
        // The video is listed, and each file opened as its turn comes (a recording holds hundreds
        // of segments: no more than one is open). A transcode's commit may move them between:
        // then the write starts over on a fresh listing, the output not yet renamed into place.
        let video = video_files(job.dir);
        #[cfg(test)]
        if let Some((dir, hook)) = AFTER_LIST.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_mut()
            && dir == job.dir
        {
            hook(attempt);
        }
        let video_gone = std::cell::Cell::new(false);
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
            for name in &video {
                let path = inside(job.dir, name).map_err(io::Error::other)?;
                let mut f = File::open(&path).map_err(|e| {
                    video_gone.set(e.kind() == io::ErrorKind::NotFound);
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
            Err(_) if video_gone.get() && attempt + 1 < VIDEO_ATTEMPTS => attempt += 1,
            other => break (other?, entries),
        }
    };
    omitted.extend(skipped);
    let rows: serde_json::Map<String, Value> = tracks.iter().map(|t| (t.file.clone(), json!(t.rows))).collect();
    Ok(Report { bytes, warnings, extra: json!({"files": entries, "rows": rows, "omitted": omitted}) })
}
