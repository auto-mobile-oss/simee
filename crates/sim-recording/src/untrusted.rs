//! A recording from somebody else (#6293): the web player opens whatever a page points it at. The limits
//! its readers keep, the errors they give, and the manifest read within them.
//!
//! A panic, or memory running out, stops every player that shares the wasm module, so what a recording
//! says of itself is checked before anything is made of it. simee's own store reads its own recordings
//! with [`Manifest::parse`], which has none of these limits.

use std::fmt;
use std::io;

use crate::recording::{Manifest, valid_relative_path};

/// The largest `manifest.json`.
pub const MAX_MANIFEST_BYTES: usize = 4 << 20;
/// The most entries of one that this simee can't use and sets aside.
const MAX_UNUSABLE: usize = 1 << 10;
/// The most rows of all tracks together.
pub const MAX_ROWS: usize = 1_000_000;
/// The largest track file.
pub const MAX_TRACK_BYTES: usize = 256 << 20;
/// The most bytes of all track files together: they stay in memory, of which wasm has 4 GiB at most.
pub const MAX_TRACKS_BYTES: usize = 512 << 20;
/// The longest line that is read. One that is longer is skipped: as JSON values it takes many times its size.
pub const MAX_LINE_BYTES: usize = 4 << 20;
/// The most track files and signpost traces.
pub const MAX_FILES: usize = 1 << 10;
/// The largest signpost trace, and the most bytes of all of them.
pub const MAX_TRACE_BYTES: usize = 32 << 20;
pub const MAX_TRACES_BYTES: usize = 256 << 20;
/// The most text the signposts of all traces may come to once each has its name, and the longest name.
pub const MAX_TRACE_TEXT_BYTES: usize = 64 << 20;
pub const MAX_TRACE_NAME_BYTES: usize = 64 << 10;
/// The longest side of a picture.
pub const MAX_SIDE: u32 = 8_192;
/// The latest time a recording may say, 292 years: sums of two of them stay within 64 bits.
pub const MAX_NS: u64 = i64::MAX as u64;

/// Why a recording can't be read. Its text may quote the recording: show it as text alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// It hasn't got the part that was asked for.
    Missing(String),
    /// It isn't what docs/recording-format.md says.
    Format(String),
    /// A newer simee made it.
    Version(String),
    /// It is larger than this module reads.
    Limit(String),
    /// A file is another than the one that was being read: open the recording again.
    Changed(String),
}

impl Error {
    /// The kind in a word, for a program.
    pub fn kind(&self) -> &'static str {
        match self {
            Error::Missing(_) => "missing",
            Error::Format(_) => "format",
            Error::Version(_) => "version",
            Error::Limit(_) => "limit",
            Error::Changed(_) => "changed",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Missing(why) | Error::Format(why) | Error::Version(why) | Error::Limit(why) | Error::Changed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Error {}

/// Reads a manifest within the limits: its size, every path inside the recording, times that can be added
/// up, and pictures of at most [`MAX_SIDE`] a side.
pub fn manifest(bytes: &[u8]) -> Result<Manifest, Error> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(Error::Limit(format!("manifest.json is larger than {} MiB", MAX_MANIFEST_BYTES >> 20)));
    }
    let m = Manifest::parse_within(bytes, MAX_UNUSABLE).map_err(|e| match e.kind() {
        io::ErrorKind::Unsupported => Error::Version(e.to_string()),
        io::ErrorKind::FileTooLarge => Error::Limit(e.to_string()),
        _ => Error::Format(e.to_string()),
    })?;
    let t = &m.tracks;
    let files = (m.video.iter().filter_map(|v| v.file.as_ref()))
        .chain(t.events.iter().map(|t| &t.file))
        .chain(t.logs.iter().map(|t| &t.file))
        .chain(t.network.iter().map(|t| &t.file))
        .chain(t.perf.iter().map(|t| &t.file))
        .chain(t.device_state.iter().map(|t| &t.file))
        .chain(t.client.iter().map(|t| &t.file))
        .chain(m.attachments.iter().map(|a| &a.path));
    for file in files {
        path(file)?;
    }
    let pictures = m.video.iter().flat_map(|v| &v.pictures);
    let times = [m.span.t0_ns, m.span.t1_ns]
        .into_iter()
        .chain(m.video.iter().flat_map(|v| [v.offset_ns, v.tfdt_base_ns]))
        .chain(pictures.clone().map(|p| p.t_ns))
        .chain(m.attachments.iter().flat_map(|a| [a.t0_ns, a.t1_ns]));
    if times.max().is_some_and(|t| t > MAX_NS) {
        return Err(Error::Format("manifest.json: a time is past 292 years".into()));
    }
    if let Some(v) = &m.video {
        side(v.width, v.height, "video")?;
    }
    for p in pictures {
        side(p.width, p.height, "video.pictures")?;
        if let Some(r) = &p.rect {
            side(r.x.saturating_add(r.width), r.y.saturating_add(r.height), "video.pictures")?;
        }
    }
    Ok(m)
}

/// `name` when it is a file inside the recording. It may still have characters a URL gives a meaning
/// (`%`, `?`, `#`): percent-encode each part of it.
pub(crate) fn path(name: &str) -> Result<&str, Error> {
    if valid_relative_path(name) { Ok(name) } else { Err(Error::Format(format!("{name:?} isn't a path inside the recording"))) }
}

/// Refuses a picture that is too large.
pub(crate) fn side(width: u32, height: u32, what: &str) -> Result<(), Error> {
    if width.max(height) <= MAX_SIDE {
        return Ok(());
    }
    Err(Error::Limit(format!("{what}: a picture of {width} x {height}, and at most {MAX_SIDE} a side are shown")))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::{Value, json};

    use super::*;

    fn raw() -> Value {
        json!({
            "schema_version": 1, "id": "rec-1", "simee_version": "0.7.1", "device": {"id": "d"}, "state": "complete",
            "origin": {"kind": "manual"}, "span": {"t0_ns": 0, "t1_ns": 5},
            "clock": {"base": "host-monotonic", "source": "x", "origin_mono_ns": 0, "origin_unix_ns": 0},
            "video": {"state": "webm", "codec": "vp9", "file": "video.webm", "width": 8192, "height": 100,
                      "pictures": [{"t_ns": 0, "width": 50, "height": 50, "rect": {"x": 8142, "y": 0, "width": 50, "height": 50}}]},
            "tracks": {"events": {"file": "events.jsonl"}, "logs": [{"source": "logcat", "file": "logs/logcat.jsonl"}]},
            "attachments": [{"name": "a", "path": "attachments/a", "kind": "perfetto", "t0_ns": 0, "t1_ns": 1}]
        })
    }

    fn read(at: &str, value: Value) -> Result<Manifest, Error> {
        let mut m = raw();
        *m.pointer_mut(at).unwrap() = value;
        manifest(&serde_json::to_vec(&m).unwrap())
    }

    #[test]
    fn a_manifest_within_the_limits_reads_as_it_does_for_simee() {
        let bytes = serde_json::to_vec(&raw()).unwrap();
        assert_eq!(manifest(&bytes).unwrap(), Manifest::parse(&bytes).unwrap());
    }

    #[test]
    fn what_is_over_a_limit_or_leaves_the_recording_is_refused_by_kind() {
        for (at, value, kind) in [
            ("/schema_version", json!(2), "version"),
            ("/state", json!("a new state"), "format"),
            ("/video/width", json!(8193), "limit"),
            ("/video/pictures/0/height", json!(8193), "limit"),
            ("/video/pictures/0/rect/x", json!(8143), "limit"),
            ("/video/pictures/0/rect/y", json!(u32::MAX), "limit"),
            ("/video/pictures/0/t_ns", json!(u64::MAX), "format"),
            ("/span/t1_ns", json!(MAX_NS + 1), "format"),
            ("/attachments/0/t1_ns", json!(u64::MAX), "format"),
            ("/attachments/0/path", json!("/etc/passwd"), "format"),
            ("/video/file", json!("../video.webm"), "format"),
            ("/tracks/events/file", json!("https://host/x"), "format"),
            ("/tracks/logs/0/file", json!("a\\b"), "format"),
        ] {
            let error = read(at, value).unwrap_err();
            assert_eq!(error.kind(), kind, "{at}: {error}");
        }
        assert!(read("/span/t1_ns", json!(MAX_NS)).is_ok());
        let zeros = |n: usize| read("/device", json!({"id": "d", "displays": vec![0; n]}));
        assert_eq!(zeros(MAX_UNUSABLE).unwrap().warnings.len(), MAX_UNUSABLE);
        assert_eq!(zeros(100_000).unwrap_err().kind(), "limit", "entries that are set aside");
        let mut long = serde_json::to_vec(&raw()).unwrap();
        long.resize(MAX_MANIFEST_BYTES + 1, b' ');
        assert_eq!(manifest(&long).unwrap_err().kind(), "limit");
        assert!(manifest(&long[..MAX_MANIFEST_BYTES]).is_ok());
    }
}
