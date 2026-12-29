//! The capture proxy's tap on a recording (#1044): each flow the proxy completes becomes a line of
//! `network/flows.jsonl`, through [`super::feed_line`] so one path serves a recorder in this
//! process and one in another (`record_feed`; design: "Flows"). The proxy is a thread of the
//! process that ran `network_inspect`, which is often not the recorder's owner; the recorder is
//! looked up per flow, so one started after the proxy is picked up at its next flow.
//!
//! A line is stamped on the host's monotonic clock (the flow's own `started_mono_ns`, so the
//! recording places it exactly, not through a wall clock). Headers are written as sent: the
//! redaction (`recording_events`, `recording_export`) happens when a row is read, as for events.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Value, json};
use sim_netshape::proxy::{Flow, FlowObserver};

use super::{Host, Recorders};

/// The tap for `device`'s proxy, feeding the process's recorders.
#[cfg(feature = "inspect")]
pub fn tap(host: &'static dyn Host, device: &str) -> Arc<dyn FlowObserver> {
    Arc::new(Tap { device: device.to_owned(), host, recorders: None })
}

struct Tap {
    host: &'static dyn Host,
    device: String,
    /// The registry to feed: the process's own when `None` (a test gives its own).
    recorders: Option<Arc<Recorders>>,
}

impl Tap {
    fn recorders(&self) -> Option<&Arc<Recorders>> {
        self.recorders.as_ref().or_else(|| super::global(self.host).ok())
    }
}

impl FlowObserver for Tap {
    fn wanted(&self) -> bool {
        self.recorders().is_some_and(|r| r.records(&self.device))
    }

    fn flow(&self, flow: &Flow) {
        self.feed(flow, false);
    }

    /// A second line for the socket, with the same `seq` and start: its `dur_ns` and byte totals
    /// cover the session, where the line written at the upgrade covers only the handshake.
    fn flow_closed(&self, flow: &Flow) {
        self.feed(flow, true);
    }
}

impl Tap {
    fn feed(&self, flow: &Flow, closed: bool) {
        let (mono_ns, mut body) = line(flow, sim_hostclock::mono_ns(), sim_netshape::capture::now_ms());
        if let Some(fields) = body.as_object_mut() {
            fields.insert("seq".into(), flow.seq.into());
            if closed {
                fields.insert("closed".into(), true.into());
            }
        }
        if let Some(r) = self.recorders() {
            r.feed(&self.device, "network", mono_ns, body);
        }
    }
}

/// The flow as the line the recorder is fed, without `t` and `end` (the recording sets them from
/// `mono_ns` and `dur_ns`): when it started on the monotonic clock, and the line's fields.
/// `mono_now` and `wall_ms_now` (one reading of each clock) place a flow from a proxy that
/// stamped no monotonic time through its wall start.
pub(super) fn line(f: &Flow, mono_now: u64, wall_ms_now: u64) -> (u64, Value) {
    let mono_ns = if f.started_mono_ns > 0 {
        f.started_mono_ns
    } else {
        mono_now.saturating_sub(wall_ms_now.saturating_sub(f.started_ms).saturating_mul(1_000_000))
    };
    // HTTP/2's pseudo-headers (`:method`) are the method and path already.
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    for (name, value) in f.request_headers.iter().filter(|(n, _)| !n.starts_with(':')) {
        headers.entry(name.clone()).and_modify(|v| v.push_str(&format!(", {value}"))).or_insert_with(|| value.clone());
    }
    let url = f.url.clone().unwrap_or_else(|| format!("{}:{}", f.host, f.port));
    let mut body = json!({
        "dur_ns": f.millis.saturating_mul(1_000_000),
        "inspected": f.inspect.as_deref().is_some_and(|i| i == "decrypted" || i == "plain"),
        "method": f.method,
        "url": url,
        "bytes_in": f.response_body_size.unwrap_or(f.bytes_down),
        "bytes_out": f.request_body_size.unwrap_or(f.bytes_up),
        "headers": headers,
    });
    if let Some(fields) = body.as_object_mut() {
        if let Some(status) = f.status {
            fields.insert("status".into(), status.into());
        }
        if let Some(ttfb) = f.ttfb_ms {
            fields.insert("ttfb_ms".into(), (ttfb as f64).into());
        }
    }
    (mono_ns, body)
}

#[cfg(test)]
pub(super) fn tap_for(device: &str, recorders: &Arc<Recorders>) -> Arc<dyn FlowObserver> {
    Arc::new(Tap { host: &super::test_host::HOST, device: device.to_owned(), recorders: Some(recorders.clone()) })
}
