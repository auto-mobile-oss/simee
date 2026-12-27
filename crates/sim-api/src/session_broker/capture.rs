//! `session_open {artifacts: {capture}}` (#4283): crashes, logs and a recording for the whole session.
//!
//! The open notes where the device's feeds stand (`failures_watch`'s and `logs_watch`'s cursors) and
//! starts the recording; the close, before the device is reset, reads what came after into the
//! artifact directory and lists the crashes as the manifest's `incidents`. The cursors are in the
//! session's record, so any process can close it, and nothing polls meanwhile: what the device
//! itself dropped by then is missed, which `warnings` says when the feed does.
//!
//! - iOS's `logs_watch` drops a stream nobody reads for 5 minutes, so its log is read by time
//!   (`logs {since}`).
//! - macOS files a crash report seconds after the crash, so a `session_close` on iOS waits
//!   [`REPORT_WAIT_MS`] for one when none has come.
//! - A recording lives in the process that opened the session: opened with one that exits (the CLI),
//!   it ends there.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::broker::artifacts::Capture;
use sim_core::platform::Platform;

use super::{Methods, Record, saved, str_param};

/// How long a close on iOS waits for a first crash report: macOS took 20 s to file one.
const REPORT_WAIT_MS: u64 = 25_000;

/// The most pages of 2000 lines one close reads: a device can log faster than it is read.
const LOG_PAGES: usize = 500;

/// What a session captures, as it was started.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Started {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failures: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    logs: Option<Logs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recording: Option<String>,
    /// What couldn't be started.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Logs {
    Cursor(String),
    SinceMs(u64),
}

impl Started {
    /// Nothing, and why.
    pub fn nothing(why: &str) -> Started {
        Started { warnings: vec![why.to_owned()], ..Started::default() }
    }
}

/// What a session captured.
#[derive(Debug, Default)]
pub(super) struct Captured {
    pub incidents: Vec<Value>,
    pub warnings: Vec<String>,
}

/// Starts `capture` on a session's device. What can't start is a warning: the session is open.
pub(super) fn start(t: &mut dyn Methods, device: &str, platform: Platform, owner: &str, capture: &[Capture], now_ms: u64) -> Started {
    let mut on = Started::default();
    let cursor = |t: &mut dyn Methods, method: &str| {
        let got = t.call(method, &json!({"device": device}))?;
        str_param(&got, "cursor").map(str::to_owned).ok_or_else(|| format!("{method} answered no cursor"))
    };
    for c in capture {
        let started = match c {
            Capture::Crashes => cursor(t, "failures_watch").map(|c| on.failures = Some(c)),
            Capture::Logs if platform == Platform::Ios => {
                on.logs = Some(Logs::SinceMs(now_ms));
                Ok(())
            }
            Capture::Logs => cursor(t, "logs_watch").map(|c| on.logs = Some(Logs::Cursor(c))),
            // The session's end stops it, not a lease nobody renews.
            Capture::Recording => t
                .call("record_start", &json!({"device": device, "owner": owner, "lease_s": 0, "logs": false}))
                .map(|r| on.recording = str_param(&r, "id").map(str::to_owned)),
        };
        if let Err(e) = started {
            on.warnings.push(format!("{}: {e}", name(*c)));
        }
    }
    on
}

fn name(c: Capture) -> &'static str {
    match c {
        Capture::Crashes => "crashes",
        Capture::Logs => "logs",
        Capture::Recording => "recording",
    }
}

/// Reads what was captured on `r`'s device into `dir`. `wait`: a client closes the session and can
/// wait for a report.
pub(super) fn finish(t: &mut dyn Methods, dir: &Path, r: &Record, on: &Started, wait: bool) -> Captured {
    let mut got = Captured { incidents: Vec::new(), warnings: on.warnings.clone() };
    let device = r.device.as_str();
    recording(t, dir, &r.owner, on, &mut got.warnings);
    if let Some(cursor) = &on.failures
        && let Err(e) = crashes(t, dir, device, cursor, if wait && r.platform == Platform::Ios { REPORT_WAIT_MS } else { 0 }, &mut got)
    {
        got.warnings.push(format!("crashes: {e}"));
    }
    if let Some(from) = &on.logs
        && let Err(e) = logs(t, dir, device, from, &mut got.warnings)
    {
        got.warnings.push(format!("logs: {e}"));
    }
    got
}

/// Stops the session's recording and leaves its MP4 in `dir`.
fn recording(t: &mut dyn Methods, dir: &Path, owner: &str, on: &Started, warnings: &mut Vec<String>) {
    let Some(id) = &on.recording else { return };
    // A call in the session leaves the MP4 itself. One whose process is gone can't be stopped here
    // and has ended: what it left is exported all the same.
    let stopped = t.call("record_stop", &json!({"id": id, "owner": owner}));
    if stopped.as_ref().is_ok_and(|r| str_param(r, "path").is_some()) {
        return;
    }
    if let Err(e) = saved::mp4(dir, id, &mut |p| t.call("recording_export", p)) {
        warnings.push(format!("recording: {}", stopped.err().map_or_else(|| e.clone(), |s| format!("{s}; {e}"))));
    }
}

/// What a session leaves whose device is gone: its recording, and that it was lost.
pub(super) fn lost(t: &mut dyn Methods, dir: &Path, r: &Record, on: &Started, now_ms: u64) -> Captured {
    let mut got = Captured { incidents: vec![json!({"kind": "device_lost", "at_ms": now_ms})], warnings: on.warnings.clone() };
    recording(t, dir, &r.owner, on, &mut got.warnings);
    if on.failures.is_some() || on.logs.is_some() {
        got.warnings.push("the device is gone: its crashes and logs weren't read".into());
    }
    got
}

fn crashes(t: &mut dyn Methods, dir: &Path, device: &str, cursor: &str, wait_ms: u64, got: &mut Captured) -> Result<(), String> {
    let feed = t.call("failures_watch", &json!({"device": device, "cursor": cursor, "wait_ms": wait_ms}))?;
    for (i, failure) in feed["failures"].as_array().into_iter().flatten().enumerate() {
        let mut incident = failure.clone();
        let report = incident.as_object_mut().and_then(|o| o.remove("report"));
        let kind = str_param(failure, "kind").unwrap_or("crash");
        let who = str_param(failure, "process").unwrap_or("unknown");
        // iOS's `path` is the host's own copy, whose extension says what it is.
        let ext = str_param(failure, "path").and_then(|p| Path::new(p).extension()?.to_str()).unwrap_or("txt");
        let rel = saved::plain(&format!("{:03}-{kind}-{who}.{ext}", i + 1));
        let rel = format!("crashes/{rel}");
        match report.as_ref().and_then(Value::as_str).map(|text| saved::write(dir, &rel, text.as_bytes())) {
            Some(Ok(_)) => incident["file"] = json!(rel),
            Some(Err(e)) => got.warnings.push(format!("crashes: {e}")),
            None => {}
        }
        got.incidents.push(incident);
    }
    if feed["missed_possible"] == true {
        got.warnings.push("crashes: the device or the host dropped reports before the close, so some may be missing".into());
    }
    if let Some(why) = str_param(&feed, "incomplete") {
        got.warnings.push(format!("crashes: {why}"));
    }
    Ok(())
}

fn logs(t: &mut dyn Methods, dir: &Path, device: &str, from: &Logs, warnings: &mut Vec<String>) -> Result<(), String> {
    let mut text = String::new();
    let mut add = |lines: &Value| {
        for line in lines.as_array().into_iter().flatten().filter_map(Value::as_str) {
            text.push_str(line);
            text.push('\n');
        }
    };
    match from {
        Logs::SinceMs(at) => {
            let got = t.call("logs", &json!({"device": device, "since": at}))?;
            add(if got.is_array() { &got } else { &got["lines"] });
        }
        Logs::Cursor(cursor) => {
            let mut cursor = cursor.clone();
            for page in 0.. {
                let got = t.call("logs_watch", &json!({"device": device, "cursor": cursor}))?;
                add(&got["lines"]);
                match str_param(&got, "cursor") {
                    Some(next) if got["more"] == true && page < LOG_PAGES => cursor = next.to_owned(),
                    Some(_) if got["more"] == true => {
                        warnings.push(format!("logs: only the first {} pages were read", LOG_PAGES + 1));
                        break;
                    }
                    _ => break,
                }
            }
        }
    }
    saved::write(dir, "logs/device.log", text.as_bytes()).map(drop)
}
