//! A recording's network flows as a HAR 1.2 file (#1069, design: docs/design/record-playback.md,
//! sections 6 and 8): the pure half of `recording_export {format: "har"}`.
//!
//! The format is the HAR 1.2 draft browsers' network panels import. Every field it requires is
//! written: `startedDateTime` a parseable date, numeric `time`, `timings.send`/`wait`/`receive`,
//! `status`, `headersSize`, `bodySize` and `content.size` (`-1` where unknown, as the format
//! allows).
//!
//! - **Wall time.** A flow's `t` is nanoseconds from the manifest's origin; its `startedDateTime`
//!   is that instant through the clock's snapshots ([`Clock::map`]), so a host that slept or
//!   stepped its wall clock during the take still dates each flow as the host did.
//! - **Secrets.** A flow line's headers and URL are redacted by the caller before they get here
//!   (the same rules `recording_events` applies); [`Options::redacted`] only says so in
//!   `log._simee`, and a comment. A line holds no bodies, so none is written: sizes stay.
//! - **Range.** [`Options::range`] keeps the flows that overlap it; one that starts before it or
//!   ends after it is clipped to it (its start and `time`) and marked `_simee.clipped`.
//! - **Timing of a cut flow.** `wait` is the first-byte delay minus what the cut took off the front.
//! - **Headers.** A flow line's one header map is the request's; no response headers are kept.
//!
//! simee's own fields start with `_`, as the format requires of custom fields.

use serde_json::{Value, json};

use super::Clock;
use super::events::Flow;

/// What to put in the file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// The flows' headers and URLs went through the redaction rules (stated in the file).
    pub redacted: bool,
    /// Keep what overlaps `[from_ns, to_ns)` on the recording clock.
    pub range: Option<(i64, i64)>,
}

/// What the export holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub entries: usize,
    /// Entries cut to the range.
    pub clipped: usize,
    /// Flows outside the range, or without a URL.
    pub skipped: usize,
}

/// The HAR of `flows` (the recording's `network/flows.jsonl`, in file order) from `device`;
/// `version` is the creator's (simee's).
pub fn build(flows: &[Flow], clock: &Clock, device: &str, version: &str, opts: &Options) -> (Value, Report) {
    let map = clock.map();
    let wall_ms = |t_ns: i64| {
        let mono = clock.origin_mono_ns.saturating_add_signed(t_ns);
        let unix_ns = map.mono_to_wall(mono).unwrap_or_else(|| clock.origin_unix_ns.saturating_add_signed(t_ns));
        unix_ns / 1_000_000
    };
    let mut report = Report::default();
    let mut rows: Vec<(i64, Value)> = Vec::new();
    for f in flows {
        let end = f.end.max(f.t);
        let (from, to) = opts.range.unwrap_or((i64::MIN, i64::MAX));
        // A flow overlaps the range when it starts before the range ends and ends after it starts.
        let overlaps = super::events::overlaps(f.t, f.end, from, to);
        if f.url.is_empty() || !overlaps {
            report.skipped += 1;
            continue;
        }
        let (start, stop) = (f.t.max(from), end.min(to));
        let clipped = start != f.t || stop != end;
        report.clipped += usize::from(clipped);
        rows.push((start, entry(f, wall_ms(start), start, stop, clipped)));
    }
    rows.sort_by_key(|(t, _)| *t);
    report.entries = rows.len();
    let entries: Vec<Value> = rows.into_iter().map(|(_, e)| e).collect();
    let mut log = json!({
        "version": "1.2",
        "creator": {"name": "simee", "version": version},
        "entries": entries,
        "_simee": {
            "device": device,
            "entries": report.entries,
            "clipped": report.clipped,
            "skipped": report.skipped,
            "redacted": opts.redacted,
            "bodies": false,
            "range": opts.range.map(|(from, to)| json!({"from_ns": from, "to_ns": to})),
        },
    });
    let comment = comment(opts, &report);
    if !comment.is_empty() {
        log["comment"] = comment.into();
    }
    (json!({"log": log}), report)
}

fn comment(opts: &Options, r: &Report) -> String {
    let mut parts = vec!["bodies are not recorded (sizes are kept)".to_owned()];
    if opts.redacted {
        parts.push("credential headers and secret query values read [redacted]".into());
    }
    if r.clipped > 0 {
        parts.push(format!("{} flow{} cut to the exported range", r.clipped, if r.clipped == 1 { "" } else { "s" }));
    }
    let mut text = parts.join("; ");
    text.push('.');
    text[..1].make_ascii_uppercase();
    text
}

fn entry(f: &Flow, started_ms: u64, start: i64, stop: i64, clipped: bool) -> Value {
    let time_ms = (stop - start) as f64 / 1e6;
    // The first byte's delay was measured from the flow's own start: a flow cut at its front has less of it left.
    let cut_ms = (start - f.t) as f64 / 1e6;
    let wait = f.ttfb_ms.filter(|w| *w >= 0.0).map_or(time_ms, |w| (w - cut_ms).max(0.0)).min(time_ms);
    let version = f.http_version.as_deref().filter(|v| !v.is_empty()).unwrap_or("HTTP/1.1");
    let status = f.status.unwrap_or(0);
    let size = |n: u64| i64::try_from(n).unwrap_or(-1);
    let headers: Vec<Value> = f.headers.iter().map(|(n, v)| json!({"name": n, "value": v})).collect();
    let content_type = f.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case("content-type")).map(|(_, v)| v.as_str());
    json!({
        "startedDateTime": iso8601(started_ms),
        "time": time_ms,
        "request": {
            "method": f.method,
            "url": f.url,
            "httpVersion": version,
            "cookies": [],
            "headers": headers,
            "queryString": query(&f.url),
            "headersSize": -1,
            "bodySize": size(f.bytes_out),
        },
        "response": {
            "status": status,
            "statusText": reason(status),
            "httpVersion": version,
            "cookies": [],
            "headers": [],
            "content": {"size": size(f.bytes_in), "mimeType": ""},
            "redirectURL": "",
            "headersSize": -1,
            "bodySize": size(f.bytes_in),
        },
        "cache": {},
        "timings": {"blocked": -1, "dns": -1, "connect": -1, "send": 0, "wait": wait, "receive": time_ms - wait, "ssl": -1},
        "_simee": {"clipped": clipped, "request_content_type": content_type},
    })
}

/// The URL's query as name/value pairs, as written (not percent-decoded).
fn query(url: &str) -> Vec<Value> {
    let Some((_, q)) = url.split('#').next().unwrap_or_default().split_once('?') else { return Vec::new() };
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (n, v) = p.split_once('=').unwrap_or((p, ""));
            json!({"name": n, "value": v})
        })
        .collect()
}

/// Unix milliseconds as ISO 8601 in UTC with milliseconds (`2026-11-29T12:00:00.123Z`).
pub fn iso8601(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let t = secs.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", t / 3600, t / 60 % 60, t % 60, ms % 1000)
}

/// The civil date of a day count since 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The standard reason phrase for a status, or "" for one without (and for 0, no response).
fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

#[cfg(test)]
mod tests;
