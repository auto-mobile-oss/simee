//! The typed lines of the track files (design: docs/design/record-playback.md, section 1, "Event
//! line", "Log line" and "Flow line"): [`Event`] for `events.jsonl`, [`LogLine`] for
//! `logs/<source>.jsonl`, [`Flow`] for `network/flows.jsonl` and [`Sample`] for
//! `perf/samples.jsonl`.
//!
//! Every line is one JSON object whose first key is `t`, the line's time in non-negative
//! nanoseconds from the manifest's origin: [`crate::recording::track`] reads `t` without parsing
//! the rest. Field order here is the serialized order, so keep `t` first.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A line with a time: what a track's index orders by.
pub trait Line: Serialize {
    /// The line's time in nanoseconds from the recording's origin.
    fn t_ns(&self) -> i64;
}

/// One serialized line (no newline) for [`crate::recording::track::TrackSink::append`].
pub fn encode<T: Line>(line: &T) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(line)
}

/// Whether the span `[t, end]` overlaps the range `[from, to)`: it starts before the range ends
/// and ends after it starts, and an instant (`end <= t`) at `from` is inside. The one rule every
/// export uses for flows, event spans and instants alike.
pub fn overlaps(t: i64, end: i64, from: i64, to: i64) -> bool {
    t < to && (end.max(t) > from || t >= from)
}

/// An input, device or app event, or a marker. `d_ns` is the call's span, so a `swipe` is a range.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub t: i64,
    #[serde(rename = "d", default, skip_serializing_if = "Option::is_none")]
    pub d_ns: Option<i64>,
    /// `input`, `device`, `app` or `marker`.
    pub track: String,
    #[serde(rename = "type")]
    pub kind: String,
    /// `api`, `desktop`, `display` or `mcp`.
    pub src: String,
    #[serde(default)]
    pub args: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
}

/// One log record. `src_t` is the source's own stamp, kept so a clock mapping can be redone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogLine {
    pub t: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src_t: Option<i64>,
    /// `V`, `D`, `I`, `W`, `E` or `F`.
    pub lvl: String,
    pub tag: String,
    pub pid: i64,
    pub msg: String,
}

/// One network flow, a subset of the `network_flows` row. `t` is the start, `end` the end; a flow
/// is written at completion, so starts can arrive out of order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Flow {
    pub t: i64,
    /// A flow with no end is the instant `t`.
    #[serde(default)]
    pub end: i64,
    pub method: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default)]
    pub bytes_in: u64,
    #[serde(default)]
    pub bytes_out: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttfb_ms: Option<f64>,
    /// `HTTP/1.1`, `h2`... as the proxy saw it, when it recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_version: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

/// One perf sample: metric `m` had value `v` at `t`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub t: i64,
    pub m: String,
    pub v: f64,
}

/// The longest [`Event::summary`], in characters, before it is cut with `…`.
pub const SUMMARY_MAX: usize = 80;

impl Event {
    /// One line saying what happened: the type and the arguments as `key=value` (strings
    /// unquoted), a marker's label alone, and `failed` for a call that failed. At most
    /// [`SUMMARY_MAX`] characters.
    pub fn summary(&self) -> String {
        let mut out = self.kind.clone();
        let label = (self.track == "marker").then(|| self.args.get("label").and_then(Value::as_str)).flatten();
        let scalar = |v: &Value| match v {
            Value::String(s) => s.clone(),
            // Not `to_string`: a second writer of JSON in the web player's module. A `Value` always can be written.
            v => serde_json::to_string(v).unwrap_or_default(),
        };
        match (&self.args, label) {
            (_, Some(l)) => out = l.to_owned(),
            (Value::Object(m), None) => {
                for (k, v) in m {
                    // Enough to be cut: a character has at most four bytes.
                    if out.len() > 4 * SUMMARY_MAX {
                        break;
                    }
                    out.push_str(&format!(" {k}={}", scalar(v)));
                }
            }
            (Value::Null, None) => {}
            (v, None) => out.push_str(&format!(" {}", scalar(v))),
        }
        if self.ok == Some(false) {
            out.push_str(" · failed");
        }
        match out.char_indices().nth(SUMMARY_MAX - 1) {
            Some((cut, _)) if out.chars().count() > SUMMARY_MAX => {
                out.truncate(cut);
                out.push('…');
                // It is kept, and what was cut from it needn't be.
                out.shrink_to_fit();
                out
            }
            _ => out,
        }
    }
}

macro_rules! timed {
    ($($ty:ty),*) => {$(impl Line for $ty { fn t_ns(&self) -> i64 { self.t } })*};
}
timed!(Event, LogLine, Flow, Sample);

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn t_is_the_first_key_and_lines_round_trip() {
        let e = Event {
            t: 5,
            d_ns: Some(7),
            track: "input".into(),
            kind: "tap".into(),
            src: "api".into(),
            args: serde_json::json!({"x": 1}),
            ok: Some(true),
        };
        let bytes = encode(&e).unwrap();
        assert!(bytes.starts_with(b"{\"t\":5,"));
        assert_eq!(serde_json::from_slice::<Event>(&bytes).unwrap(), e);
        let l = LogLine { t: 9, src_t: None, lvl: "E".into(), tag: "x".into(), pid: 1, msg: "m".into() };
        assert_eq!(String::from_utf8(encode(&l).unwrap()).unwrap(), r#"{"t":9,"lvl":"E","tag":"x","pid":1,"msg":"m"}"#);
        let s = Sample { t: 1, m: "cpu.pct".into(), v: 12.5 };
        assert_eq!(serde_json::from_slice::<Sample>(&encode(&s).unwrap()).unwrap(), s);
        let f = Flow {
            t: 1,
            end: 2,
            method: "GET".into(),
            url: "u".into(),
            status: Some(200),
            bytes_in: 1,
            bytes_out: 2,
            ttfb_ms: Some(1.5),
            http_version: None,
            headers: BTreeMap::new(),
        };
        assert_eq!(serde_json::from_slice::<Flow>(&encode(&f).unwrap()).unwrap(), f);
        assert_eq!(f.t_ns(), 1);
    }

    fn event(track: &str, kind: &str, args: Value, ok: Option<bool>) -> Event {
        Event { t: 0, d_ns: None, track: track.into(), kind: kind.into(), src: "api".into(), args, ok }
    }

    #[test]
    fn a_summary_says_the_type_and_its_arguments_in_one_line() {
        let tap = event("input", "tap", serde_json::json!({"x": 10, "y": 20.5}), Some(true));
        assert_eq!(tap.summary(), "tap x=10 y=20.5");
        let launch = event("app", "launch", serde_json::json!({"bundle": "com.example"}), Some(false));
        assert_eq!(launch.summary(), "launch bundle=com.example · failed");
        let mark = event("marker", "marker", serde_json::json!({"label": "checkout"}), None);
        assert_eq!(mark.summary(), "checkout");
        assert_eq!(event("device", "shake", Value::Null, None).summary(), "shake");
        assert_eq!(event("input", "key", serde_json::json!("enter"), None).summary(), "key enter");
        let long = event("input", "type", serde_json::json!({"text": "é".repeat(200)}), None);
        let s = long.summary();
        assert_eq!(s.chars().count(), SUMMARY_MAX);
        assert!(s.ends_with('…') && s.starts_with("type text=é"));
        assert!(s.capacity() <= 4 * SUMMARY_MAX, "{}", s.capacity());
        let many = event(
            "input",
            "type",
            (0..1_000).map(|i| (format!("k{i:03}"), Value::from(i))).collect::<serde_json::Map<_, _>>().into(),
            None,
        );
        assert!(many.summary().starts_with("type k000=0 k001=1 ") && many.summary().chars().count() == SUMMARY_MAX);
    }

    #[test]
    fn a_span_overlaps_a_range_when_it_shares_time_with_it_or_is_an_instant_inside() {
        // [from, to) = [10, 20)
        let o = |t, end| overlaps(t, end, 10, 20);
        assert!(o(5, 15) && o(15, 30) && o(0, 100), "a span sharing time");
        assert!(!o(0, 10) && !o(20, 30) && !o(25, 25), "touching or outside");
        assert!(o(10, 10) && o(15, 15) && o(10, 0), "an instant at from or inside, or with no end");
        assert!(!o(9, 9) && !o(20, 20), "an instant outside");
    }
}
