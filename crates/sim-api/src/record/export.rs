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
//! `redact: false` is refused: the way to ask for secrets is `reveal`, which confirms.

use std::path::Path;

use serde_json::{Value, json};
use sim_core::recording::Manifest;
use sim_core::recording::events::Flow;
use sim_core::recording::har;
use sim_core::recording::track::TrackReader;

use super::read::redact_flow_row;
use super::{Recorders, need_id};
use crate::params::{need_str, opt_bool};
use crate::stream::opt_int;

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

type Writer = fn(&Job<'_>) -> Result<Report, String>;

/// The most rows of one track an export holds in memory; a track with more is cut here and the
/// export says so in `warnings` (`truncated:<track>`). Only rows inside the requested range count.
const MAX_ROWS: usize = 2_000_000;

#[cfg(test)]
thread_local! {
    /// A test's own cap, in place of [`MAX_ROWS`].
    pub(super) static TEST_MAX_ROWS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// [`MAX_ROWS`], or the calling test's cap.
fn max_rows() -> usize {
    #[cfg(test)]
    if let Some(n) = TEST_MAX_ROWS.with(std::cell::Cell::get) {
        return n;
    }
    MAX_ROWS
}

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
        if manifest.state.is_live() {
            return Err(format!("recording {id} is still being recorded ({:?}): stop it before exporting it", manifest.state));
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
    let file = job.dir.join("network/flows.jsonl");
    if !file.is_file() {
        return Err("the recording has no network track".into());
    }
    // A flow is keyed by its start but written at completion, so one that overlaps the range can
    // start before it, by any length: read the whole track and count only the flows that overlap.
    let (from, to) = job.range.unwrap_or((i64::MIN, i64::MAX));
    let overlaps = |row: &Value| row["t"].as_i64().is_some_and(|t| t < to) && row["end"].as_i64().is_some_and(|end| end > from);
    let (rows, truncated, outside) = read_rows(&file, max_rows(), overlaps)?;
    let flows: Vec<Flow> = rows
        .into_iter()
        .map(|row| if job.reveal { row } else { redact_flow_row(&row) })
        .filter_map(|row| serde_json::from_value(row).ok())
        .collect();
    let mut warnings = Vec::new();
    if truncated {
        warnings.push(format!(
            "truncated:network: only the first {} rows of the range are in the file; export a narrower `range` for the rest",
            max_rows()
        ));
    }
    let opts = har::Options { redacted: !job.reveal, range: job.range };
    let device = &job.manifest.device.id;
    let (file, report) = har::build(&flows, &job.manifest.clock, device, env!("CARGO_PKG_VERSION"), &opts);
    let bytes = crate::inspect::write_owner_only(job.out, &file)?;
    Ok(Report {
        bytes,
        warnings,
        extra: json!({"entries": report.entries, "clipped": report.clipped, "skipped": report.skipped + outside}),
    })
}

/// The rows of a track file as JSON that `keep` accepts, at most `max`; the flag says there were
/// more, and the count is the rows `keep` refused (not kept in memory, and not counted toward
/// `max`). Rows that aren't JSON are skipped.
pub(super) fn read_rows(file: &Path, max: usize, keep: impl Fn(&Value) -> bool) -> Result<(Vec<Value>, bool, usize), String> {
    let mut reader = TrackReader::open(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let (mut rows, mut at, mut refused) = (Vec::new(), None, 0);
    loop {
        let page = reader.range(i64::MIN, i64::MAX, 1024, at).map_err(|e| format!("{}: {e}", file.display()))?;
        for row in &page.rows {
            let Ok(value) = row.parse::<Value>() else { continue };
            if !keep(&value) {
                refused += 1;
                continue;
            }
            if rows.len() == max {
                return Ok((rows, true, refused));
            }
            rows.push(value);
        }
        match page.next {
            Some(next) => at = Some(next),
            None => return Ok((rows, false, refused)),
        }
    }
}
