//! `recording_export` (#1069, design: docs/design/record-playback.md, sections 6 and 8): a
//! recording written out as a file in another format, never touching the recording.
//!
//! [`FORMATS`] is the registry: a format is a name and the function that writes it. `har` is the
//! recording's network flows as HAR 1.2 ([`sim_core::recording::har`]); the other formats the
//! design lists (`bundle`, `webm`, `perfetto`, `automobile_plan`) are issues of their own that add
//! a row.
//!
//! Rows leave redacted unless `reveal`, by the rules `recording_events` applies to a flow
//! (credential headers and secret query values `[redacted]`, [`super::read::redact_flow_row`]).
//! `redact: false` is refused: the way to ask for secrets is `reveal`, which confirms (and a
//! read-only client can't ask: `recording_export` is a write, so the MCP policy refuses it).
//!
//! What every format shares, so a new one adds only its writer: the dispatch on [`FORMATS`], the
//! refusal of a recording still being written ([`Recorders::read`] has already marked a dead
//! owner's `partial`, so a live state here is a live owner), [`Job::rows`] (the one redaction path,
//! [`super::read::redact_row`], and the [`MAX_ROWS`] cap, whose truncation a writer reports as a
//! warning through [`Rows::warning`]).

use std::path::Path;

use serde_json::{Value, json};
use sim_core::recording::Manifest;
use sim_core::recording::events::Flow;
use sim_core::recording::har;
use sim_core::recording::track::TrackReader;

use super::read::{Track, redact_row};
use super::{Recorders, need_id};
use crate::params::{need_str, opt_bool};
use crate::stream::opt_int;

/// The most rows of one track an export holds in memory. A recording past it is cut here and the
/// answer's `warnings` say so; `range` exports the rest in pieces.
pub(super) const MAX_ROWS: usize = 100_000;

/// What a format's writer is given.
struct Job<'a> {
    manifest: &'a Manifest,
    dir: &'a Path,
    out: &'a Path,
    /// `[from_ns, to_ns)` on the recording clock.
    range: Option<(i64, i64)>,
    reveal: bool,
}

/// What a writer reports beyond the common `{path, bytes, redacted, warnings}`.
struct Report {
    bytes: u64,
    warnings: Vec<String>,
    extra: Value,
}

/// A track's rows, redacted unless the job reveals, and whether [`MAX_ROWS`] cut them.
struct Rows {
    rows: Vec<Value>,
    truncated: bool,
}

impl Rows {
    /// The warning for a writer to report when the cap cut the rows.
    fn warning(&self) -> Option<String> {
        self.truncated
            .then(|| format!("only the first {MAX_ROWS} rows of the recording's track were exported: export a `range` to get the rest"))
    }
}

impl Job<'_> {
    /// Up to [`MAX_ROWS`] rows of `track` from `file` (relative to the recording), in file order,
    /// each through the redaction `recording_events` applies unless `reveal`. Every row, not
    /// a time range: a flow is written at completion, so one that overlaps a range can start before it.
    fn rows(&self, track: Track, file: &str) -> Result<Rows, String> {
        let path = self.dir.join(file);
        let mut reader = match TrackReader::open(&path) {
            Ok(reader) => reader,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("the recording has no {} track", file.split('/').next().unwrap_or(file)));
            }
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let mut rows = Vec::new();
        let mut at = None;
        loop {
            let page = reader.range(i64::MIN, i64::MAX, 1024, at).map_err(|e| format!("{}: {e}", path.display()))?;
            for row in &page.rows {
                let Ok(value) = row.parse::<Value>() else { continue };
                if rows.len() >= MAX_ROWS {
                    return Ok(Rows { rows, truncated: true });
                }
                rows.push(if self.reveal { value } else { redact_row(track, &value) });
            }
            match page.next {
                Some(next) => at = Some(next),
                None => return Ok(Rows { rows, truncated: false }),
            }
        }
    }
}

type Writer = fn(&Job<'_>) -> Result<Report, String>;

/// The formats `recording_export` writes, by `format` name.
const FORMATS: &[(&str, Writer)] = &[("har", write_har)];

fn known() -> String {
    FORMATS.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ")
}

/// `range`: `{from_ns?, to_ns?}` as `[from, to)`; a bound left out is the recording's own end.
fn range(p: &Value) -> Result<Option<(i64, i64)>, String> {
    let Some(r) = p.get("range").filter(|r| !r.is_null()) else { return Ok(None) };
    if !r.is_object() {
        return Err("`range` is an object, {from_ns?, to_ns?}, in nanoseconds on the recording clock".into());
    }
    let clamp = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    let from = opt_int(r, "from_ns")?.map_or(0, clamp);
    let to = opt_int(r, "to_ns")?.map_or(i64::MAX, clamp);
    if to <= from {
        return Err(format!("`range` ends ({to}) before it starts ({from})"));
    }
    Ok(Some((from, to)))
}

impl Recorders {
    /// `recording_export`.
    pub(super) fn export(&self, p: &Value) -> Result<Value, String> {
        let format = need_str(p, "format")?;
        let path = need_str(p, "path")?;
        let write = FORMATS
            .iter()
            .find(|(n, _)| *n == format)
            .map(|(_, w)| *w)
            .ok_or_else(|| format!("unknown export format `{format}` (known: {})", known()))?;
        if opt_bool(p, "redact")? == Some(false) {
            return Err("`redact: false` isn't how to export secrets: pass `reveal: true`, which asks for confirmation".into());
        }
        let reveal = opt_bool(p, "reveal")?.unwrap_or(false);
        let range = range(p)?;
        let id = need_id(p)?;
        let (device, manifest) = self.read(id)?;
        if manifest.state.is_live() || self.take(id).is_some() {
            return Err(format!(
                "recording `{id}` is still being recorded: stop it (record_stop) before exporting it (a file written now would miss what comes next)"
            ));
        }
        let dir = self.store.dir(&device, id).map_err(|e| e.to_string())?;
        let job = Job { manifest: &manifest, dir: &dir, out: Path::new(path), range, reveal };
        let report = write(&job)?;
        let mut out = json!({
            "id": id,
            "format": format,
            "path": path,
            "bytes": report.bytes,
            "redacted": !reveal,
            "warnings": report.warnings,
        });
        if let (Some(out), Some(extra)) = (out.as_object_mut(), report.extra.as_object()) {
            out.extend(extra.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        Ok(out)
    }
}

fn write_har(job: &Job<'_>) -> Result<Report, String> {
    let rows = job.rows(Track::Network, "network/flows.jsonl")?;
    let warnings = rows.warning().into_iter().collect();
    let flows: Vec<Flow> = rows.rows.into_iter().filter_map(|row| serde_json::from_value(row).ok()).collect();
    let opts = har::Options { redacted: !job.reveal, range: job.range };
    let device = &job.manifest.device.id;
    let (file, report) = har::build(&flows, &job.manifest.clock, device, env!("CARGO_PKG_VERSION"), &opts);
    let bytes = crate::inspect::write_owner_only(job.out, &file)?;
    Ok(Report { bytes, warnings, extra: json!({"entries": report.entries, "clipped": report.clipped, "skipped": report.skipped}) })
}
