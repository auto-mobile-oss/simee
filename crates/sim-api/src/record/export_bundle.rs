//! `recording_export {format: "bundle"}` (#1051; design: docs/design/record-playback.md, section 8):
//! a new, redacted copy of a recording as one ustar archive ([`sim_core::recording::tar`]), never
//! an edit of the recording.
//!
//! The archive holds `<id>/manifest.json`, the tracks and the video, under the recording's id:
//! - the tracks (`events.jsonl`, each `logs/<source>.jsonl`, `network/flows.jsonl`,
//!   `perf/samples.jsonl`), their rows bounded by `range` and redacted by the rules
//!   `recording_events` applies, `t` first as the track files keep it (no `.idx`: a reader
//!   rebuilds one);
//! - the video as it is (`video.webm`, or `video/`'s segments and index), whatever the range:
//!   pixels can't be redacted, so `video_unredacted` is always in the answer's `warnings`;
//! - attachments only with `reveal`; otherwise the manifest's `redaction.omitted` names them.
//!
//! The manifest says `redaction: {state: "redacted", rules, tracks}` (or `raw` with `reveal`) and
//! counts the rows the bundle holds. The file is written beside `path` and renamed over it when
//! whole: a failed or canceled export leaves nothing at `path`.

use std::fs::File;
use std::io;
use std::path::Path;

use serde_json::{Value, json};
use sim_core::recording::tar::{self, Builder};
use sim_core::redact;

use super::attach::{MAX_DEPTH, open_plain};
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
            Some(r) if !job.reveal => r(row),
            _ => row.clone(),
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

/// One entry of an attachment's tree, named relative to the recording.
enum Item {
    Dir(String),
    File(String),
}

/// What an attachment adds to the archive: itself if a file, else its tree, directories first.
/// Nothing is followed: a symlink (or pipe, device or socket), a name too long for ustar, a file
/// too big for it and a tree nested past [`MAX_DEPTH`] are skipped and named in `skipped`.
fn attachment_items(dir: &Path, top: &str, name: &str, items: &mut Vec<Item>, skipped: &mut Vec<String>) -> Result<(), String> {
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
        items.push(Item::File(name.to_owned()));
        Ok(())
    } else {
        skipped.push(name.to_owned());
        Ok(())
    }
}

fn walk(path: &Path, top: &str, name: &str, depth: usize, items: &mut Vec<Item>, skipped: &mut Vec<String>) -> io::Result<()> {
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
        } else if kind.is_file() && e.metadata()?.len() <= tar::MAX_SIZE {
            items.push(Item::File(rel));
        } else {
            skipped.push(rel);
        }
    }
    Ok(())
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
    } else {
        copy.redaction.omitted = skipped.clone();
    }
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
    let manifest = serde_json::to_vec_pretty(&copy).map_err(|e| format!("manifest: {e}"))?;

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
        let written = crate::inspect::write_file_owner_only(job.out, job.replace, |w| {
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
                    Item::File(name) => {
                        let path = inside(job.dir, name).map_err(io::Error::other)?;
                        // Not through a link, and never a pipe: `open_plain`'s checks.
                        let (mut f, size) = open_plain(&path).map_err(io::Error::other)?;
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
