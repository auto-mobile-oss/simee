//! `recording_events` (#1050, design: docs/design/record-playback.md section 6, "Paging"): a page
//! of one track's rows, in time order, through [`TrackReader`] and its seek index.
//!
//! A cursor is `<t_ns>:<line>` ([`Cursor`]), which a page hands back as `next_cursor` and a call
//! takes as `cursor`: forward, the next page starts strictly after it; with `reverse`, the page is
//! the newest rows strictly before it (still in ascending order), so a pane pages both ways from
//! the playhead. `q` and the redaction are applied to a row before it counts toward `limit`, so a
//! page is full whenever the track has that many matching rows.
//!
//! Rows leave the host redacted unless `reveal` ([`sim_core::redact`], and the HAR rules for a
//! flow): `q` searches the row as it is returned, so a search can't confirm a secret's value.
//!
//! The `signposts` track (#3305) isn't a file: its rows are read from the traces of the signpost
//! collections attached to the recording, each call, and paged as a file's are.

use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};
use sim_core::redact;
use sim_recording::recording::track::{Cursor, MemoryTrack, Page, TrackReader};
use sim_recording::recording::{ClientTrack, LogTrack, Manifest};

use super::{Recorders, export, need_id};
use crate::params::{need_str, opt_bool, str_param};
use crate::stream::opt_int;

/// Rows in a page when `limit` isn't given, and the most one page holds.
const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 1000;
/// Rows read from the track at a time while looking for those that match.
const BATCH: usize = 256;
/// The most rows one call examines looking for matches of `q`: a search that finds few in a long
/// track ends here with a `next_cursor` to go on from, rather than reading the whole file.
pub(super) const MAX_SCAN: usize = 50_000;

/// The tracks of a recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Track {
    Events,
    Logs,
    Network,
    Perf,
    Signposts,
    /// Rows the program driving the device added (#6296), one file per track.
    Client,
}

impl Track {
    pub(super) fn parse(name: &str) -> Result<Track, String> {
        Ok(match name {
            "events" => Track::Events,
            "logs" => Track::Logs,
            "network" => Track::Network,
            "perf" => Track::Perf,
            "signposts" => Track::Signposts,
            "client" => Track::Client,
            other => return Err(format!("`track` is events, logs, network, perf, signposts or client, not `{other}`")),
        })
    }

    fn name(self) -> &'static str {
        match self {
            Track::Events => "events",
            Track::Logs => "logs",
            Track::Network => "network",
            Track::Perf => "perf",
            Track::Signposts => "signposts",
            Track::Client => "client",
        }
    }

    /// Whether its rows can hold a secret: samples are numbers, and a signpost's name and category
    /// are literals in the code that posts it (its message isn't kept).
    fn redacts(self) -> bool {
        !matches!(self, Track::Perf | Track::Signposts)
    }
}

/// Where a call's rows come from.
enum Rows {
    File(PathBuf, TrackReader),
    Memory(MemoryTrack),
}

impl Rows {
    fn page(&mut self, from: i64, to: i64, reverse: bool, at: Option<Cursor>) -> Result<Page, String> {
        match self {
            Rows::File(path, r) => if reverse { r.range_rev(from, to, BATCH, at) } else { r.range(from, to, BATCH, at) }
                .map_err(|e| format!("{}: {e}", path.display())),
            Rows::Memory(m) => Ok(if reverse { m.range_rev(from, to, BATCH, at) } else { m.range(from, to, BATCH, at) }),
        }
    }
}

/// The signposts track: the rows of every collection attached to the recording, and why one is
/// missing from them. An error when none can be read.
fn signpost_rows(dir: &Path, manifest: &Manifest) -> Result<(MemoryTrack, Vec<String>), String> {
    if !export::has_signposts(manifest) {
        return Err("the recording has no signposts track: `signposts {action: stop}` while it records adds one".into());
    }
    let mut warnings = Vec::new();
    let rows = export::all_signposts(dir, manifest, &mut warnings);
    if rows.is_empty()
        && let Some(why) = warnings.first()
    {
        return Err(why.clone());
    }
    let lines = rows.iter().filter_map(|s| Some((s.t, serde_json::to_vec(s).ok()?)));
    Ok((MemoryTrack::new(lines), warnings))
}

/// `<t_ns>:<line>` as a cursor.
fn parse_cursor(text: &str) -> Result<Cursor, String> {
    text.split_once(':')
        .and_then(|(t, line)| Some(Cursor { t_ns: t.parse().ok()?, line: line.parse().ok()? }))
        .ok_or_else(|| format!("`{text}` isn't a cursor (`<t_ns>:<line>`, as `next_cursor` gives it)"))
}

fn format_cursor(c: Cursor) -> String {
    format!("{}:{}", c.t_ns, c.line)
}

/// A manifest's file name as a path under the recording, refused when it climbs out of it.
pub(super) fn inside(dir: &Path, file: &str) -> Result<PathBuf, String> {
    let rel = Path::new(file);
    if rel.components().all(|c| matches!(c, Component::Normal(_))) && !file.is_empty() {
        Ok(dir.join(rel))
    } else {
        Err(format!("`{file}` isn't a file inside the recording"))
    }
}

/// The recording's client tracks (#6296). A manifest made elsewhere may name another track's file as one, whose
/// rows would then be redacted by the wrong rules: such an entry is none.
pub(super) fn client_tracks(m: &Manifest) -> impl Iterator<Item = &ClientTrack> {
    m.tracks.client.iter().filter(|t| t.file.starts_with("client/"))
}

/// The recording's log tracks: as with [`client_tracks`], an entry that names another track's file is none.
pub(super) fn log_tracks(m: &Manifest) -> impl Iterator<Item = &LogTrack> {
    m.tracks.logs.iter().filter(|t| t.file.starts_with("logs/"))
}

/// The track file a call reads, and the log source or client track it chose.
fn track_file(manifest: &Manifest, dir: &Path, track: Track, source: Option<&str>) -> Result<(PathBuf, Option<String>), String> {
    if source.is_some() && !matches!(track, Track::Logs | Track::Client) {
        return Err("`source` names a log file or a client's track: it applies to the `logs` and `client` tracks only".into());
    }
    match track {
        Track::Events => Ok((dir.join("events.jsonl"), None)),
        Track::Network => Ok((dir.join("network/flows.jsonl"), None)),
        Track::Perf => Ok((dir.join("perf/samples.jsonl"), None)),
        Track::Signposts => Err("the signposts track has no file of its own".into()),
        Track::Logs | Track::Client => {
            let (what, files): (_, Vec<(&str, &str)>) = if track == Track::Logs {
                ("log source", log_tracks(manifest).map(|l| (l.source.as_str(), l.file.as_str())).collect())
            } else {
                ("client track", client_tracks(manifest).map(|c| (c.name.as_str(), c.file.as_str())).collect())
            };
            let names = || files.iter().map(|(name, _)| *name).collect::<Vec<_>>().join(", ");
            let (name, file) = match (source, files.as_slice()) {
                (_, []) => return Err(format!("the recording has no {} track", track.name())),
                (None, [only]) => only,
                (None, _) => return Err(format!("the recording has several {what}s ({}): pass `source`", names())),
                (Some(s), _) => files.iter().find(|(name, _)| *name == s).ok_or_else(|| format!("no {what} `{s}` (it has {})", names()))?,
            };
            Ok((inside(dir, file)?, Some((*name).to_owned())))
        }
    }
}

/// The text `q` searches in a row.
fn row_text(track: Track, row: &Value) -> String {
    let text = |key: &str| row.get(key).map_or_else(String::new, |v| v.as_str().map_or_else(|| v.to_string(), str::to_owned));
    match track {
        Track::Events => format!("{} {} {}", text("type"), text("src"), row.get("args").map_or_else(String::new, Value::to_string)),
        Track::Logs => format!("{} {}", text("tag"), text("msg")),
        Track::Network => format!("{} {} {}", text("method"), text("url"), text("status")),
        Track::Perf => text("m"),
        Track::Signposts => format!("{} {}", text("name"), text("category")),
        Track::Client => ["kind", "id", "title", "role", "level", "source", "body", "args", "result", "error", "data"].map(text).join(" "),
    }
}

/// A flow row as it leaves the host: the URL's secret query values and every credential header
/// replaced, as `network_har` writes them ([`sim_netshape::capture`]).
pub(super) fn redact_flow_row(row: &Value) -> Value {
    let mut out = row.clone();
    let Some(fields) = out.as_object_mut() else { return out };
    if let Some(Value::String(url)) = fields.get_mut("url") {
        *url = sim_netshape::capture::redact_url(url);
    }
    if let Some(Value::Object(headers)) = fields.get_mut("headers") {
        let pairs: Vec<(String, String)> =
            headers.iter().map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), str::to_owned))).collect();
        *headers = sim_netshape::capture::redact(&pairs).into_iter().map(|(k, v)| (k, Value::String(v))).collect();
    }
    out
}

fn redact_row(track: Track, row: &Value) -> Value {
    match track {
        Track::Events => redact::redact_event_row(row),
        Track::Logs => redact::redact_log_row(row),
        Track::Network => redact_flow_row(row),
        Track::Client => redact::redact_client_row(row),
        Track::Perf | Track::Signposts => row.clone(),
    }
}

impl Recorders {
    /// `recording_events`.
    pub(super) fn events(&self, p: &Value) -> Result<Value, String> {
        self.events_scanning(p, MAX_SCAN)
    }

    /// `events` with the most rows one call examines as a parameter, so a test checks the limit on a short track.
    pub(super) fn events_scanning(&self, p: &Value, max_scan: usize) -> Result<Value, String> {
        // The id is checked last: the schema test reads each required parameter before it.
        let track = Track::parse(need_str(p, "track")?)?;
        let limit = match opt_int(p, "limit")? {
            None => DEFAULT_LIMIT,
            Some(0) => return Err("`limit` is at least 1".into()),
            Some(n) => usize::try_from(n).unwrap_or(MAX_LIMIT).min(MAX_LIMIT),
        };
        let clamp = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        let from = opt_int(p, "from_ns")?.map_or(0, clamp);
        let to = opt_int(p, "to_ns")?.map_or(i64::MAX, clamp);
        let cursor = str_param(p, "cursor").map(parse_cursor).transpose()?;
        let reverse = opt_bool(p, "reverse")?.unwrap_or(false);
        let reveal = opt_bool(p, "reveal")?.unwrap_or(false);
        let query = str_param(p, "q").filter(|q| !q.is_empty()).map(str::to_lowercase);

        let id = need_id(p)?;
        let (device, manifest) = self.read(id)?;
        let dir = self.store.dir(&device, id).map_err(|e| e.to_string())?;
        let wanted = str_param(p, "source");
        let (mut reader, source, warnings) = if track == Track::Signposts && wanted.is_none() {
            let (rows, warnings) = signpost_rows(&dir, &manifest)?;
            (Rows::Memory(rows), None, warnings)
        } else {
            let (path, source) = track_file(&manifest, &dir, track, wanted)?;
            let reader = match TrackReader::open(&path) {
                Ok(reader) => reader,
                // A track the recording never wrote reads as empty only where a take always has one.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && track == Track::Events => {
                    return Ok(page_json(id, track, source, Vec::new(), None, reveal));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(format!("the recording has no {} track", track.name())),
                Err(e) => return Err(format!("{}: {e}", path.display())),
            };
            (Rows::File(path, reader), source, Vec::new())
        };

        let mut rows: Vec<(Cursor, Value)> = Vec::new();
        let mut more = false;
        let mut scanned = 0usize;
        let mut last_scanned = None;
        let mut at = cursor;
        'pages: loop {
            let page = reader.page(from, to, reverse, at)?;
            let ordered: Box<dyn Iterator<Item = &sim_recording::recording::track::Row>> =
                if reverse { Box::new(page.rows.iter().rev()) } else { Box::new(page.rows.iter()) };
            for row in ordered {
                if scanned == max_scan {
                    more = true;
                    break 'pages;
                }
                scanned += 1;
                last_scanned = Some(row.cursor);
                let Ok(parsed) = row.parse::<Value>() else { continue };
                let shown = if reveal { parsed } else { redact_row(track, &parsed) };
                if query.as_ref().is_some_and(|q| !row_text(track, &shown).to_lowercase().contains(q)) {
                    continue;
                }
                if rows.len() == limit {
                    more = true;
                    break 'pages;
                }
                rows.push((row.cursor, shown));
            }
            match page.next {
                Some(next) => at = Some(next),
                None => break,
            }
        }
        if reverse {
            rows.reverse();
        }
        // Where the next call goes on: after the last row going forward, before the first going back.
        // When the scan limit ended the call the next page goes on from the last row examined, which
        // can be past the last row returned (or no row was).
        let next = if more && scanned == max_scan && rows.len() < limit {
            last_scanned
        } else {
            more.then(|| if reverse { rows.first() } else { rows.last() }).flatten().map(|(c, _)| *c)
        };
        let mut out = page_json(id, track, source, rows, next, reveal);
        if !warnings.is_empty() {
            out["warnings"] = json!(warnings);
        }
        Ok(out)
    }
}

fn page_json(id: &str, track: Track, source: Option<String>, rows: Vec<(Cursor, Value)>, next: Option<Cursor>, reveal: bool) -> Value {
    let mut out = json!({
        "id": id,
        "track": track.name(),
        "rows": rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>(),
        "next_cursor": next.map(format_cursor),
        "redacted": !reveal && track.redacts(),
    });
    if let Some(source) = source {
        out["source"] = json!(source);
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_cursor_round_trips_and_a_bad_one_says_what_it_should_be() {
        let c = Cursor { t_ns: 1_500_000_000, line: 2 };
        assert_eq!(parse_cursor(&format_cursor(c)), Ok(c));
        for bad in ["", "7", "a:b", "7:", ":1", "7:-1"] {
            assert!(parse_cursor(bad).unwrap_err().contains("<t_ns>:<line>"), "{bad}");
        }
    }

    #[test]
    fn a_track_file_stays_inside_the_recording() {
        let dir = Path::new("/r/rec");
        assert_eq!(inside(dir, "logs/logcat.jsonl"), Ok(PathBuf::from("/r/rec/logs/logcat.jsonl")));
        for bad in ["../x", "/etc/passwd", "logs/../../x", ""] {
            assert!(inside(dir, bad).is_err(), "{bad}");
        }
    }
}
