//! `recording_export` (#1069, design: docs/design/record-playback.md, sections 6 and 8): a
//! recording written out as a file in another format, never touching the recording.
//!
//! [`FORMATS`] is the registry: a format is a name and the function that writes it. `har` is the
//! recording's network flows as HAR 1.2 ([`sim_recording::recording::har`]); `perfetto` (#1068) is the
//! whole timeline as a Perfetto trace ([`sim_recording::recording::perfetto_export`]); `automobile_plan` (#1070) is the input events as an AutoMobile plan ([`sim_recording::recording::plan_export`]); `webm` (#1067, `export_webm.rs`) is the
//! transcoded video trimmed to the range; `mp4` (#4771, `export_mp4.rs`) is one progressive H.264 file; `bundle` (#1051, `export_bundle.rs`) is a redacted copy of
//! the whole recording as one tar archive.
//!
//! Rows leave redacted unless `reveal`, by the rules `recording_events` applies to a flow
//! (credential headers and secret query values `[redacted]`, [`super::read::redact_flow_row`]).
//! `redact: false` is refused: the way to ask for secrets is `reveal`, which confirms.

use std::path::Path;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sim_core::redact;
use sim_recording::recording::Manifest;
use sim_recording::recording::client::{self, ClientRow, Joined};
use sim_recording::recording::events::{Event, Flow, LogLine, Sample};
use sim_recording::recording::har;
use sim_recording::recording::manifest::Attachment;
use sim_recording::recording::perfetto_export::{self, Input, Range, Segment, Signpost};
use sim_recording::recording::plan_export;
use sim_recording::recording::touch::Style;
use sim_recording::recording::track::TrackReader;

use super::attach::{MAX_BYTES, SIGNPOSTS, SOURCE};
use super::client_tracks::end_of;
use super::export_bundle::{attachments_omitted, write_bundle};
use super::export_mp4::write_mp4;
use super::export_webm::write_webm;
use super::read::{client_tracks, inside, log_tracks, redact_flow_row};
use super::{Recorders, need_id};
use crate::params::{need_str, opt_bool, str_param};
use crate::stream::opt_int;

/// What a format's writer is given.
pub(super) struct Job<'a> {
    pub(super) manifest: &'a Manifest,
    pub(super) dir: &'a Path,
    pub(super) out: &'a Path,
    /// `[from_ns, to_ns)` on the recording clock.
    pub(super) range: Option<(i64, i64)>,
    pub(super) reveal: bool,
    /// Whether a file already at `out` may be replaced; false refuses it.
    pub(super) replace: bool,
    /// How to draw the touches into the video, when asked to (#6420).
    pub(super) touches: Option<Style>,
}

/// What a writer reports beyond the common `{path, bytes, redacted, warnings}`.
pub(super) struct Report {
    pub(super) bytes: u64,
    pub(super) warnings: Vec<String>,
    pub(super) extra: Value,
}

type Writer = fn(&Job<'_>) -> Result<Report, String>;

/// The most rows of one track an export holds in memory; a track with more is cut here and the
/// export says so in `warnings` (`truncated:<track>`). Only rows inside the requested range count.
const MAX_ROWS: usize = 100_000;

#[cfg(test)]
thread_local! {
    /// A test's own cap, in place of [`MAX_ROWS`].
    pub(super) static TEST_MAX_ROWS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// [`MAX_ROWS`], or the calling test's cap.
pub(super) fn max_rows() -> usize {
    #[cfg(test)]
    if let Some(n) = TEST_MAX_ROWS.with(std::cell::Cell::get) {
        return n;
    }
    MAX_ROWS
}

/// The formats `recording_export` writes, by `format` name.
const FORMATS: &[(&str, Writer)] = &[
    ("har", write_har),
    ("perfetto", write_perfetto),
    ("automobile_plan", write_automobile_plan),
    ("webm", write_webm),
    ("mp4", write_mp4),
    ("bundle", write_bundle),
];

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

/// `touches`: how to draw them, `None` when they aren't asked for.
fn touches(p: &Value, format: &str) -> Result<Option<Style>, String> {
    let Some(asked) = p.get("touches").filter(|t| !t.is_null()) else { return Ok(None) };
    let style = Style::parse(asked)?;
    if style.is_some() && !matches!(format, "mp4" | "webm") {
        return Err(format!("`touches` are drawn into a video: `mp4` or `webm`, not `{format}`"));
    }
    Ok(style)
}

impl Recorders {
    /// `recording_export`.
    pub(super) fn export(&self, p: &Value) -> Result<Value, String> {
        let format = need_str(p, "format")?;
        let id = need_id(p)?;
        let path = str_param(p, "path").ok_or("`path` must be given: only a session opened with `artifacts` has a folder for the file")?;
        let write = FORMATS
            .iter()
            .find(|(n, _)| *n == format)
            .map(|(_, w)| *w)
            .ok_or_else(|| format!("unknown export format `{format}` (known: {})", known()))?;
        if opt_bool(p, "redact")? == Some(false) {
            return Err("`redact: false` isn't how to export secrets: pass `reveal: true`, which asks for confirmation".into());
        }
        let reveal = opt_bool(p, "reveal")?.unwrap_or(false);
        let replace = opt_bool(p, "replace")?.unwrap_or(true);
        sim_api_core::owner_files::refuse_existing(Path::new(path), replace)?;
        let range = range(p)?;
        let touches = touches(p, format)?;
        let (device, manifest) = self.read(id)?;
        if manifest.state.is_live() {
            return Err(format!("recording {id} is still being recorded ({:?}): stop it before exporting it", manifest.state));
        }
        let dir = self.store.dir(&device, id).map_err(|e| e.to_string())?;
        let job = Job { manifest: &manifest, dir: &dir, out: Path::new(path), range, reveal, replace, touches };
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
    let (rows, truncated, outside) = read_rows(&file, max_rows(), overlapping(job.range))?;
    let flows: Vec<Flow> = one_row_per_seq(rows)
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
    let bytes = sim_api_core::owner_files::write_owner_only(job.out, &file, job.replace)?;
    Ok(Report {
        bytes,
        warnings,
        extra: json!({"entries": report.entries, "clipped": report.clipped, "skipped": report.skipped + outside}),
    })
}

/// One row per `seq`: a WebSocket's flow is written at its upgrade and again, marked `closed`, when
/// it closes (#3307), and the closed row replaces the handshake's at its place. Rows without a
/// `seq` (recordings made before it was written) pass unchanged.
pub(super) fn one_row_per_seq(rows: Vec<Value>) -> Vec<Value> {
    let mut at: std::collections::HashMap<u64, usize> = std::collections::HashMap::new();
    let mut out: Vec<Value> = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(seq) = row["seq"].as_u64() else {
            out.push(row);
            continue;
        };
        match at.get(&seq) {
            Some(&i) if row["closed"].as_bool() == Some(true) => out[i] = row,
            Some(_) => {}
            None => {
                at.insert(seq, out.len());
                out.push(row);
            }
        }
    }
    out
}

/// Which rows overlap `range` by [`sim_recording::recording::events::overlaps`], the rule HAR uses: a row
/// spans from `t` to its `end` (a flow) or `t + d` (an event), else it is the instant `t`.
pub(super) fn overlapping(range: Option<(i64, i64)>) -> impl Fn(&Value) -> bool {
    let (from, to) = range.unwrap_or((i64::MIN, i64::MAX));
    move |row| {
        let Some(t) = row["t"].as_i64() else { return false };
        let end = row["end"].as_i64().unwrap_or_else(|| t.saturating_add(row["d"].as_i64().unwrap_or(0).max(0)));
        sim_recording::recording::events::overlaps(t, end, from, to)
    }
}

/// The rows of a track file as JSON that `keep` accepts, at most `max`; the flag says there were
/// more, and the count is the rows `keep` refused (not kept in memory, and not counted toward
/// `max`). Rows that aren't JSON are skipped.
pub(super) fn read_rows(file: &Path, max: usize, keep: impl Fn(&Value) -> bool) -> Result<(Vec<Value>, bool, usize), String> {
    let mut reader = TrackReader::open(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let (mut rows, mut at, mut refused, mut truncated) = (Vec::new(), None, 0, false);
    loop {
        let page = reader.range(i64::MIN, i64::MAX, 1024, at).map_err(|e| format!("{}: {e}", file.display()))?;
        for row in &page.rows {
            let Ok(value) = row.parse::<Value>() else { continue };
            if !keep(&value) {
                refused += 1;
                continue;
            }
            if rows.len() == max {
                truncated = true;
                continue;
            }
            rows.push(value);
        }
        match page.next {
            Some(next) => at = Some(next),
            None => return Ok((rows, truncated, refused)),
        }
    }
}

/// Every row of the track at `path` that `keep` accepts and that parses as `T` once `redact` has
/// been applied, and whether more than the cap were kept. A track the recording never wrote is empty.
pub(super) fn typed_rows<T: DeserializeOwned>(
    path: &Path,
    keep: impl Fn(&Value) -> bool,
    redact: impl Fn(&Value) -> Value,
) -> Result<(Vec<T>, bool), String> {
    if !path.is_file() {
        return Ok((Vec::new(), false));
    }
    let (rows, cut, _) = read_rows(path, max_rows(), keep)?;
    Ok((rows.iter().filter_map(|v| serde_json::from_value(redact(v)).ok()).collect(), cut))
}

/// `video/index.jsonl`'s sealed segments, a torn last line skipped; none when the video has no
/// segments (it was transcoded, or there is no video).
fn segments(dir: &Path) -> Vec<Segment> {
    let Ok(text) = std::fs::read_to_string(dir.join("video/index.jsonl")) else { return Vec::new() };
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| {
            Some(Segment {
                t_ns: v.get("t_ns")?.as_u64()?,
                end_ns: v.get("end_ns")?.as_u64()?,
                bytes: v.get("bytes").and_then(Value::as_u64).unwrap_or(0),
                idr_t_ns: v
                    .get("idr_t_ns")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_u64).collect())
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// A client's joined row as it leaves the host.
fn redact_joined(mut joined: Joined) -> Option<Joined> {
    joined.row = serde_json::from_value(redact::redact_client_row(&serde_json::to_value(&joined.row).ok()?)).ok()?;
    joined.end_data = joined.end_data.map(|data| redact::redact_client_row(&json!({"data": data}))["data"].take());
    Some(joined)
}

fn write_perfetto(job: &Job<'_>) -> Result<Report, String> {
    let (dir, redacted) = (job.dir, !job.reveal);
    let mut warnings = Vec::new();
    let keep = |v: &Value| v.clone();
    let at = overlapping(job.range);
    let (events, cut) =
        typed_rows::<Event>(&dir.join("events.jsonl"), &at, |v| if redacted { redact::redact_event_row(v) } else { keep(v) })?;
    if cut {
        warnings.push(format!("truncated:events: only the first {} rows of the range are in the file", max_rows()));
    }
    let mut logs = Vec::new();
    for track in log_tracks(job.manifest) {
        let path = inside(dir, &track.file)?;
        let (rows, cut) = typed_rows::<LogLine>(&path, &at, |v| if redacted { redact::redact_log_row(v) } else { keep(v) })?;
        if cut {
            warnings.push(format!("truncated:logs: only the first {} rows of the range are in the file", max_rows()));
        }
        logs.push((track.source.clone(), rows));
    }
    let (flows, cut) =
        typed_rows::<Flow>(
            &dir.join("network/flows.jsonl"),
            overlapping(job.range),
            |v| {
                if redacted { redact_flow_row(v) } else { keep(v) }
            },
        )?;
    if cut {
        warnings.push(format!("truncated:network: only the first {} rows of the range are in the file", max_rows()));
    }
    let (samples, cut) = typed_rows::<Sample>(&dir.join("perf/samples.jsonl"), &at, keep)?;
    if cut {
        warnings.push(format!("truncated:perf: only the first {} rows of the range are in the file", max_rows()));
    }
    let m = job.manifest;
    let mut client = Vec::new();
    for track in client_tracks(m) {
        let path = inside(dir, &track.file)?;
        // The whole track: an open row and the `end` that closes it may be on either side of the range.
        let (rows, cut) = typed_rows::<ClientRow>(&path, |_| true, keep)?;
        if cut {
            warnings.push(format!("truncated:client: only the first {} rows of `{}` are in the file", max_rows(), track.name));
        }
        let (from, to) = job.range.unwrap_or((i64::MIN, i64::MAX));
        let mut rows = client::join(rows, i64::try_from(end_of(m)).unwrap_or(i64::MAX));
        rows.retain(|j| sim_recording::recording::events::overlaps(j.t, j.end.unwrap_or(j.t), from, to));
        // Joined as they were recorded, then redacted: a row finds its end by its own id.
        if redacted {
            rows = rows.into_iter().filter_map(redact_joined).collect();
        }
        let label = track.label.as_ref().map(|l| format!(": {}", if redacted { redact::scrub_string(l) } else { l.clone() }));
        let name = format!("{}{}", track.name, label.unwrap_or_default());
        client.push((if redacted { redact::mask_home(&name, redact::Home::host()) } else { name }, rows));
    }
    let range = job.range.map_or_else(Range::default, |(from_ns, to_ns)| Range { from_ns, to_ns });
    let signposts = signposts(dir, m, range, &mut warnings);
    let rows = json!({"events": events.len(), "logs": logs.iter().map(|l| l.1.len()).sum::<usize>(), "flows": flows.len(), "samples": samples.len(), "signposts": signposts.len(), "client": client.iter().map(|c| c.1.len()).sum::<usize>()});
    let device = if m.device.name.is_empty() { &m.device.id } else { &m.device.name };
    // As in a bundle.
    if redacted && !m.attachments.is_empty() {
        warnings.push(attachments_omitted(m.attachments.len()));
    }
    let input = Input {
        device: if redacted { redact::mask_home(device, redact::Home::host()) } else { device.clone() },
        recording_id: m.id.clone(),
        clock: Some(m.clock.clone()),
        events,
        logs,
        flows,
        samples,
        signposts,
        client,
        attachments: if redacted { Vec::new() } else { m.attachments.clone() },
        segments: segments(dir),
    };
    let trace = perfetto_export::write_noting(&input, range, &mut warnings);
    let bytes = sim_api_core::owner_files::write_bytes_owner_only(job.out, &trace, job.replace)?;
    Ok(Report { bytes, warnings, extra: json!({"rows": rows}) })
}

/// The signpost collections attached to a recording.
fn collections(m: &Manifest) -> impl Iterator<Item = &Attachment> {
    m.attachments.iter().filter(|a| a.extra.get(SOURCE).is_some_and(|s| s == SIGNPOSTS))
}

/// Whether the recording has a signpost collection.
pub(super) fn has_signposts(m: &Manifest) -> bool {
    collections(m).next().is_some()
}

/// The signposts of every collection attached to the recording (#3305). A collection that can't be
/// read is a warning, not a failed read.
pub(super) fn all_signposts(dir: &Path, m: &Manifest, warnings: &mut Vec<String>) -> Vec<Signpost> {
    let mut out = Vec::new();
    for a in collections(m) {
        let read = || -> Result<Vec<Signpost>, String> {
            let path = inside(dir, &a.path)?;
            if std::fs::metadata(&path).map_err(|e| e.to_string())?.len() > MAX_BYTES {
                return Err(format!("it is over {} MB", MAX_BYTES >> 20));
            }
            let trace = sim_core::perfetto::read(&std::fs::read(&path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            Ok(perfetto_export::signposts(&trace, m.clock.origin_mono_ns))
        };
        match read() {
            Ok(rows) => out.extend(rows),
            Err(e) => warnings.push(format!("unreadable:signposts: {}: {e}", a.path)),
        }
    }
    out
}

/// The signposts an export of `range` holds: those that overlap it, at most [`max_rows`].
fn signposts(dir: &Path, m: &Manifest, range: Range, warnings: &mut Vec<String>) -> Vec<Signpost> {
    let mut out = all_signposts(dir, m, warnings);
    out.retain(|s| range.overlaps(s.t, s.end.unwrap_or(s.t)));
    if out.len() > max_rows() {
        out.sort_by_key(|s| s.t);
        out.truncate(max_rows());
        warnings.push(format!("truncated:signposts: only the first {} rows of the range are in the file", max_rows()));
    }
    out
}

/// `automobile_plan` (#1070): the input events (and app launches) as an AutoMobile plan ([`sim_recording::recording::plan_export`]).
fn write_automobile_plan(job: &Job<'_>) -> Result<Report, String> {
    let redacted = !job.reveal;
    let at = overlapping(job.range);
    let (events, cut) = typed_rows::<Event>(
        &job.dir.join("events.jsonl"),
        // The app track's launches and terminations are steps too (#4189).
        |v| (v["track"] == "input" || v["track"] == "app") && at(v),
        |v| if redacted { redact::redact_event_row(v) } else { v.clone() },
    )?;
    let m = job.manifest;
    let opts = plan_export::Options {
        name: m.id.clone(),
        platform: m.device.platform,
        form_factor: m.device.form_factor,
        scale: m.device.screen.as_ref().map_or(1.0, |s| s.scale),
        redacted,
    };
    let plan = plan_export::build(&events, &opts)?;
    let mut warnings = Vec::new();
    if cut {
        warnings.push(format!("truncated:events: only the first {} rows of the range are in the file", max_rows()));
    }
    if plan.withheld > 0 {
        warnings.push(format!(
            "redacted_text: {} step(s) carry a placeholder and don't run as is; export with `reveal` for the content",
            plan.withheld
        ));
    }
    let bytes = sim_api_core::owner_files::write_bytes_owner_only(job.out, plan.yaml.as_bytes(), job.replace)?;
    Ok(Report { bytes, warnings, extra: json!({"steps": plan.steps, "skipped": plan.skipped}) })
}
