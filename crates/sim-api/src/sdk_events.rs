//! `sdk_events` (#3337): the SDK channel's event log as a cursor feed, a long poll like `prefs_watch`.
//!
//! It reads the per-bundle logs of the device's [`SdkHost`] (`sdk_host.rs`; `sim_core::sdk_channel::ring`)
//! and merges them with `sim_core::sdk_channel::feed`: the events after `cursor`, oldest first, of
//! `kinds`, with the next cursor and the `dropped` count. A device with no channel connected (no
//! endpoint yet, #2479 and #2480, or no app) waits out `wait_ms`, then answers no events with
//! `connected: false`; that isn't an error. The channel is the SDK's own, so `backend: stock`
//! (`adb`, `simctl`) has no path and answers `unsupported`.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::platform::Platform;
use sim_core::sdk_channel::feed::{self, Cursor, MAX_PAGE};

use crate::sdk_host::SdkHost;

/// The method this module serves.
pub(crate) const METHODS: &[&str] = &["sdk_events"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The longest one call waits for an event.
pub const MAX_WAIT: Duration = Duration::from_secs(60);

/// How long a wait sleeps before it looks at the clock again.
const SLICE: Duration = Duration::from_millis(25);

/// What a wait measures time with.
pub(crate) trait Clock {
    /// Time since any fixed start.
    fn now(&self) -> Duration;
    /// Let `d` pass (nothing changes a device that has no host to wake the wait).
    fn pause(&self, d: Duration);
}

struct Host(Instant);

impl Clock for Host {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }

    fn pause(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// One call's parameters.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Query {
    pub bundle_id: Option<String>,
    pub cursor: Option<String>,
    pub kinds: Vec<&'static str>,
    pub wait: Duration,
}

impl Query {
    pub fn parse(p: &Value) -> Result<Self, String> {
        let string = |key: &str| match p.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.clone())),
            Some(other) => Err(format!("`{key}` must be a non-empty string, not {other}")),
        };
        let wait = match p.get("wait_ms") {
            None | Some(Value::Null) => Duration::ZERO,
            Some(v) => {
                Duration::from_millis(v.as_u64().ok_or_else(|| format!("`wait_ms` must be a whole number of milliseconds, not {v}"))?)
            }
        };
        let kinds = match p.get("kinds") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => {
                let names: Vec<&str> =
                    items.iter().map(|k| k.as_str().ok_or_else(|| format!("`kinds` holds strings, not {k}"))).collect::<Result<_, _>>()?;
                feed::parse_kinds(&names).map_err(|e| e.to_string())?
            }
            Some(other) => return Err(format!("`kinds` must be an array of event kinds, not {other}")),
        };
        Ok(Self { bundle_id: string("bundle_id")?, cursor: string("cursor")?, kinds, wait: wait.min(MAX_WAIT) })
    }
}

/// What one look at the logs found.
struct Answer {
    body: Value,
    /// Whether the caller should have it now rather than wait for more.
    ready: bool,
}

fn event_json(item: &feed::Item) -> Value {
    let event = serde_json::from_str(&item.event.encode()).unwrap_or(Value::Null);
    json!({"bundle_id": item.bundle_id, "kind": item.kind, "seq": item.seq, "event": event})
}

fn look(host: Option<&SdkHost>, q: &Query) -> Result<Answer, String> {
    let Some(host) = host else {
        // No channel to read: the caller's cursor, if any, stays as it was.
        let body = json!({"events": [], "cursor": q.cursor, "dropped": 0, "connected": false});
        return Ok(Answer { body, ready: false });
    };
    let from = match &q.cursor {
        Some(text) => Cursor::decode(text, host.generation()).map_err(|e| e.to_string())?,
        None => Cursor::start(host.generation()),
    };
    let bundles: Vec<String> = match &q.bundle_id {
        Some(b) => host.bundles().into_iter().filter(|x| x == b).collect(),
        None => host.bundles(),
    };
    let mut more = false;
    let reads = bundles
        .into_iter()
        .filter_map(|b| {
            let read = host.events(&b, from.position(&b), MAX_PAGE)?;
            more |= read.events.len() == MAX_PAGE;
            Some((b, read))
        })
        .collect();
    let page = feed::page(&from, reads, &q.kinds, MAX_PAGE);
    let ready = !page.events.is_empty() || page.dropped > 0 || more;
    let body = json!({
        "events": page.events.iter().map(event_json).collect::<Vec<_>>(),
        "cursor": page.cursor.encode(),
        "dropped": page.dropped,
        "connected": host.is_connected(q.bundle_id.as_deref()),
    });
    Ok(Answer { body, ready })
}

/// Read `device`'s feed, waiting up to `q.wait` on `clock` for an event.
pub(crate) fn read(device: &str, q: &Query, clock: &dyn Clock) -> Result<Value, String> {
    let start = clock.now();
    loop {
        let host = SdkHost::of(device);
        // Read the change count before the logs, so a batch landing in between wakes the wait.
        let seen = host.as_ref().map(SdkHost::changes);
        let answer = look(host.as_ref(), q)?;
        let left = q.wait.saturating_sub(clock.now().saturating_sub(start));
        if answer.ready || left.is_zero() {
            return Ok(answer.body);
        }
        match (&host, seen) {
            (Some(host), Some(seen)) => host.wait_change(seen, left.min(SLICE)),
            _ => clock.pause(left.min(SLICE)),
        }
    }
}

/// `sdk_events` on `platform`'s `device` (the id its channel is installed under).
pub(crate) fn call(platform: Platform, device: &str, p: &Value) -> Result<Value, String> {
    call_on(platform, device, p, &Host(Instant::now()))
}

pub(crate) fn call_on(platform: Platform, device: &str, p: &Value, clock: &dyn Clock) -> Result<Value, String> {
    if p.get("backend").and_then(Value::as_str) == Some("stock") {
        return Err(format!(
            "unsupported: sdk_events has no stock path on {}: the events come over the SDK's own channel, which {} don't carry",
            platform.as_str(),
            if platform == Platform::Ios { "simctl and devicectl" } else { "adb and the emulator console" }
        ));
    }
    let q = Query::parse(p)?;
    crate::backend::run(
        "sdk_events",
        platform,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| Ok(()), |_: &mut (), ()| read(device, &q, clock)),
        (|_: &mut ()| Err::<(), String>("no stock path".into()), |_: &mut (), ()| Err("no stock path".into())),
    )
}

#[cfg(all(test, unix))]
mod tests;
