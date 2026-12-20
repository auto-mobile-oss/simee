//! The frame a coordinate gesture names (#4470), as AutoMobile's CtrlProxy takes it (`frameContext`,
//! `FrameContextGate.kt`, `StaleFrameRejector.kt`): an input mapped through a screen the reader has
//! since seen change is refused instead of landing on whatever is there now.
//!
//! A frame's identity is the `epoch` and `seq` every observe frame carries. AutoMobile's token is
//! `epoch:counter`, advanced per content-changing accessibility event; simee's reader keeps the
//! highest `seq` such an event has made stale, so a frame is current while its epoch is the
//! reader's and its `seq` is above that mark (`SimeeUi.current`). The stock path has no events: it
//! remembers each stock read's fingerprint ([`Prints`]) and calls the frame current when a fresh read
//! has the same one. This module is the parts that need no device: the stamp's parse, AutoMobile's
//! refusal and the record of stock reads.

use std::collections::VecDeque;

use serde_json::{Value, json};

/// The frame a gesture was computed from: the reader instance and its read counter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub epoch: String,
    pub seq: u64,
}

impl Stamp {
    /// A call's `frame`: `{epoch, seq}` as an observe frame gives them, or `"epoch:seq"` (AutoMobile's
    /// token's shape). `Ok(None)` for no `frame` (absent or null): the gesture then isn't checked.
    pub fn parse(v: Option<&Value>) -> Result<Option<Stamp>, String> {
        let bad = |why: String| format!("`frame` is {{epoch, seq}} (an observe frame's) or \"epoch:seq\": {why}");
        match v {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => {
                let (epoch, seq) = s.rsplit_once(':').ok_or_else(|| bad(format!("`{s}` has no `:`")))?;
                Stamp::new(epoch, seq.parse().map_err(|_| bad(format!("`{seq}` isn't a read counter")))?).map(Some).map_err(bad)
            }
            Some(Value::Object(o)) => {
                if let Some(extra) = o.keys().find(|k| !matches!(k.as_str(), "epoch" | "seq")) {
                    return Err(bad(format!("it has no `{extra}`")));
                }
                let epoch = o.get("epoch").and_then(Value::as_str).ok_or_else(|| bad("`epoch` is a string".into()))?;
                let seq = o.get("seq").and_then(Value::as_u64).ok_or_else(|| bad("`seq` is a non-negative integer".into()))?;
                Stamp::new(epoch, seq).map(Some).map_err(bad)
            }
            Some(other) => Err(bad(format!("not {other}"))),
        }
    }

    fn new(epoch: &str, seq: u64) -> Result<Stamp, String> {
        if epoch.is_empty() {
            return Err("`epoch` is empty".into());
        }
        Ok(Stamp { epoch: epoch.to_owned(), seq })
    }

    /// The stamp of an observe frame, `None` for one that has neither field.
    pub fn of_frame(frame: &Value) -> Option<Stamp> {
        Stamp::new(frame.get("epoch")?.as_str()?, frame.get("seq")?.as_u64()?).ok()
    }

    pub fn to_json(&self) -> Value {
        json!({"epoch": self.epoch, "seq": self.seq})
    }
}

/// AutoMobile's refusal of a stale input (`StaleFrameRejector`), for the gesture `action` (`tap`,
/// `swipe`).
pub fn stale_message(action: &str) -> String {
    format!("Stale frame context for input/{action}; observe a fresh frame before retrying")
}

/// The fingerprints of the last stock reads, by device and stamp: what the stock path compares a
/// fresh read with, as it has no events to count (a bounded record, the oldest read forgotten first).
#[derive(Debug, Default)]
pub struct Prints {
    rows: VecDeque<(String, Stamp, u64)>,
}

/// Stock reads remembered, over every device.
const KEPT: usize = 32;

impl Prints {
    pub const fn new() -> Prints {
        Prints { rows: VecDeque::new() }
    }

    pub fn record(&mut self, device: &str, stamp: Stamp, print: u64) {
        if self.rows.len() >= KEPT {
            self.rows.pop_front();
        }
        self.rows.push_back((device.to_owned(), stamp, print));
    }

    /// What `device`'s read `stamp` looked like, `None` for a read this record never held or has
    /// forgotten (the frame is then stale: nothing can vouch for it).
    pub fn get(&self, device: &str, stamp: &Stamp) -> Option<u64> {
        self.rows.iter().rev().find(|(d, s, _)| d == device && s == stamp).map(|(_, _, p)| *p)
    }
}

#[cfg(test)]
#[path = "frame_stamp_tests.rs"]
mod tests;
