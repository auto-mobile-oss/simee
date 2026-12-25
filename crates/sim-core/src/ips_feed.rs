//! `failures_watch` on iOS (#4241): the crash reports (`.ips`) the host keeps for a simulator, as a
//! long poll that holds no state on the host. The cursor is the newest report's file time and the
//! names of the reports filed in the seconds before it: file times can tie, and a report can appear
//! (ReportCrash renames it when it is whole) after one with a later time. The next call answers what
//! came after it, oldest first. Android's feed is [`crate::failure_feed`].

use serde_json::{Value, json};

use crate::failure_group::{IosCrash, body};

const PREFIX: &str = "i1|";

/// How long before the newest report's time an unseen one is still new.
const OVERLAP_MS: u64 = 10_000;

/// One report file of a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub path: String,
    /// When the file was written, milliseconds since 1970.
    pub written_ms: u64,
}

impl File {
    fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

/// Where a caller's reading of the feed stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    /// The newest report's time; 0 before there was one.
    pub at_ms: u64,
    /// The names of the reports seen in the [`OVERLAP_MS`] up to `at_ms`, sorted.
    pub seen: Vec<String>,
}

impl Cursor {
    pub fn parse(text: &str) -> Result<Cursor, String> {
        let bad = || format!("`cursor` {text:?} isn't one an iOS `failures_watch` answered; call without a cursor to start");
        let (at, names) = text.strip_prefix(PREFIX).and_then(|rest| rest.split_once('|')).ok_or_else(bad)?;
        Ok(Cursor { at_ms: at.parse().map_err(|_| bad())?, seen: serde_json::from_str(names).map_err(|_| bad())? })
    }

    pub fn encode(&self) -> String {
        format!("{PREFIX}{}|{}", self.at_ms, json!(self.seen))
    }
}

/// What a poll answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// The reports after the cursor, oldest first.
    pub new: Vec<File>,
    pub cursor: Cursor,
    /// Every report left is newer than the cursor, so ones between may have been pruned unread.
    pub gap: bool,
}

/// The reports of `all` (any order) after `cursor`. Without a cursor none is answered: the call only
/// says where the feed stands.
pub fn page(mut all: Vec<File>, cursor: Option<&Cursor>) -> Page {
    all.sort_by(|a, b| (a.written_ms, a.name()).cmp(&(b.written_ms, b.name())));
    let from = cursor.cloned().unwrap_or_default();
    let at_ms = all.last().map_or(0, |f| f.written_ms).max(from.at_ms);
    let since = at_ms.saturating_sub(OVERLAP_MS);
    // A name the last cursor held stays while its report does and is still in the overlap.
    let seen = all.iter().filter(|f| f.written_ms >= since).map(|f| f.name().to_owned()).collect::<std::collections::BTreeSet<_>>();
    let next = Cursor { at_ms, seen: seen.into_iter().collect() };
    if cursor.is_none() {
        return Page { new: Vec::new(), cursor: next, gap: false };
    }
    let gap = from.at_ms > 0 && all.first().is_some_and(|f| f.written_ms > from.at_ms);
    let floor = from.at_ms.saturating_sub(OVERLAP_MS);
    let new = all
        .into_iter()
        .filter(|f| f.written_ms > from.at_ms || (f.written_ms >= floor && from.at_ms > 0 && !from.seen.iter().any(|s| s == f.name())))
        .collect();
    Page { new, cursor: next, gap }
}

/// One report as the feed answers it, in Android's shape, with the report's `path` on the host.
/// `kind` is `watchdog` for an app the system killed for not answering in time (`0x8badf00d`), else
/// `crash`; `tag` is the report's `bug_type`.
pub fn failure(path: &str, text: &str) -> Value {
    let crash = IosCrash::parse(text);
    let header = text.lines().next().and_then(|l| serde_json::from_str::<Value>(l).ok()).unwrap_or_default();
    let body = body(text).unwrap_or_default();
    let package = header["bundleID"].as_str().or_else(|| body["bundleInfo"]["CFBundleIdentifier"].as_str());
    let tag = header["bug_type"].as_str().or_else(|| body["bug_type"].as_str()).unwrap_or("");
    json!({
        "at": crash.time,
        "kind": if watchdog(&body) { "watchdog" } else { "crash" },
        "tag": tag,
        "process": crash.process,
        "pid": body["pid"].as_u64(),
        "package": package,
        "summary": summary(&body).or_else(|| text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('{')).map(str::to_owned)),
        "report": text,
        "path": path,
    })
}

/// `0x8badf00d`, the code FrontBoard ends an app with that missed a launch, scene or exit deadline.
fn watchdog(body: &Value) -> bool {
    body["termination"]["code"].as_u64() == Some(0x8bad_f00d)
}

/// `EXC_CRASH (SIGABRT): Abort trap: 6: abort() called`: the exception, how the process ended and
/// what it said as it did.
fn summary(body: &Value) -> Option<String> {
    let exception = &body["exception"];
    let mut line = match (exception["type"].as_str(), exception["signal"].as_str()) {
        (Some(t), Some(s)) => format!("{t} ({s})"),
        (Some(one), None) | (None, Some(one)) => one.to_owned(),
        (None, None) => String::new(),
    };
    let first = |v: &Value| v.as_array().and_then(|a| a.first()).and_then(Value::as_str).map(str::to_owned);
    let said = body["asi"].as_object().and_then(|libraries| libraries.values().find_map(first));
    let ended = first(&body["termination"]["reasons"]).or_else(|| body["termination"]["indicator"].as_str().map(str::to_owned));
    for part in [exception["subtype"].as_str().map(str::to_owned), ended, said].into_iter().flatten() {
        if !line.is_empty() {
            line.push_str(": ");
        }
        line.push_str(part.trim());
    }
    (!line.is_empty()).then_some(line)
}

#[cfg(test)]
#[path = "ips_feed_tests.rs"]
mod tests;
