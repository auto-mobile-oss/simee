//! `recording_export {format: "bundle"}` (#1051; design: docs/design/record-playback.md, section 8):
//! a new, redacted copy of a recording as one ustar archive ([`sim_recording::recording::tar`]), never
//! an edit of the recording.
//!
//! The archive holds `<id>/manifest.json`, the tracks and the video, under the recording's id:
//! - the tracks (`events.jsonl`, each `logs/<source>.jsonl`, `network/flows.jsonl`,
//!   `perf/samples.jsonl`, `device_state.jsonl`, each `client/<name>.jsonl`), their rows bounded by `range` and redacted by the rules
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
#[cfg(not(unix))]
use sim_core::hostfs;
use sim_core::redact;
use sim_recording::recording::client;
use sim_recording::recording::device_state::{self, DeviceStates};
use sim_recording::recording::files::JOURNAL;
#[cfg(not(unix))]
use sim_recording::recording::tar;
use sim_recording::recording::tar::Builder;
use sim_recording::recording::{
    Audio, ClientTrack, DeviceStateTrack, EventsTrack, LogTrack, Manifest, NetworkTrack, PerfTrack, Video, VideoState,
};
use sim_recording::webm;

use super::attach::MAX_DEPTH;
#[cfg(not(unix))]
use super::attach::open_plain;
use super::export::{Job, Report, max_rows, overlapping, read_rows};
use super::read::{client_tracks, inside, log_tracks, redact_flow_row};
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
    /// The recording's manifest, or the index of its video or sound, names it, but the recording hasn't got it either.
    pub(super) const MISSING: &str = "missing";
}

/// The manifest's name for [`LeftOut`]'s reasons, beside `redaction.omitted`.
const OMITTED_WHY: &str = "omitted_why";

/// `None` when the file or directory isn't there. Any other error stays one: a file that can't be read
/// isn't a file the recording hasn't got.
fn if_there<T>(r: io::Result<T>) -> io::Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The size of the file `rel` of the recording; `None` when there is none.
fn file_size(dir: &Path, rel: &str) -> Result<Option<u64>, String> {
    let meta = if_there(inside(dir, rel)?.metadata()).map_err(|e| format!("{rel}: {e}"))?;
    Ok(meta.filter(std::fs::Metadata::is_file).map(|m| m.len()))
}

/// Whether the recording has anything at `rel`, a link included.
fn is_there(dir: &Path, rel: &str) -> Result<bool, String> {
    // A path out of the recording is none of its files.
    let Ok(path) = inside(dir, rel) else { return Ok(false) };
    Ok(if_there(path.symlink_metadata()).map_err(|e| format!("{rel}: {e}"))?.is_some())
}

/// The entries of the recording's directory `rel` (the recording itself: ""), by name; none when
/// there is no such directory.
fn entries_of(dir: &Path, rel: &str) -> Result<Vec<(String, std::fs::FileType)>, String> {
    let list = || -> io::Result<Vec<_>> {
        let Some(entries) = if_there(std::fs::read_dir(dir.join(rel)))? else { return Ok(Vec::new()) };
        let mut all = Vec::new();
        for e in entries {
            let e = e?;
            if let Some(kind) = if_there(e.file_type())? {
                all.push((e.file_name().to_string_lossy().into_owned(), kind));
            }
        }
        all.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(all)
    };
    list().map_err(|e| format!("{}: {e}", if rel.is_empty() { "the recording's directory" } else { rel }))
}

/// What of the recording isn't in the bundle, each path once, with why ([`why`]). A directory
/// stands for all that is in it. A path has no reason only when a bundle of an older simee said it.
#[derive(Clone, Default)]
struct LeftOut(Vec<(String, Option<String>)>);

impl LeftOut {
    /// What the recording's own manifest says: it is an unpacked bundle, and what that one left out
    /// isn't here either.
    fn earlier(m: &Manifest) -> LeftOut {
        let why = m.redaction.extra.get(OMITTED_WHY);
        let reason = |path: &String| why?.get(path)?.as_str().map(str::to_owned);
        LeftOut(m.redaction.omitted.iter().map(|p| (p.clone(), reason(p))).collect())
    }

    fn add(&mut self, path: impl Into<String>, why: &str) {
        let path = path.into();
        if !self.0.iter().any(|(p, _)| *p == path) {
            self.0.push((path, Some(why.to_owned())));
        }
    }

    /// Adds `path`, which the manifest names, as `why`, or as missing if the recording hasn't got it.
    fn add_named(&mut self, dir: &Path, path: &str, why: &str) -> Result<(), String> {
        self.add(path, if is_there(dir, path)? { why } else { why::MISSING });
        Ok(())
    }

    /// Adds what an `earlier` bundle said, but for what this one says itself, and takes out
    /// whatever is among the files of this one (`held`) after all.
    fn finish(&mut self, earlier: &LeftOut, held: &BTreeSet<String>) {
        for (path, why) in &earlier.0 {
            if !self.0.iter().any(|(p, _)| p == path) {
                self.0.push((path.clone(), why.clone()));
            }
        }
        self.0.retain(|(path, _)| !held.contains(path) && !any_below(held, path));
    }

    /// Writes itself into the bundle's manifest, in place of what stood there.
    fn write(&self, m: &mut Manifest) {
        m.redaction.omitted = self.paths();
        m.redaction.extra.remove(OMITTED_WHY);
        if self.0.iter().any(|(_, why)| why.is_some()) {
            m.redaction.extra.insert(OMITTED_WHY.into(), self.reasons());
        }
    }

    fn paths(&self) -> Vec<String> {
        self.0.iter().map(|(p, _)| p.clone()).collect()
    }

    fn reasons(&self) -> Value {
        self.0.iter().filter_map(|(p, w)| Some((p.clone(), json!(w.as_ref()?)))).collect::<serde_json::Map<_, _>>().into()
    }
}

/// Whether one of `paths` is in the directory `dir`.
fn any_below(paths: &BTreeSet<String>, dir: &str) -> bool {
    let inside = format!("{dir}/");
    paths.range(inside.clone()..).next().is_some_and(|p| p.starts_with(&inside))
}

/// One track's rows, ready to write.
struct Track {
    /// Its path in the recording and in the bundle.
    file: String,
    lines: Vec<u8>,
    rows: u64,
    /// The values a client marked secret in these rows, which were never written (`redacted`).
    marked: u64,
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
    if file_size(job.dir, file)?.is_none() {
        return Ok(None);
    }
    let (rows, truncated, _) = read_rows(&path, max_rows(), overlapping(job.range))?;
    if truncated {
        warnings.push(format!("truncated:{file}: only the first {} rows of the range are in the bundle", max_rows()));
    }
    Ok(Some(pack(job, file, &rows, redact)))
}

/// `rows` as the bundle's `file`, through `redact` (or as recorded with `reveal`).
fn pack<'r>(job: &Job<'_>, file: &str, rows: impl IntoIterator<Item = &'r Value>, redact: Option<fn(&Value) -> Value>) -> Track {
    let mut lines = Vec::new();
    let (mut count, mut marked) = (0, 0);
    for row in rows {
        let row = match redact {
            _ if job.reveal => row.clone(),
            Some(r) => home_masked(r(row)),
            None => home_masked(row.clone()),
        };
        if let Some(l) = line(&row) {
            lines.extend_from_slice(l.as_bytes());
            lines.push(b'\n');
            count += 1;
            marked += row["redacted"].as_array().map_or(0, |a| a.len() as u64);
        }
    }
    Track { file: file.to_owned(), lines, rows: count, marked }
}

/// A client's track (#6296). An open span or call and its `end` row are in it both or neither, so it is
/// read whole and then cut to the range.
fn client_track(job: &Job<'_>, file: &str, warnings: &mut Vec<String>) -> Result<Option<Track>, String> {
    let path = inside(job.dir, file)?;
    if file_size(job.dir, file)?.is_none() {
        return Ok(None);
    }
    let (rows, truncated, _) = read_rows(&path, max_rows(), |_| true)?;
    if truncated {
        warnings.push(format!("truncated:{file}: only its first {} rows were read for the bundle", max_rows()));
    }
    let keep = job.range.map_or_else(|| vec![true; rows.len()], |(from, to)| client::overlapping(&rows, from, to));
    let rows = rows.iter().zip(keep).filter(|(_, keep)| *keep).map(|(row, _)| row);
    Ok(Some(pack(job, file, rows, Some(redact::redact_client_row))))
}

/// How the device was held in the job's range. A row holds until the next, so the last one from
/// before the range is in it: without it the range would begin with nothing known.
fn device_state_track(job: &Job<'_>, warnings: &mut Vec<String>) -> Result<Option<Track>, String> {
    let from = job.range.map_or(i64::MIN, |(from, _)| from);
    let path = inside(job.dir, device_state::FILE)?;
    if file_size(job.dir, device_state::FILE)?.is_none() {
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

/// Whether `name` is a file that isn't part of a recording: simee's own work and lock files, its list of
/// finished files ([`JOURNAL`]), and a track's index, which a reader makes for itself.
fn is_own(name: &str) -> bool {
    name.starts_with('.') || name == JOURNAL || [".idx", ".lock", ".part", ".tmp"].iter().any(|end| name.ends_with(end))
}

/// The files of `video/` or `audio/` that simee writes there, by their paths in the recording. Any
/// other file is none of the recording's, and nobody knows what it holds.
fn files_of(dir: &Path, sub: &str) -> Result<BTreeSet<String>, String> {
    let entries = entries_of(dir, sub)?.into_iter();
    Ok(entries.filter(|(n, kind)| kind.is_file() && is_media(sub, n)).map(|(n, _)| format!("{sub}/{n}")).collect())
}

/// Whether simee writes a file `name` in `video/` or `audio/` (`sub`).
fn is_media(sub: &str, name: &str) -> bool {
    match sub {
        "video" => {
            name == "index.jsonl"
                || (name.starts_with("init") && name.ends_with(".mp4"))
                || (name.starts_with("seg-") && name.ends_with(".m4s"))
        }
        _ => name == "index.jsonl" || (name.starts_with("seg-") && name.ends_with(".pcm")),
    }
}

/// Whether the file at `path` of a recording may be shown to whoever may read the recording but not its secrets: the
/// video and the sound, as in a redacted bundle; the device states and the samples, whose rows are simee's own names and
/// numbers, with their indexes; and the manifest, but only as a redacted bundle has it. Not what a newer simee adds.
pub fn is_plain_file(path: &str) -> bool {
    match path.split_once('/') {
        Some((sub @ ("video" | "audio"), name)) => !name.contains('/') && is_media(sub, name),
        _ => matches!(path, "manifest.json" | WEBM | device_state::FILE | "device_state.idx" | SAMPLES | "perf/samples.idx"),
    }
}

/// The warning of an export without `reveal` that left `n` attachments out.
pub(super) fn attachments_omitted(n: usize) -> String {
    format!("attachments_omitted: {n} attachment(s) can't be redacted; `reveal: true` includes them")
}

/// Takes out of `m` what a bundle without `reveal` doesn't say. Paths under a home directory go in [`manifest_bytes`].
fn redact_manifest(m: &mut Manifest) {
    m.attachments.clear();
    m.redaction.state = "redacted".into();
    m.redaction.rules = redact::RULES;
    for label in m.tracks.client.iter_mut().filter_map(|t| t.label.as_mut()) {
        *label = redact::scrub_string(label);
    }
}

/// `m` as JSON, without home directories unless `reveal`.
fn manifest_value(m: &Manifest, reveal: bool) -> Result<Value, String> {
    let mut manifest = serde_json::to_value(m).map_err(|e| format!("manifest: {e}"))?;
    if !reveal {
        // Warnings name files; a device's name or a label may be a path.
        redact::mask_home_in(&mut manifest, redact::Home::host());
    }
    Ok(manifest)
}

/// [`manifest_value`] as a file.
fn manifest_bytes(m: &Manifest, reveal: bool) -> Result<Vec<u8>, String> {
    serde_json::to_vec_pretty(&manifest_value(m, reveal)?).map_err(|e| format!("manifest: {e}"))
}

/// The manifest `raw` of the recording at `dir` as a redacted bundle would have it, but for what a bundle counts and leaves out
/// itself: all the tracks this simee knows stay named.
pub(super) fn plain_manifest(dir: &Path, raw: &[u8]) -> Result<Vec<u8>, String> {
    let m = Manifest::parse(raw).map_err(|e| format!("manifest.json: {e}"))?;
    manifest_bytes(&without_details(dir, m)?, false)
}

/// The manifest `m` of the recording at `dir` as a method answers it: as [`plain_manifest`] has it, or with `reveal` as recorded.
pub(super) fn answered_manifest(dir: &Path, m: Manifest, reveal: bool) -> Result<Value, String> {
    let m = if reveal { m } else { without_details(dir, m)? };
    manifest_value(&m, reveal)
}

fn without_details(dir: &Path, mut m: Manifest) -> Result<Manifest, String> {
    redact_manifest(&mut m);
    let known = client_tracks(&m).map(|t| t.file.clone()).collect();
    leave_tracks(dir, &mut m, &known, &mut LeftOut::default())?;
    Ok(m)
}

/// Names what `video/` or `audio/` (with `files` in it) has lost: its index, or what the index names.
fn add_lost(dir: &Path, sub: &str, files: &BTreeSet<String>, left: &mut LeftOut) -> Result<(), String> {
    let index = format!("{sub}/index.jsonl");
    let text = if_there(std::fs::read(dir.join(&index))).map_err(|e| format!("{index}: {e}"))?;
    let Some(text) = text.filter(|_| files.contains(&index)) else {
        left.add(index, why::MISSING);
        return Ok(());
    };
    let mut need = |name: String| {
        if !files.contains(&name) {
            left.add(name, why::MISSING);
        }
    };
    // The last line of a take that was cut off may be torn.
    let lines = text.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice::<Value>(l).ok());
    let mut init = "init.mp4".to_owned();
    for line in lines {
        let Some(seq) = line["seq"].as_u64() else { continue };
        if sub == "video" {
            if let Some(new) = line["init"].as_str() {
                new.clone_into(&mut init);
            }
            need(format!("video/{init}"));
            need(format!("video/seg-{seq:06}.m4s"));
        } else {
            need(format!("audio/seg-{seq:06}.pcm"));
        }
    }
    Ok(())
}

/// What a bundle takes of the video and the sound.
#[derive(Default)]
struct Media {
    files: Vec<String>,
    /// There is sound in it, or it can't be told that there is none.
    sound: bool,
}

/// The codec of the WebM's sound, `None` within when it has none; `None` when the file can't be told
/// (it is damaged). An error of the disk stays one.
fn webm_sound(dir: &Path) -> Result<Option<Option<String>>, String> {
    let fail = |e: &dyn std::fmt::Display| format!("{WEBM}: {e}");
    let file = File::open(dir.join(WEBM)).map_err(|e| fail(&e))?;
    match webm::parse(io::BufReader::new(file)) {
        Ok(info) => Ok(Some(info.audio.map(|a| a.codec.trim_start_matches("A_").to_lowercase()))),
        Err(e @ webm::Error::Io(_)) => Err(fail(&e)),
        Err(_) => Ok(None),
    }
}

/// The video's and the sound's files, as they are: one form of the video, and `audio/` unless the
/// WebM has the sound. The form is the one `m` (the bundle's manifest) says, or the other when that
/// one is gone. `m` then says what was taken, also where it said nothing (a take that was cut off, or a
/// rebuilt manifest), and says there is none when there is none.
fn media_files(dir: &Path, m: &mut Manifest, left: &mut LeftOut) -> Result<Media, String> {
    let (segments, pcm) = (files_of(dir, "video")?, files_of(dir, "audio")?);
    let webm = file_size(dir, WEBM)?;
    let said = m.video.as_ref().map(|v| v.state == VideoState::Webm);
    let take_webm = webm.is_some() && (said == Some(true) || segments.is_empty());
    // A directory with other files in it isn't missing: its index is.
    let lost = |sub: &str| Ok::<_, String>(if entries_of(dir, sub)?.is_empty() { sub.to_owned() } else { format!("{sub}/index.jsonl") });
    let mut files = Vec::new();
    if take_webm {
        if !segments.is_empty() {
            left.add("video", why::DUPLICATE);
        }
        files.push(WEBM.to_owned());
    } else if !segments.is_empty() {
        if webm.is_some() {
            left.add(WEBM, why::DUPLICATE);
        }
        add_lost(dir, "video", &segments, left)?;
        files.extend(segments);
    } else if m.video.take().is_some() {
        left.add(lost("video")?, why::MISSING);
    }
    if !files.is_empty() && said != Some(take_webm) {
        let v = m.video.take().unwrap_or_default();
        m.video = Some(if take_webm {
            Video { state: VideoState::Webm, codec: "vp9".into(), file: Some(WEBM.into()), bytes: webm.unwrap_or(0), ..v }
        } else {
            let mut bytes = 0;
            for f in &files {
                bytes += file_size(dir, f)?.unwrap_or(0);
            }
            Video { state: VideoState::Segments, codec: "h264".into(), file: None, bytes, ..v }
        });
    }

    // The manifest may say less than the WebM holds (a rebuilt one doesn't name its sound), or more.
    let in_webm = if take_webm { webm_sound(dir)? } else { Some(None) };
    let said = m.audio.as_ref().map(|a| a.state == VideoState::Webm);
    let sound = match &in_webm {
        Some(codec) => codec.is_some() || !pcm.is_empty(),
        None => true,
    };
    let use_webm = match &in_webm {
        Some(None) => false,
        Some(Some(_)) => said == Some(true) || pcm.is_empty(),
        None => said == Some(true),
    };
    if use_webm {
        if !pcm.is_empty() {
            left.add("audio", why::DUPLICATE);
        }
        if said != Some(true) {
            let codec = in_webm.flatten().unwrap_or_default();
            m.audio = Some(Audio { state: VideoState::Webm, codec, sample_rate: None, ..m.audio.take().unwrap_or_default() });
        }
    } else if !pcm.is_empty() {
        if said != Some(false) {
            let a = m.audio.take().unwrap_or_default();
            m.audio = Some(Audio { state: VideoState::Segments, codec: "pcm".into(), bitrate_bps: 0, ..a });
        }
        add_lost(dir, "audio", &pcm, left)?;
        files.extend(pcm);
    } else if m.audio.take().is_some() {
        left.add(lost("audio")?, why::MISSING);
    }
    Ok(Media { files, sound })
}

/// [`media_files`] with the manifest as it is on disk now: a transcode may have ended since the job
/// read it. The manifest is read again after the listing, which counts only if no commit came between.
fn media_now(dir: &Path, m: &mut Manifest, left: &mut LeftOut) -> Result<Media, String> {
    let read = || -> Result<Option<Manifest>, String> {
        let bytes = if_there(std::fs::read(dir.join("manifest.json"))).map_err(|e| format!("manifest.json: {e}"))?;
        Ok(bytes.and_then(|b| Manifest::parse(&b).ok()))
    };
    let mut now = read()?;
    let mut attempt = 1;
    loop {
        let (mut listed, mut without) = (m.clone(), left.clone());
        if let Some(now) = &now {
            (listed.video, listed.audio, listed.warnings) = (now.video.clone(), now.audio.clone(), now.warnings.clone());
        }
        let media = media_files(dir, &mut listed, &mut without)?;
        let after = read()?;
        if attempt == MEDIA_ATTEMPTS || after == now {
            (*m, *left) = (listed, without);
            return Ok(media);
        }
        (now, attempt) = (after, attempt + 1);
    }
}

/// Adds to `left` whatever is in the recording and not in `known` (paths in the bundle, or already
/// said to be left out), so that nothing goes unsaid.
fn add_rest(dir: &Path, rel: &str, known: &BTreeSet<String>, left: &mut LeftOut) -> Result<(), String> {
    for (name, kind) in entries_of(dir, rel)?.into_iter().filter(|(n, _)| !is_own(n)) {
        let path = if rel.is_empty() { name } else { format!("{rel}/{name}") };
        if known.contains(&path) {
            continue;
        }
        if !kind.is_dir() {
            left.add(path, why::UNKNOWN);
        } else if any_below(known, &path) {
            add_rest(dir, &path, known, left)?;
        } else if !entries_of(dir, &path)?.is_empty() {
            left.add(path, why::UNKNOWN);
        }
    }
    Ok(())
}

/// Takes the tracks that the bundle doesn't carry out of its manifest, and names their files; `held`
/// are the files it does carry.
fn leave_tracks(dir: &Path, m: &mut Manifest, held: &BTreeSet<String>, left: &mut LeftOut) -> Result<(), String> {
    if let Some(t) = m.tracks.network.as_mut().filter(|t| t.bodies) {
        t.bodies = false;
        left.add_named(dir, "network/bodies", why::UNSUPPORTED)?;
    }
    // A client's track that was lost, or whose entry names a file that isn't one.
    let kept: Vec<ClientTrack> = client_tracks(m).filter(|t| held.contains(&t.file)).cloned().collect();
    let all = std::mem::replace(&mut m.tracks.client, kept);
    let mut gone: Vec<String> = all.into_iter().map(|t| t.file).filter(|f| !m.tracks.client.iter().any(|t| t.file == *f)).collect();
    // Another track's file under a log's name isn't a log.
    let kept: Vec<LogTrack> = log_tracks(m).cloned().collect();
    let all = std::mem::replace(&mut m.tracks.logs, kept);
    gone.extend(all.into_iter().map(|t| t.file).filter(|f| !f.starts_with("logs/")));
    // A newer simee's: an object with a `file`, or a list of them.
    let mut stays = |v: &Value| match v.get("file").and_then(Value::as_str) {
        Some(file) if !held.contains(file) => {
            gone.push(file.to_owned());
            false
        }
        _ => true,
    };
    m.tracks.extra.retain(|_, v| match v {
        Value::Array(list) if !list.is_empty() => {
            list.retain(&mut stays);
            !list.is_empty()
        }
        v => stays(v),
    });
    for file in gone {
        left.add_named(dir, &file, why::UNKNOWN)?;
    }
    Ok(())
}

/// Names each track of the bundle in its manifest, sets its count to the rows the bundle has, and takes out a track whose file the
/// recording hasn't got.
fn count_tracks(m: &mut Manifest, tracks: &[Track], left: &mut LeftOut) {
    // A take that was cut off may have a track that its manifest doesn't name yet.
    for t in tracks {
        match t.file.as_str() {
            EVENTS if m.tracks.events.is_none() => {
                m.tracks.events = Some(EventsTrack { file: EVENTS.into(), ..Default::default() });
            }
            FLOWS if m.tracks.network.is_none() => {
                m.tracks.network = Some(NetworkTrack { file: FLOWS.into(), ..Default::default() });
            }
            SAMPLES if m.tracks.perf.is_none() => {
                let rows = t.lines.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice::<Value>(l).ok());
                let metrics: BTreeSet<String> = rows.filter_map(|r| r["m"].as_str().map(str::to_owned)).collect();
                m.tracks.perf = Some(PerfTrack { file: SAMPLES.into(), metrics: metrics.into_iter().collect(), ..Default::default() });
            }
            device_state::FILE if m.tracks.device_state.is_none() => {
                m.tracks.device_state = Some(DeviceStateTrack { file: device_state::FILE.into(), ..Default::default() });
            }
            _ => {}
        }
    }
    for c in &mut m.tracks.client {
        if let Some(t) = tracks.iter().find(|t| t.file == c.file) {
            (c.count, c.redacted_fields) = (t.rows, t.marked);
        }
    }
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
/// `(dev, ino)` the walk saw (`hostfs::file_id`): the write opens that file and nothing else.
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
        let path = inside(dir, name)?;
        // The attachment's own path is simee's: a missing one fails, naming it.
        let (meta, id) = hostfs::look(&path).map_err(|e| format!("{name}: {e}"))?;
        if meta.is_dir() {
            if !tar::fits(&format!("{top}/{name}")) {
                skipped.push(name.to_owned());
                return Ok(());
            }
            items.push(Item::Dir(name.to_owned()));
            walk(&path, top, name, 1, items, skipped).map_err(|e| format!("{name}: {e}"))
        } else if meta.is_file() && meta.len() <= tar::MAX_SIZE && tar::fits(&format!("{top}/{name}")) {
            items.push(Item::File(name.to_owned(), id));
            Ok(())
        } else {
            skipped.push(name.to_owned());
            Ok(())
        }
    }
}

#[cfg(not(unix))]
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
        // `file_type` and `look` here are the entry's own (lstat): a link is neither.
        let kind = e.file_type()?;
        if !tar::fits(&format!("{top}/{rel}")) {
            skipped.push(rel);
        } else if kind.is_dir() {
            items.push(Item::Dir(rel.clone()));
            walk(&e.path(), top, &rel, depth + 1, items, skipped)?;
        } else if kind.is_file()
            && let (meta, id) = hostfs::look(&e.path())?
            && meta.is_file()
            && meta.len() <= tar::MAX_SIZE
        {
            items.push(Item::File(rel, id));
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
        let path = inside(recording, name).map_err(io::Error::other)?;
        let (file, len) = open_plain(&path).map_err(io::Error::other)?;
        if hostfs::file_id(&file)? != id {
            return Err(io::Error::other(format!("{name}: the file changed while the recording was read")));
        }
        Ok((file, len))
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
    for log in log_tracks(m) {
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
        tracks.push(Track { file: FLOWS.into(), lines: Vec::new(), rows: 0, marked: 0 });
    }
    if let Some(t) = track(job, SAMPLES, None, &mut warnings)? {
        tracks.push(t);
    }
    if let Some(t) = device_state_track(job, &mut warnings)? {
        tracks.push(t);
    }

    for c in client_tracks(m) {
        // A manifest made elsewhere may name a file twice.
        if tracks.iter().any(|t| t.file == c.file) {
            continue;
        }
        if let Some(t) = client_track(job, &c.file, &mut warnings)? {
            if !touched.contains(&"client") {
                touched.push("client");
            }
            tracks.push(t);
        }
    }

    let top = &m.id;
    let mut items = Vec::new();
    let mut skipped = Vec::new();
    let mut left = LeftOut::default();
    if job.reveal {
        for a in &m.attachments {
            // One that was lost doesn't keep the rest from being exported. A path out of the recording is refused.
            inside(job.dir, &a.path)?;
            if is_there(job.dir, &a.path)? {
                attachment_items(job.dir, top, &a.path, &mut items, &mut skipped)?;
            } else {
                left.add(&a.path, why::MISSING);
            }
        }
    }

    // The bundle's manifest: the recording's, saying what was redacted and what isn't here.
    let mut copy = m.clone();
    if job.reveal {
        let lost = left.paths();
        copy.attachments.retain(|a| !skipped.contains(&a.path) && !lost.contains(&a.path));
    } else {
        redact_manifest(&mut copy);
        copy.redaction.tracks = touched.iter().map(|t| (*t).to_owned()).collect();
        for a in &m.attachments {
            left.add_named(job.dir, &a.path, why::NOT_REDACTABLE)?;
        }
        if !m.attachments.is_empty() {
            let n = m.attachments.len();
            warnings.push(attachments_omitted(n));
        }
    }
    // The files of the bundle that are known by now: all but the video and the sound.
    let mut held: BTreeSet<String> = tracks.iter().map(|t| t.file.clone()).chain(["manifest.json".to_owned()]).collect();
    held.extend(items.iter().map(|i| match i {
        Item::Dir(name) | Item::File(name, _) => name.clone(),
    }));
    leave_tracks(job.dir, &mut copy, &held, &mut left)?;
    for path in skipped {
        left.add(path, why::NOT_STORABLE);
    }
    count_tracks(&mut copy, &tracks, &mut left);
    let earlier = LeftOut::earlier(m);

    let mtime = super::wall_ns() / 1_000_000_000;
    let mut attempt = 0;
    let (bytes, entries, omitted) = loop {
        // The video and the sound are listed, and each file opened as its turn comes (a recording
        // holds hundreds of segments: no more than one is open). A transcode's commit may move them
        // between: then the write starts over on a fresh listing, the output not yet renamed into
        // place.
        let (mut copy, mut left) = (copy.clone(), left.clone());
        let media = media_now(job.dir, &mut copy, &mut left)?;
        let held: BTreeSet<String> = held.iter().chain(&media.files).cloned().collect();
        let known = held.iter().cloned().chain(left.paths()).chain(m.attachments.iter().map(|a| a.path.clone())).collect();
        add_rest(job.dir, "", &known, &mut left)?;
        left.finish(&earlier, &held);
        left.write(&mut copy);
        let manifest = manifest_bytes(&copy, job.reveal)?;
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
            for name in &media.files {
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
                if media.sound {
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
